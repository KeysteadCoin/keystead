//! Encrypted P2P connections (ADR 0040, M4a).
//!
//! Every connection between Keystead nodes, light wallets and chat clients
//! starts with a Noise handshake (`Noise_XX_25519_ChaChaPoly_BLAKE2s`, from
//! the `snow` crate) and then carries the usual P2P messages inside
//! encrypted, authenticated frames. Someone on the network path then sees
//! sizes and timing only: not which mailboxes a wallet fetches, nor what a
//! light wallet asks for, and anything they change, drop, repeat or reorder
//! ends the connection.
//!
//! - The handshake's prologue binds the network (its magic bytes) and a
//!   protocol number, so a connection never crosses networks. Up to P2P
//!   protocol 29 that number was the P2P version itself; since 30 callers
//!   pass `keystead_wire::HANDSHAKE_PROTOCOL`, frozen at 29, and the P2P
//!   version is negotiated afterwards in the encrypted, authenticated
//!   `Version` message, so peers one version apart can still connect
//!   (ADR 0114's upgrade) and nobody in the middle can change it.
//! - Each side proves a static key. A node keeps one (its identity, which
//!   wallets can pin); a wallet or light client makes a fresh one for every
//!   connection, so nodes can't link its connections by key.
//! - There is no plaintext fallback.
//!
//! Framing: each frame is a 2-byte big-endian length, then that many bytes
//! of ciphertext (at most 65,535, Noise's limit), carrying at most
//! [`MAX_CHUNK`] bytes of a stream. Message size caps stay with the
//! messages (`keystead-wire`); a frame never holds more than one frame's
//! worth, so nothing here allocates more than [`MAX_FRAME`] at a time.
//!
//! Deadlines are the caller's: set read and write timeouts on the socket
//! before the handshake.

use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::Instant;

use snow::{Builder, HandshakeState, StatelessTransportState};
use zeroize::Zeroizing;

/// The Noise protocol every connection uses.
pub const PATTERN: &str = "Noise_XX_25519_ChaChaPoly_BLAKE2s";
/// The largest frame on the wire (ciphertext), Noise's own limit.
pub const MAX_FRAME: usize = 65_535;
/// The authentication tag each frame carries.
const TAG: usize = 16;
/// The most stream bytes one frame carries.
pub const MAX_CHUNK: usize = MAX_FRAME - TAG;
/// The largest handshake message: XX's are 32, 96 and 64 bytes with no
/// payload, which is all we send.
const MAX_HANDSHAKE: usize = 128;
/// Domain of the prologue, before the network magic and protocol version.
const PROLOGUE: &[u8] = b"KSTD/p2p/noise/v1";

#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    #[error("connection: {0}")]
    Io(#[from] io::Error),
    /// The handshake failed: another network or protocol version, a peer
    /// that doesn't speak it (an old node), or a message changed in transit.
    #[error("the encrypted handshake failed ({0})")]
    Handshake(&'static str),
    #[error("the system's randomness failed")]
    Randomness,
}

/// A static X25519 key: a node's long-term identity, or a wallet's key for
/// one connection. The private half is wiped when dropped and never shown.
pub struct StaticKey {
    private: Zeroizing<[u8; 32]>,
    public: [u8; 32],
}

impl StaticKey {
    /// A new random key.
    pub fn generate() -> Result<Self, TransportError> {
        let mut private = Zeroizing::new([0u8; 32]);
        getrandom::getrandom(private.as_mut()).map_err(|_| TransportError::Randomness)?;
        Ok(Self::from_private(&private))
    }

    /// A key from its private half (as kept in a node's key file).
    pub fn from_private(private: &[u8; 32]) -> Self {
        let secret = x25519_dalek::StaticSecret::from(*private);
        let public = x25519_dalek::PublicKey::from(&secret).to_bytes();
        StaticKey {
            private: Zeroizing::new(*private),
            public,
        }
    }

    /// The public half: what the other side learns, and can pin.
    pub fn public(&self) -> [u8; 32] {
        self.public
    }

    /// The private half, for saving in a node's key file only. Never log it.
    pub fn private(&self) -> &[u8; 32] {
        &self.private
    }
}

// Not derived: the private half stays out of logs.
impl std::fmt::Debug for StaticKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StaticKey")
            .field("public", &hex(&self.public))
            .finish_non_exhaustive()
    }
}

