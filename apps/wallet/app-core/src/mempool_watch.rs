//! Where open swaps' Bitcoin and Litecoin locks are looked for in mempools
//! (HTLC pinning, `docs/design/htlc-pinning.md`, ADR 0117 mempool watch, a mainnet
//! gate for swaps). The checking itself, which trusts no source, is
//! `keystead_btc::mempool`; this module only says which services are asked
//! and carries the requests.
//!
//! Only an open swap's own lock outpoint is ever sent, and only while the
//! taker who gave the coin waits for the maker's claim: never the wallet's
//! addresses (`keystead_btc::mempool`, Privacy).

use std::io::Read;
use std::time::Duration;

use keystead_btc::bitcoin::Network as BitcoinNetwork;
use keystead_btc::mempool::MAX_RESPONSE_BYTES;
use keystead_btc::{
    CoreRpc, Esplora, LitecoinNetwork, MempoolError, MempoolSource, MempoolTransport, MempoolWatch,
};

/// One request's timeout. Short: the check runs inside the swap watcher's
/// tick, and a source that is slow counts as not answering this time.
const TIMEOUT: Duration = Duration::from_secs(5);

/// The chain whose mempools are watched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Chain {
    Bitcoin(BitcoinNetwork),
    Litecoin(LitecoinNetwork),
}

// DECISION #43 (option (a), recommended): two independent public
// Esplora-style APIs where they exist, plus the user's own node when named.
// Every answer is checked locally, so a source can only stay silent; the
// cost is that each learns which lock outpoints we ask about, and our IP.
fn public_apis(chain: Chain) -> &'static [&'static str] {
    match chain {
        Chain::Bitcoin(BitcoinNetwork::Bitcoin) => {
            &["https://mempool.space/api", "https://blockstream.info/api"]
        }
        Chain::Bitcoin(BitcoinNetwork::Signet) => &[
            "https://mempool.space/signet/api",
            "https://blockstream.info/signet/api",
        ],
        Chain::Bitcoin(BitcoinNetwork::Testnet4) => &["https://mempool.space/testnet4/api"],
        Chain::Bitcoin(BitcoinNetwork::Testnet) => &[
            "https://mempool.space/testnet/api",
            "https://blockstream.info/testnet/api",
        ],
        Chain::Litecoin(LitecoinNetwork::Mainnet) => &["https://litecoinspace.org/api"],
        Chain::Litecoin(LitecoinNetwork::Testnet) => &["https://litecoinspace.org/testnet/api"],
        // Regtest: only the developer's own node (below).
        _ => &[],
    }
}

/// How many sources must answer before a taker locks BTC or LTC, and for
/// the watch to count as working while a lock is open: two where two
/// exist, else one.
// DECISION #43
pub(crate) const WANTED_ANSWERING: usize = 2;

/// What [`WANTED_ANSWERING`] comes to for a watch of `configured` sources.
pub(crate) fn needed(configured: usize) -> usize {
    WANTED_ANSWERING.min(configured).max(1)
}

/// The sources for `chain`. `KEYSTEAD_BTC_MEMPOOL` / `KEYSTEAD_LTC_MEMPOOL`
/// (an Esplora URL) replaces the public ones; `KEYSTEAD_BTC_RPC` /
/// `KEYSTEAD_LTC_RPC` (`http://user:password@host:port`) adds the user's
/// own node. A Settings switch for both is a follow-up (Advanced mode).
pub(crate) fn sources(chain: Chain) -> MempoolWatch {
    let (esplora_var, rpc_var) = match chain {
        Chain::Bitcoin(_) => ("KEYSTEAD_BTC_MEMPOOL", "KEYSTEAD_BTC_RPC"),
        Chain::Litecoin(_) => ("KEYSTEAD_LTC_MEMPOOL", "KEYSTEAD_LTC_RPC"),
    };
    let mut list: Vec<Box<dyn MempoolSource>> = Vec::new();
    match std::env::var(esplora_var) {
        Ok(url) if !url.trim().is_empty() => {
            list.push(Box::new(Esplora::new(url.trim(), Https::new())));
        }
        _ => {
            for url in public_apis(chain) {
                list.push(Box::new(Esplora::new(url, Https::new())));
            }
        }
    }
    if let Ok(text) = std::env::var(rpc_var) {
        if let Some((url, auth)) = split_auth(text.trim()) {
            list.push(Box::new(CoreRpc::new(&url, auth, Https::new())));
        }
    }
    MempoolWatch::new(list)
}

