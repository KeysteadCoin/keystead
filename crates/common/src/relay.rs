//! A byte relay between an encrypted connection and a local socket, so code
//! written for a plain `TcpStream` (stratum on both sides) can run over TLS
//! unchanged (ADR 0118). Only `std`: the TLS itself is the caller's.
//!
//! The local socket pair is made on the loopback interface and checked: the
//! connection accepted must be the one this process just made, so another
//! program on the computer can't slip into it.

use std::io::{self, ErrorKind, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::time::Duration;

/// How long each side is waited on before the other is looked at. A line
/// waits at most about twice this.
pub const POLL: Duration = Duration::from_millis(50);
/// How long a write to either side may block.
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
/// One read's worth.
const CHUNK: usize = 16 * 1024;

/// Two connected loopback sockets: (this process's end, the other end).
/// Refused if what was accepted isn't the connection made here.
pub fn local_pair() -> io::Result<(TcpStream, TcpStream)> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let ours = TcpStream::connect(listener.local_addr()?)?;
    let (theirs, from) = listener.accept()?;
    if from != ours.local_addr()? {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            "another program connected to the local relay",
        ));
    }
    for s in [&ours, &theirs] {
        s.set_nodelay(true)?;
    }
    Ok((ours, theirs))
}

fn idle(e: &io::Error) -> bool {
    matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut)
}

/// Relays bytes between `remote` and `local` until either side closes or
/// fails, then shuts `local`. `remote`'s socket must already have read and
/// write timeouts (a read timeout of about [`POLL`]): a read that times out
/// is "nothing yet", never an end. Returns how it ended, for logs.
pub fn relay<S: Read + Write>(mut remote: S, mut local: TcpStream) -> io::Result<()> {
    local.set_read_timeout(Some(POLL))?;
    local.set_write_timeout(Some(WRITE_TIMEOUT))?;
    let mut buf = vec![0u8; CHUNK];
    let ended = loop {
        match remote.read(&mut buf) {
            Ok(0) => break Ok(()),
            Ok(n) => {
                if let Err(e) = local.write_all(&buf[..n]) {
                    break Err(e);
                }
            }
            Err(e) if idle(&e) => {}
            Err(e) => break Err(e),
        }
        match local.read(&mut buf) {
            Ok(0) => break Ok(()),
            Ok(n) => {
                if let Err(e) = remote.write_all(&buf[..n]).and_then(|()| remote.flush()) {
                    break Err(e);
                }
            }
            Err(e) if idle(&e) => {}
            Err(e) => break Err(e),
        }
    };
    let _ = local.shutdown(Shutdown::Both);
    ended
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};

    #[test]
    fn a_local_pair_is_connected_both_ways() {
        let (mut a, mut b) = local_pair().unwrap();
        a.write_all(b"ping\n").unwrap();
        let mut line = String::new();
        BufReader::new(&mut b).read_line(&mut line).unwrap();
        assert_eq!(line, "ping\n");
        b.write_all(b"pong\n").unwrap();
        line.clear();
        BufReader::new(&mut a).read_line(&mut line).unwrap();
        assert_eq!(line, "pong\n");
    }

    #[test]
    fn bytes_cross_the_relay_both_ways_and_it_ends_with_either_side() {
        // A "remote" that is just another socket pair, standing in for TLS.
        let (remote_near, mut remote_far) = local_pair().unwrap();
        remote_near.set_read_timeout(Some(POLL)).unwrap();
        remote_near.set_write_timeout(Some(WRITE_TIMEOUT)).unwrap();
        let (local_relay_end, mut local_user) = local_pair().unwrap();
        let relay = std::thread::spawn(move || relay(remote_near, local_relay_end));

        remote_far.write_all(b"job 1\n").unwrap();
        let mut line = String::new();
        BufReader::new(&mut local_user)
            .read_line(&mut line)
            .unwrap();
        assert_eq!(line, "job 1\n");
        // A quiet spell is not an end.
        std::thread::sleep(POLL * 4);
        local_user.write_all(b"share 1\n").unwrap();
        line.clear();
        BufReader::new(&mut remote_far)
            .read_line(&mut line)
            .unwrap();
        assert_eq!(line, "share 1\n");

        // The remote closes: the relay ends and closes the local side.
        drop(remote_far);
        relay.join().unwrap().unwrap();
        let mut rest = Vec::new();
        assert_eq!(local_user.read_to_end(&mut rest).unwrap(), 0);
    }
}