/// A public key as people compare it (the Node tab, `kstd-node` at start,
/// `getnodekey`): hex, in eight groups of eight.
pub fn fingerprint(key: &[u8; 32]) -> String {
    key.chunks(4).map(hex).collect::<Vec<_>>().join(" ")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// An encrypted connection, once the handshake is done.
pub struct Session<R, W> {
    pub reader: SecureReader<R>,
    pub writer: SecureWriter<W>,
    /// The other side's static key: a node's identity (to pin), or a
    /// wallet's key for this connection.
    pub remote: [u8; 32],
    /// The handshake's hash: the same on both sides, and different for
    /// every connection.
    pub handshake_hash: [u8; 32],
}

impl<R, W> std::fmt::Debug for Session<R, W> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("remote", &hex(&self.remote))
            .finish_non_exhaustive()
    }
}

/// The prologue both sides must agree on.
fn prologue(magic: [u8; 4], protocol: u32) -> Vec<u8> {
    let mut p = PROLOGUE.to_vec();
    p.extend_from_slice(&magic);
    p.extend_from_slice(&protocol.to_le_bytes());
    p
}

fn builder<'a>(key: &'a StaticKey, prologue: &'a [u8]) -> Result<Builder<'a>, TransportError> {
    let params = PATTERN
        .parse()
        .map_err(|_| TransportError::Handshake("unknown pattern"))?;
    Ok(Builder::new(params)
        .local_private_key(key.private.as_slice())
        .prologue(prologue))
}

/// Opens an encrypted connection as the side that connected: reads from
/// `reader` and writes to `writer` (two handles on one socket), proving
/// `key`. `magic` and `protocol` must match the other side's: `protocol` is
/// the handshake's number (`keystead_wire::HANDSHAKE_PROTOCOL`), not the
/// P2P version, which the two sides agree on after the handshake.
pub fn connect<R: Read, W: Write>(
    mut reader: R,
    mut writer: W,
    key: &StaticKey,
    magic: [u8; 4],
    protocol: u32,
) -> Result<Session<R, W>, TransportError> {
    let prologue = prologue(magic, protocol);
    let mut hs = builder(key, &prologue)?
        .build_initiator()
        .map_err(|_| TransportError::Handshake("could not start"))?;
    // -> e
    send_handshake(&mut hs, &mut writer)?;
    // <- e, ee, s, es
    receive_handshake(&mut hs, &mut reader)?;
    // -> s, se
    send_handshake(&mut hs, &mut writer)?;
    finish(hs, reader, writer)
}

/// Opens an encrypted connection as the side that was connected to (see
/// [`connect`]).
pub fn accept<R: Read, W: Write>(
    mut reader: R,
    mut writer: W,
    key: &StaticKey,
    magic: [u8; 4],
    protocol: u32,
) -> Result<Session<R, W>, TransportError> {
    let prologue = prologue(magic, protocol);
    let mut hs = builder(key, &prologue)?
        .build_responder()
        .map_err(|_| TransportError::Handshake("could not start"))?;
    receive_handshake(&mut hs, &mut reader)?;
    send_handshake(&mut hs, &mut writer)?;
    receive_handshake(&mut hs, &mut reader)?;
    finish(hs, reader, writer)
}

fn send_handshake(hs: &mut HandshakeState, w: &mut impl Write) -> Result<(), TransportError> {
    let mut msg = [0u8; MAX_HANDSHAKE];
    let n = hs
        .write_message(&[], &mut msg)
        .map_err(|_| TransportError::Handshake("could not write"))?;
    // Fits: n is at most MAX_HANDSHAKE.
    let mut frame = Vec::with_capacity(2 + n);
    frame.extend_from_slice(&(n as u16).to_be_bytes());
    frame.extend_from_slice(&msg[..n]);
    w.write_all(&frame)?;
    w.flush()?;
    Ok(())
}

