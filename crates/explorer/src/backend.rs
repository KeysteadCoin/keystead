//! Where the API's figures come from: the node's local JSON-RPC (read-only
//! calls only) and the pools' local stats listeners. A trait, so tests run
//! the API against a fake.

use std::io::Read;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::{json, Value};

/// Why a backend call gave no answer. Never shown to a caller: the API
/// answers "node unavailable" for both, so no RPC message, address or token
/// reaches the public.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BackendError {
    /// The node couldn't be reached, refused the token, or answered
    /// something that isn't JSON-RPC.
    #[error("node unavailable")]
    Unavailable,
    /// The node answered the call with an error.
    #[error("node refused the call (code {code})")]
    Rpc { code: i64, message: String },
}

impl BackendError {
    /// The node's own "block not found" for `getblock`, the one RPC error
    /// the API reads as an answer (a hash that isn't a block).
    pub fn is_block_not_found(&self) -> bool {
        matches!(self, BackendError::Rpc { message, .. } if message == "block not found")
    }
}

/// What the API reads.
pub trait Backend: Send + Sync {
    /// One call to the node's RPC.
    fn rpc(&self, method: &str, params: Value) -> Result<Value, BackendError>;
    /// A pool's stats, from its configured local stats URL; `None` if they
    /// can't be read.
    fn pool_stats(&self, url: &str) -> Option<Value>;
}

/// Largest RPC reply read: a block in hex (`getblock`, at most 2 MB of
/// hex for a 1 MB block) and the JSON around it, with room.
const MAX_RPC_REPLY: u64 = 8 * 1024 * 1024;
/// Largest pool stats reply read: they are a few hundred bytes.
const MAX_STATS_REPLY: u64 = 64 * 1024;

/// The node's local RPC on 127.0.0.1, authenticated as `kstd-cli` does:
/// the bearer token from the node's cookie file. The cookie is read again
/// for every call, since the node writes a new token each start.
pub struct NodeRpc {
    cookie: PathBuf,
    port: u16,
    agent: ureq::Agent,
}

impl NodeRpc {
    pub fn new(cookie: PathBuf, port: u16) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(2))
            .timeout(Duration::from_secs(10))
            .redirects(0)
            .build();
        NodeRpc {
            cookie,
            port,
            agent,
        }
    }
}

fn read_limited(reader: impl Read, limit: u64) -> Option<String> {
    let mut text = String::new();
    let mut limited = reader.take(limit + 1);
    limited.read_to_string(&mut text).ok()?;
    (text.len() as u64 <= limit).then_some(text)
}

impl Backend for NodeRpc {
    fn rpc(&self, method: &str, params: Value) -> Result<Value, BackendError> {
        let token = std::fs::read_to_string(&self.cookie).map_err(|_| BackendError::Unavailable)?;
        let body = json!({"method": method, "params": params}).to_string();
        let response = self
            .agent
            .post(&format!("http://127.0.0.1:{}/", self.port))
            .set("Authorization", &format!("Bearer {}", token.trim()))
            .set("Content-Type", "application/json")
            .send_string(&body);
        let response = match response {
            Ok(r) => r,
            // The node answers a refused call with a JSON body too; a 401
            // (a stale token) or anything else is "unavailable".
            Err(ureq::Error::Status(400, r)) => r,
            Err(_) => return Err(BackendError::Unavailable),
        };
        let text =
            read_limited(response.into_reader(), MAX_RPC_REPLY).ok_or(BackendError::Unavailable)?;
        let reply: Value = serde_json::from_str(&text).map_err(|_| BackendError::Unavailable)?;
        if reply["error"].is_null() {
            match reply.get("result") {
                Some(result) => Ok(result.clone()),
                None => Err(BackendError::Unavailable),
            }
        } else {
            Err(BackendError::Rpc {
                code: reply["error"]["code"].as_i64().unwrap_or(0),
                message: reply["error"]["message"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
            })
        }
    }

    fn pool_stats(&self, url: &str) -> Option<Value> {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(2))
            .timeout(Duration::from_secs(3))
            .redirects(0)
            .build();
        let response = agent.get(url).call().ok()?;
        let text = read_limited(response.into_reader(), MAX_STATS_REPLY)?;
        serde_json::from_str(&text).ok()
    }
}
