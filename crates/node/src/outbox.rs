//! What a node sends one peer goes through that peer's own queue, written
//! out by that peer's own writer thread (pentest F-10). A peer that reads
//! slowly then holds up nothing but itself: relaying a block, a vote or a
//! transaction to every peer only queues it, and a peer whose queue is
//! full is dropped instead of waited on.

use std::collections::VecDeque;
use std::io::{self, Write};
use std::net::TcpStream;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Replies to a peer's own requests wait while this much is queued for it:
/// a peer asking faster than it reads slows only its own answers, and
/// leaves room for what is relayed to it.
pub const REPLY_QUEUE_BYTES: usize = 4 * 1024 * 1024;
/// Everything queued for one peer: past it, a relayed message drops the
/// peer. Above [`REPLY_QUEUE_BYTES`] plus the largest reply (a 4 MB
/// `Headers`), so an honest peer downloading on a slow link is never
/// dropped for its own answers.
pub const MAX_QUEUED_BYTES: usize = 12 * 1024 * 1024;
/// A whole message must be written within this long, plus
/// [`MIN_SEND_RATE`]'s allowance for its size: a peer reading a trickle
/// can't hold its writer (and its slot) forever.
pub const MESSAGE_DEADLINE: Duration = Duration::from_secs(30);
/// Bytes a second a peer must read at, at least, past the first
/// [`MESSAGE_DEADLINE`] of a message.
pub const MIN_SEND_RATE: u64 = 16 * 1024;

/// Why a message couldn't be queued.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum QueueError {
    #[error("the peer's send queue is full")]
    Full,
    #[error("the connection is closing")]
    Closed,
}

#[derive(Default)]
struct State {
    frames: VecDeque<Vec<u8>>,
    bytes: usize,
    closed: bool,
}

/// One peer's queue of frames waiting to be written.
#[derive(Default)]
pub struct Outbox {
    state: Mutex<State>,
    /// Signalled when a frame is queued or the queue closes.
    ready: Condvar,
    /// Signalled when a frame leaves the queue or the queue closes.
    room: Condvar,
}

