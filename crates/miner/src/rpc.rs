//! Solo mining against a `kstd-node` over its local RPC.

use std::time::Duration;

use keystead_common::address;
use keystead_common::{Decode, Encode, Hash256};
use keystead_consensus::{Block, LockHash};
use serde_json::{json, Value};

use crate::work::{WorkError, WorkSource};

/// Longest a connection to the node may take to open (pentest F-33).
pub const RPC_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Longest one call may take from start to finish, and any one read or
/// write within it (pentest F-33: a node that accepted the connection and
/// never answered hung the miner, and its Ctrl-C, for good). A template
/// or a submit takes milliseconds on a working node.
pub const RPC_TIMEOUT: Duration = Duration::from_secs(10);
/// The most of a node's error message kept for the status line (pentest
/// F-36: the text was printed raw, up to 10 MiB of it).
pub const MAX_NODE_TEXT_CHARS: usize = 200;

/// `text` made safe to print on a terminal: control characters (escape
/// sequences start with one) and bidirectional overrides removed, and cut
/// to `max_chars`. For anything a node, a driver or a device says.
pub fn plain_text(text: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut kept = 0;
    for c in text.chars() {
        if c.is_control() || is_bidi_control(c) {
            continue;
        }
        if kept == max_chars {
            out.push('…');
            break;
        }
        out.push(c);
        kept += 1;
    }
    out
}

/// The Unicode characters that reorder text as displayed: they can make a
/// message read differently from what it says.
fn is_bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

pub struct RpcWork {
    url: String,
    token: String,
    /// Address prefix of the node's network, for sending the payout address.
    hrp: &'static str,
    /// One client for every call, with deadlines (pentest F-33).
    agent: ureq::Agent,
}

impl RpcWork {
    pub fn new(url: String, token: String, hrp: &'static str) -> Self {
        Self::with_timeouts(url, token, hrp, RPC_CONNECT_TIMEOUT, RPC_TIMEOUT)
    }

    fn with_timeouts(
        url: String,
        token: String,
        hrp: &'static str,
        connect: Duration,
        call: Duration,
    ) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(connect)
            .timeout_read(call)
            .timeout_write(call)
            .timeout(call)
            .build();
        RpcWork {
            url,
            token,
            hrp,
            agent,
        }
    }

    fn call(&self, method: &str, params: Value) -> Result<Value, WorkError> {
        let body = json!({"method": method, "params": params}).to_string();
        let response = self
            .agent
            .post(&self.url)
            .set("Authorization", &format!("Bearer {}", self.token))
            .send_string(&body);
        let text = match response {
            Ok(r) => r.into_string(),
            // The node answers errors with a JSON body too.
            Err(ureq::Error::Status(_, r)) => r.into_string(),
            Err(e) => return Err(WorkError::Other(format!("could not reach the node: {e}"))),
        }
        .map_err(|e| WorkError::Other(format!("could not read the node's reply: {e}")))?;
        let reply: Value = serde_json::from_str(&text)
            .map_err(|_| WorkError::Other("the node sent a malformed reply".into()))?;
        if let Some(message) = reply["error"]["message"].as_str() {
            return Err(WorkError::Other(format!(
                "the node said: {}",
                plain_text(message, MAX_NODE_TEXT_CHARS)
            )));
        }
        Ok(reply["result"].clone())
    }

    /// Asks the node which network it is on, to catch a mismatched setup
    /// before any work is done.
    pub fn network_name(&self) -> Result<String, WorkError> {
        self.call("getblockchaininfo", json!([]))?["network"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| WorkError::Other("the node did not say which network it is on".into()))
    }
}

