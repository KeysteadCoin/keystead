//! HTTP to a Monero node, for monero-oxide's daemon client (its review
//! for stage 2: Keystead's own transport rather than the library's
//! simple-request). Blocking `ureq` with a timeout, no redirects, HTTP 200
//! only, the right `Content-Type`, and a cap on what is read: each answer
//! is hostile input (engineering-rules.md), and one oversized answer could otherwise
//! make the parsers allocate far more (review, M4).

use std::io::Read;
use std::time::Duration;

use monero_interface::InterfaceError;

use crate::tls::{pinned_config, Fallback, SpkiPin, TlsError};

/// The most read of one answer: a batch of a few blocks is far smaller.
pub const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
/// The output distribution of the whole chain (decoy selection, XMR stage
/// 3) is one 8-byte count per block, about 18 MB on stagenet: that route
/// alone may be larger. Its parse allocates no more than its size.
pub const MAX_DISTRIBUTION_BYTES: usize = 64 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(20);

/// One node's base URL (`http://host:port` or `https://host:port`).
#[derive(Clone)]
pub struct UreqTransport {
    base: String,
    agent: ureq::Agent,
}

impl UreqTransport {
    /// Plain HTTP (stagenet's public nodes, or the user's own node), or
    /// HTTPS with ureq's usual certificate checks (Mozilla's roots) and no
    /// pin.
    pub fn new(base: &str) -> UreqTransport {
        UreqTransport {
            base: base.trim_end_matches('/').to_string(),
            agent: ureq::AgentBuilder::new()
                .timeout(TIMEOUT)
                .redirects(0)
                .build(),
        }
    }

    /// HTTPS only, the server's key one of `pins` (or, with
    /// [`Fallback::LetsEncrypt`], a Let's Encrypt chain for the same name)
    /// on top of the usual checks (`tls`; mainnet's public nodes, PENDING
    /// #87). A base that isn't `https://` is refused, so a pinned node is
    /// never reached in the clear.
    pub fn pinned(
        base: &str,
        pins: &[SpkiPin],
        fallback: Fallback,
    ) -> Result<UreqTransport, TlsError> {
        if !base.starts_with("https://") {
            return Err(TlsError::Setup(
                "a pinned node is reached over HTTPS only".into(),
            ));
        }
        let config = pinned_config(pins, fallback)?;
        Ok(UreqTransport {
            base: base.trim_end_matches('/').to_string(),
            agent: ureq::AgentBuilder::new()
                .timeout(TIMEOUT)
                .redirects(0)
                .tls_config(config)
                .build(),
        })
    }

    pub(crate) fn post_blocking(
        &self,
        route: &str,
        body: &[u8],
        limit: Option<usize>,
    ) -> Result<Vec<u8>, InterfaceError> {
        let cap = if route.contains("get_output_distribution") {
            MAX_DISTRIBUTION_BYTES
        } else {
            MAX_RESPONSE_BYTES
        };
        let limit = limit.unwrap_or(cap).min(cap);
        let content_type = if route.ends_with(".bin") {
            "application/octet-stream"
        } else {
            "application/json"
        };
        let url = format!("{}/{}", self.base, route.trim_start_matches('/'));
        let response = self
            .agent
            .post(&url)
            .set("Content-Type", content_type)
            .send_bytes(body)
            .map_err(|e| InterfaceError::InterfaceError(format!("unreachable: {e}")))?;
        if response.status() != 200 {
            return Err(InterfaceError::InterfaceError(format!(
                "HTTP {}",
                response.status()
            )));
        }
        let mut out = Vec::new();
        response
            .into_reader()
            .take(u64::try_from(limit).unwrap_or(u64::MAX).saturating_add(1))
            .read_to_end(&mut out)
            .map_err(|_| InterfaceError::InterfaceError("couldn't read the answer".into()))?;
        if out.len() > limit {
            return Err(InterfaceError::InvalidInterface(
                "the node's answer was too long".into(),
            ));
        }
        Ok(out)
    }
}

impl monero_daemon_rpc::HttpTransport for UreqTransport {
    fn post(
        &self,
        route: &str,
        body: Vec<u8>,
        response_size_limit: Option<usize>,
    ) -> impl Send + core::future::Future<Output = Result<Vec<u8>, InterfaceError>> {
        // The request is made now, blocking; the future only hands back its
        // result. The daemon client's futures run one at a time on
        // `futures_executor::block_on`, never raced (they aren't
        // cancel-safe, review of stage 2).
        let result = self.post_blocking(route, &body, response_size_limit);
        async move { result }
    }
}