fn receive_handshake(hs: &mut HandshakeState, r: &mut impl Read) -> Result<(), TransportError> {
    let mut len = [0u8; 2];
    r.read_exact(&mut len)?;
    let len = usize::from(u16::from_be_bytes(len));
    // An old node's plaintext "Version" starts with the network magic,
    // which reads as a length far above this: refused before reading on.
    if len == 0 || len > MAX_HANDSHAKE {
        return Err(TransportError::Handshake(
            "not a Keystead encrypted handshake",
        ));
    }
    let mut msg = [0u8; MAX_HANDSHAKE];
    r.read_exact(&mut msg[..len])?;
    let mut payload = [0u8; MAX_HANDSHAKE];
    let n = hs
        .read_message(&msg[..len], &mut payload)
        .map_err(|_| TransportError::Handshake("another network, version or key"))?;
    // We never send a payload in the handshake.
    if n != 0 {
        return Err(TransportError::Handshake("unexpected handshake payload"));
    }
    Ok(())
}

fn finish<R, W>(hs: HandshakeState, reader: R, writer: W) -> Result<Session<R, W>, TransportError> {
    let remote: [u8; 32] = hs
        .get_remote_static()
        .and_then(|k| k.try_into().ok())
        .ok_or(TransportError::Handshake("no key from the other side"))?;
    let handshake_hash: [u8; 32] = hs
        .get_handshake_hash()
        .try_into()
        .map_err(|_| TransportError::Handshake("unexpected hash length"))?;
    let state = Arc::new(
        hs.into_stateless_transport_mode()
            .map_err(|_| TransportError::Handshake("not finished"))?,
    );
    Ok(Session {
        reader: SecureReader {
            inner: reader,
            state: Arc::clone(&state),
            nonce: 0,
            plain: Vec::new(),
            pos: 0,
            failed: false,
        },
        writer: SecureWriter {
            inner: writer,
            state,
            nonce: 0,
            failed: false,
        },
        remote,
        handshake_hash,
    })
}

fn invalid(why: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why)
}

/// The receiving half of an encrypted connection: plaintext out. A frame
/// that fails to decrypt (changed, dropped, repeated or out of order), or
/// any other failure partway through a frame, ends it: every later read
/// fails too, and nothing unauthenticated is ever handed on.
pub struct SecureReader<R> {
    inner: R,
    state: Arc<StatelessTransportState>,
    /// The next frame's number: each frame is accepted once, in order.
    nonce: u64,
    /// The last frame's plaintext, and how much of it was read.
    plain: Vec<u8>,
    pos: usize,
    /// A frame went wrong: the stream can't be trusted past it.
    failed: bool,
}

impl<R> std::fmt::Debug for SecureReader<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecureReader").finish_non_exhaustive()
    }
}