/// `http://user:pw@host:port/` as the URL without credentials and the
/// `user:pw` part. `None` for anything that isn't http(s).
fn split_auth(text: &str) -> Option<(String, Option<String>)> {
    let (scheme, rest) = text.split_once("://")?;
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let (authority, path) = rest.split_once('/').map_or((rest, ""), |(a, p)| (a, p));
    let (auth, host) = match authority.rsplit_once('@') {
        Some((auth, host)) => (Some(auth.to_string()), host),
        None => (None, authority),
    };
    let url = if path.is_empty() {
        format!("{scheme}://{host}")
    } else {
        format!("{scheme}://{host}/{path}")
    };
    Some((url, auth))
}

/// Standard base64 of `bytes`, for HTTP basic authentication only.
fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for (i, shift) in [18u32, 12, 6, 0].into_iter().enumerate() {
            if i <= chunk.len() {
                out.push(char::from(TABLE[((n >> shift) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// HTTPS (or plain HTTP to the user's own node) with a short timeout, no
/// redirects, and a cap on what is read.
pub(crate) struct Https {
    agent: ureq::Agent,
}

impl Https {
    pub(crate) fn new() -> Self {
        Https {
            agent: ureq::AgentBuilder::new()
                .timeout(TIMEOUT)
                .redirects(0)
                .build(),
        }
    }

    fn read(response: Result<ureq::Response, ureq::Error>) -> Result<Vec<u8>, MempoolError> {
        let response = match response {
            Ok(r) => r,
            Err(ureq::Error::Status(code, r)) => {
                // A JSON-RPC error (e.g. method not found) comes with a
                // non-200 status but a body worth reading.
                if code == 500 || (code == 404 && r.content_type() == "application/json") {
                    r
                } else {
                    return Err(MempoolError::Status(code));
                }
            }
            Err(ureq::Error::Transport(_)) => return Err(MempoolError::Unreachable),
        };
        let mut out = Vec::new();
        response
            .into_reader()
            .take(MAX_RESPONSE_BYTES as u64 + 1)
            .read_to_end(&mut out)
            .map_err(|_| MempoolError::Unreachable)?;
        if out.len() > MAX_RESPONSE_BYTES {
            return Err(MempoolError::TooBig);
        }
        Ok(out)
    }
}

impl MempoolTransport for Https {
    fn get(&self, url: &str) -> Result<Vec<u8>, MempoolError> {
        Self::read(self.agent.get(url).call())
    }

    fn post_json(
        &self,
        url: &str,
        body: &[u8],
        basic_auth: Option<&str>,
    ) -> Result<Vec<u8>, MempoolError> {
        let mut request = self.agent.post(url).set("Content-Type", "application/json");
        if let Some(auth) = basic_auth {
            request = request.set(
                "Authorization",
                &format!("Basic {}", base64(auth.as_bytes())),
            );
        }
        Self::read(request.send_bytes(body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_the_standard_vectors() {
        // RFC 4648 §10.
        for (plain, coded) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(plain.as_bytes()), coded);
        }
    }

    #[test]
    fn a_node_url_is_split_from_its_credentials() {
        assert_eq!(
            split_auth("http://user:pw@127.0.0.1:18443"),
            Some((
                "http://127.0.0.1:18443".to_string(),
                Some("user:pw".to_string())
            ))
        );
        assert_eq!(
            split_auth("http://127.0.0.1:18443/wallet/x"),
            Some(("http://127.0.0.1:18443/wallet/x".to_string(), None))
        );
        assert_eq!(split_auth("file:///etc/passwd"), None);
        assert_eq!(split_auth("127.0.0.1:18443"), None);
    }

    #[test]
    fn each_network_has_its_own_services_and_mainnet_two() {
        assert_eq!(
            public_apis(Chain::Bitcoin(BitcoinNetwork::Bitcoin)).len(),
            2
        );
        assert_eq!(public_apis(Chain::Bitcoin(BitcoinNetwork::Signet)).len(), 2);
        assert!(public_apis(Chain::Bitcoin(BitcoinNetwork::Regtest)).is_empty());
        assert!(public_apis(Chain::Litecoin(LitecoinNetwork::Regtest)).is_empty());
        for url in public_apis(Chain::Litecoin(LitecoinNetwork::Testnet)) {
            assert!(url.starts_with("https://") && url.contains("/testnet/"));
        }
        assert_eq!(needed(0), 1);
        assert_eq!(needed(1), 1);
        assert_eq!(needed(3), 2);
    }
}