impl Outbox {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queues a reply to the peer's own request, waiting while
    /// [`REPLY_QUEUE_BYTES`] or more is queued. Never fails for size: the
    /// writer's deadline closes the queue if the peer stops reading.
    pub fn send(&self, frame: Vec<u8>) -> Result<(), QueueError> {
        let mut state = self.state();
        while !state.closed && state.bytes >= REPLY_QUEUE_BYTES {
            state = self
                .room
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        Self::push(&mut state, frame)?;
        drop(state);
        self.ready.notify_one();
        Ok(())
    }

    /// Queues a relayed message without waiting: [`QueueError::Full`] once
    /// [`MAX_QUEUED_BYTES`] would be passed (the caller drops the peer).
    pub fn try_send(&self, frame: Vec<u8>) -> Result<(), QueueError> {
        let mut state = self.state();
        if !state.closed && state.bytes.saturating_add(frame.len()) > MAX_QUEUED_BYTES {
            return Err(QueueError::Full);
        }
        Self::push(&mut state, frame)?;
        drop(state);
        self.ready.notify_one();
        Ok(())
    }

    fn push(state: &mut State, frame: Vec<u8>) -> Result<(), QueueError> {
        if state.closed {
            return Err(QueueError::Closed);
        }
        state.bytes = state.bytes.saturating_add(frame.len());
        state.frames.push_back(frame);
        Ok(())
    }

    /// The next frame to write, waiting for one; `None` once closed.
    pub fn next(&self) -> Option<Vec<u8>> {
        let mut state = self.state();
        loop {
            if state.closed {
                return None;
            }
            if let Some(frame) = state.frames.pop_front() {
                state.bytes = state.bytes.saturating_sub(frame.len());
                drop(state);
                self.room.notify_all();
                return Some(frame);
            }
            state = self
                .ready
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Ends the queue: what's queued is dropped, waiting senders and the
    /// writer return.
    pub fn close(&self) {
        let mut state = self.state();
        state.closed = true;
        state.frames.clear();
        state.bytes = 0;
        drop(state);
        self.ready.notify_all();
        self.room.notify_all();
    }

    /// Whether [`Self::close`] has run: the connection is being ended.
    pub fn is_closed(&self) -> bool {
        self.state().closed
    }

    /// Bytes queued now.
    pub fn queued(&self) -> usize {
        self.state().bytes
    }
}

/// How long writing a frame of `len` bytes may take, whole.
pub fn deadline_for(len: usize) -> Duration {
    MESSAGE_DEADLINE + Duration::from_secs(len as u64 / MIN_SEND_RATE)
}

/// A socket written with one deadline for a whole message, re-armed before
/// every write call: a plain write timeout restarts on every partial send,
/// so a peer reading a few bytes at a time could stretch one message out
/// for as long as it liked.
pub struct DeadlineWriter {
    stream: TcpStream,
    deadline: Arc<Mutex<Option<Instant>>>,
}

impl DeadlineWriter {
    /// `deadline` starts as the handshake's.
    pub fn new(stream: TcpStream, deadline: Instant) -> Self {
        DeadlineWriter {
            stream,
            deadline: Arc::new(Mutex::new(Some(deadline))),
        }
    }

    /// Sets the deadline from outside, once the writer has been handed to
    /// the encrypted session.
    pub fn handle(&self) -> Arc<Mutex<Option<Instant>>> {
        Arc::clone(&self.deadline)
    }
}

impl Write for DeadlineWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let deadline = *self.deadline.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(deadline) = deadline {
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .filter(|d| !d.is_zero())
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::TimedOut, "message deadline passed")
                })?;
            self.stream.set_write_timeout(Some(remaining))?;
        }
        self.stream.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;

    /// Pentest F-10: relaying to a peer never waits on it. Its queue
    /// takes what fits and refuses the rest at once (the peer is dropped),
    /// however slowly the peer reads.
    #[test]
    fn relaying_never_waits_and_a_full_queue_refuses() {
        let outbox = Outbox::default();
        let started = Instant::now();
        let mut queued = 0;
        while outbox.try_send(vec![0; 1024 * 1024]).is_ok() {
            queued += 1;
        }
        assert_eq!(queued, MAX_QUEUED_BYTES / (1024 * 1024));
        assert_eq!(outbox.try_send(vec![0; 1024 * 1024]), Err(QueueError::Full));
        assert!(started.elapsed() < Duration::from_secs(1));
        // Taking one frame out makes room again.
        assert!(outbox.next().is_some());
        assert!(outbox.try_send(vec![0; 1024 * 1024]).is_ok());
    }

    /// A reply waits while the queue is past its share, and goes once the
    /// writer takes something; closing frees every waiter.
    #[test]
    fn replies_wait_for_room_and_closing_frees_them() {
        let outbox = Arc::new(Outbox::default());
        outbox.send(vec![0; REPLY_QUEUE_BYTES]).unwrap();
        let sent = Arc::new(AtomicBool::new(false));
        let waiter = {
            let (outbox, sent) = (Arc::clone(&outbox), Arc::clone(&sent));
            thread::spawn(move || {
                let result = outbox.send(vec![1; 10]);
                sent.store(true, Ordering::SeqCst);
                result
            })
        };
        thread::sleep(Duration::from_millis(100));
        assert!(!sent.load(Ordering::SeqCst), "a reply went past the cap");
        // Relayed messages still fit beside it.
        assert!(outbox.try_send(vec![2; 10]).is_ok());
        assert_eq!(outbox.next().map(|f| f.len()), Some(REPLY_QUEUE_BYTES));
        assert_eq!(waiter.join().unwrap(), Ok(()));
        assert_eq!(outbox.next(), Some(vec![2; 10]));
        assert_eq!(outbox.next(), Some(vec![1; 10]));

        outbox.send(vec![0; REPLY_QUEUE_BYTES]).unwrap();
        let waiter = {
            let outbox = Arc::clone(&outbox);
            thread::spawn(move || outbox.send(vec![1; 10]))
        };
        thread::sleep(Duration::from_millis(50));
        outbox.close();
        assert_eq!(waiter.join().unwrap(), Err(QueueError::Closed));
        assert_eq!(outbox.next(), None);
        assert_eq!(outbox.try_send(vec![0; 1]), Err(QueueError::Closed));
    }

    #[test]
    fn a_large_message_gets_time_for_its_size() {
        assert_eq!(deadline_for(0), MESSAGE_DEADLINE);
        assert_eq!(
            deadline_for(4 * 1024 * 1024),
            MESSAGE_DEADLINE + Duration::from_secs(256)
        );
    }
}