impl<R: Read> SecureReader<R> {
    /// The next frame into `self.plain`. `false` at a clean end of stream
    /// (between frames). An error before the frame's first byte (a timeout
    /// while idle) leaves the stream usable; any later one ends it.
    fn next_frame(&mut self) -> io::Result<bool> {
        let mut len = [0u8; 2];
        // A clean end only before a frame's first byte.
        loop {
            match self.inner.read(&mut len[..1]) {
                Ok(0) => return Ok(false),
                Ok(_) => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        match self.rest_of_frame(len[0]) {
            Ok(()) => Ok(true),
            Err(e) => {
                self.failed = true;
                Err(e)
            }
        }
    }

    /// Reads and opens the frame whose length starts with `first`. Only a
    /// frame that decrypts replaces the last one's plaintext.
    fn rest_of_frame(&mut self, first: u8) -> io::Result<()> {
        let mut second = [0u8; 1];
        self.inner.read_exact(&mut second)?;
        let len = usize::from(u16::from_be_bytes([first, second[0]]));
        // Never an empty frame (the writer sends none), so a stream of them
        // can't keep a reader busy.
        if len <= TAG {
            return Err(invalid("encrypted frame too short"));
        }
        let mut sealed = vec![0u8; len];
        self.inner.read_exact(&mut sealed)?;
        let mut opened = vec![0u8; len - TAG];
        let n = self
            .state
            .read_message(self.nonce, &sealed, &mut opened)
            .map_err(|_| invalid("encrypted frame failed to decrypt"))?;
        self.nonce = self
            .nonce
            .checked_add(1)
            .ok_or_else(|| invalid("connection used up"))?;
        opened.truncate(n);
        self.plain = opened;
        self.pos = 0;
        Ok(())
    }
}

impl<R> SecureReader<R> {
    /// The connection underneath (to clear a handshake deadline).
    pub fn get_mut(&mut self) -> &mut R {
        &mut self.inner
    }
}

impl<R: Read> Read for SecureReader<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.failed {
            return Err(invalid("the encrypted connection already failed"));
        }
        if out.is_empty() {
            return Ok(0);
        }
        while self.pos >= self.plain.len() {
            if !self.next_frame()? {
                return Ok(0);
            }
        }
        let n = out.len().min(self.plain.len() - self.pos);
        out[..n].copy_from_slice(&self.plain[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

/// The sending half of an encrypted connection: plaintext in. Each write
/// goes out at once as one frame (of at most [`MAX_CHUNK`] bytes). After a
/// failed write (perhaps half a frame sent) every later one fails too.
pub struct SecureWriter<W> {
    inner: W,
    state: Arc<StatelessTransportState>,
    /// The next frame's number.
    nonce: u64,
    failed: bool,
}

impl<W> std::fmt::Debug for SecureWriter<W> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecureWriter").finish_non_exhaustive()
    }
}

impl<W: Write> SecureWriter<W> {
    fn send(&mut self, chunk: &[u8]) -> io::Result<()> {
        let mut frame = vec![0u8; 2 + chunk.len() + TAG];
        let n = self
            .state
            .write_message(self.nonce, chunk, &mut frame[2..])
            .map_err(|_| invalid("could not encrypt a frame"))?;
        // Fits: n is at most MAX_FRAME.
        frame[..2].copy_from_slice(&(n as u16).to_be_bytes());
        frame.truncate(2 + n);
        self.nonce = self
            .nonce
            .checked_add(1)
            .ok_or_else(|| invalid("connection used up"))?;
        self.inner.write_all(&frame)
    }
}

impl<W: Write> Write for SecureWriter<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.failed {
            return Err(invalid("the encrypted connection already failed"));
        }
        if data.is_empty() {
            return Ok(0);
        }
        let chunk = &data[..data.len().min(MAX_CHUNK)];
        if let Err(e) = self.send(chunk) {
            self.failed = true;
            return Err(e);
        }
        Ok(chunk.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.failed {
            return Err(invalid("the encrypted connection already failed"));
        }
        self.inner.flush()
    }
}
/// Reads from a socket with one deadline for a whole exchange (the
/// handshake and the first message after it), re-armed before every read. A
/// plain read timeout restarts on every byte, so a peer trickling one byte at
/// a time could hold a connection slot for minutes.
#[derive(Debug)]
pub struct DeadlineReader {
    stream: TcpStream,
    deadline: Option<Instant>,
}

impl DeadlineReader {
    pub fn new(stream: TcpStream, deadline: Instant) -> Self {
        DeadlineReader {
            stream,
            deadline: Some(deadline),
        }
    }

    /// The exchange is over: reads wait as long as it takes from now on.
    pub fn clear_deadline(&mut self) -> io::Result<()> {
        self.deadline = None;
        self.stream.set_read_timeout(None)
    }
}

impl Read for DeadlineReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if let Some(deadline) = self.deadline {
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .filter(|d| !d.is_zero())
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::TimedOut, "handshake deadline passed")
                })?;
            self.stream.set_read_timeout(Some(remaining))?;
        }
        self.stream.read(buf)
    }
}

#[cfg(test)]
mod tests;