impl WorkSource for RpcWork {
    fn tip(&self) -> Result<Hash256, WorkError> {
        self.call("getbestblockhash", json!([]))?
            .as_str()
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| WorkError::Other("the node sent a malformed block hash".into()))
    }

    fn tip_height(&self) -> Result<Option<u64>, WorkError> {
        self.call("getblockchaininfo", json!([]))?["height"]
            .as_u64()
            .map(Some)
            .ok_or_else(|| WorkError::Other("the node did not say its height".into()))
    }

    fn template(&self, finder: LockHash, algo: u8) -> Result<Block, WorkError> {
        let payout =
            address::encode(self.hrp, &finder.0).map_err(|e| WorkError::Other(e.to_string()))?;
        let name = keystead_consensus::multi::algo_name(algo)
            .ok_or_else(|| WorkError::Other(format!("unknown algorithm {algo}")))?;
        let reply = self.call("getblocktemplate", json!([payout, name]))?;
        let bytes = reply["hex"]
            .as_str()
            .and_then(|h| hex::decode(h).ok())
            .ok_or_else(|| WorkError::Other("the node sent malformed work".into()))?;
        Block::from_bytes(&bytes)
            .map_err(|e| WorkError::Other(format!("the node sent malformed work: {e}")))
    }

    fn submit(&self, block: &Block) -> Result<(), WorkError> {
        self.call("submitblock", json!([hex::encode(block.to_bytes())]))
            .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Instant;

    /// Pentest F-33: a node that takes the connection and never answers.
    /// Every call now gives up at its deadline instead of hanging.
    #[test]
    fn a_node_that_never_answers_does_not_hang_the_miner() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let (closed, held) = mpsc::channel::<()>();
        thread::spawn(move || {
            // Accepts each connection and holds it open, silent.
            let mut open = Vec::new();
            for stream in listener.incoming().flatten() {
                open.push(stream);
                if held.try_recv().is_ok() {
                    return;
                }
            }
        });
        let work = RpcWork::with_timeouts(
            url,
            "token".into(),
            "rkstd",
            Duration::from_secs(1),
            Duration::from_secs(1),
        );
        let (done, finished) = mpsc::channel();
        let started = Instant::now();
        thread::spawn(move || {
            let _ = done.send((work.tip().is_err(), work.tip_height().is_err()));
        });
        // Generous: before the fix this never returned at all.
        let outcome = finished.recv_timeout(Duration::from_secs(20));
        let _ = closed.send(());
        assert_eq!(outcome, Ok((true, true)), "a silent node hung the call");
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn the_default_deadlines_are_the_named_ones() {
        assert!(RPC_TIMEOUT <= Duration::from_secs(10));
        assert!(RPC_CONNECT_TIMEOUT <= RPC_TIMEOUT);
    }

    /// Pentest F-36: a node's error text reaches the terminal without
    /// escape sequences, reordering characters or megabytes of it.
    #[test]
    fn node_text_is_made_safe_to_print() {
        assert_eq!(
            plain_text("bad\u{1b}]0;owned\u{7}\u{1b}[2J block", 100),
            "bad]0;owned[2J block"
        );
        assert_eq!(plain_text("a\u{202e}b\u{2066}c\r\nd", 100), "abcd");
        assert_eq!(plain_text("\u{9b}31m", 100), "31m");
        let long = "x".repeat(10_000_000);
        let cut = plain_text(&long, MAX_NODE_TEXT_CHARS);
        assert_eq!(cut.chars().count(), MAX_NODE_TEXT_CHARS + 1);
        assert_eq!(plain_text("short", 5), "short");
    }

    /// A hostile node's error message, end to end through a call.
    #[test]
    fn a_nodes_error_message_is_cleaned() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 4_096];
                let _ = stream.read(&mut buf);
                let body = format!(
                    "{{\"error\":{{\"message\":\"\\u001b[31mhi{}\"}}}}",
                    "y".repeat(5_000)
                );
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        let work = RpcWork::new(url, "token".into(), "rkstd");
        let error = work.tip().unwrap_err().to_string();
        assert!(!error.contains('\u{1b}'), "{error}");
        assert!(error.chars().count() < MAX_NODE_TEXT_CHARS + 50, "{error}");
    }
}
