//! The API's paths, and every check on them, made before anything reaches
//! the node. A request target is hostile until it parses here.
//!
//! - At most [`MAX_TARGET`] bytes, from a small set of characters (letters,
//!   digits, `/`, `?`, `=`, `&`, `-`, `_`): no `%` (so no percent-encoded
//!   `.` or `/`), no `.` (so no `..`), no spaces, control or non-ASCII
//!   characters, no backslash. Nothing is ever decoded.
//! - No empty segment (`//`), no trailing slash.
//! - A query only on the lists, `/blocks` and `/address/...`: `limit` and
//!   `before`, each at most once and nothing else; limits 1 to
//!   [`MAX_LIMIT`]. And on the `getdifficulty` and `getnetworkhashps`
//!   aliases: `algo`, once, one of the four algorithms' names.
//! - The compatibility aliases (Iquidus and Esplora explorers' paths) sit
//!   beside the API, under the network's root (`/testnet/api/...`,
//!   `/testnet/ext/...`), not under `/v1`; only the ones listed here.
//! - Heights 1 to 10 digits; hashes exactly 64 hex digits; addresses a
//!   valid Bech32m KSTD address of this network.

use keystead_common::address;
use keystead_consensus::multi::{algo_name, ALGOS};

/// Longest request target taken (an address path is under 150).
pub const MAX_TARGET: usize = 256;
/// Most items one list answer gives (`/blocks`, an address's transactions).
pub const MAX_LIMIT: u64 = 100;
pub const DEFAULT_BLOCKS_LIMIT: u64 = 15;
pub const DEFAULT_ADDRESS_LIMIT: u64 = 25;
/// Longest address looked at (Bech32 strings are at most 90 characters).
const MAX_ADDRESS: usize = 100;

/// Where an address's list continues: transactions in blocks below
/// `height`, or with `position` also those earlier in block `height`.
/// Written `H` or `H-P` (the `next` an answer gives).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cursor {
    pub height: u64,
    pub position: Option<u64>,
}

impl Cursor {
    fn parse(s: &str) -> Option<Cursor> {
        match s.split_once('-') {
            None => Some(Cursor {
                height: is_height(s)?,
                position: None,
            }),
            Some((h, p)) => Some(Cursor {
                height: is_height(h)?,
                position: Some(is_height(p)?),
            }),
        }
    }

    /// The text form, as an answer's `next` gives it.
    pub fn text(&self) -> String {
        match self.position {
            Some(p) => format!("{}-{p}", self.height),
            None => self.height.to_string(),
        }
    }
}

/// A request the API answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    Summary,
    /// Newest first: `limit` blocks below height `before` (from the tip
    /// without it).
    Blocks {
        limit: u64,
        before: Option<u64>,
    },
    Block {
        height: u64,
    },
    /// A block by its hash, in lowercase hex.
    BlockHash {
        hash: String,
    },
    /// A transaction by its id, in lowercase hex.
    Tx {
        txid: String,
    },
    /// A block hash or a transaction id, in lowercase hex.
    Search {
        hash: String,
    },
    /// A valid address of this network, by the lock hash it encodes, and
    /// which page of its transactions.
    Address {
        lock: [u8; 32],
        limit: u64,
        before: Option<Cursor>,
    },
    /// Staking totals.
    Stake,
    /// The dev and LP funds, and emission.
    Funds,
    Pools,
    Supply,
    SupplyTotal,
    /// The circulating supply as a bare number (ADR 0125).
    SupplyCirculating,
    /// The figures coin trackers and listing sites read.
    Stats,
    /// The tip's height as a bare number: Iquidus's `/api/getblockcount`
    /// and Esplora's `/api/blocks/tip/height`.
    BlockCount,
    /// The tip's hash as bare hex: Esplora's `/api/blocks/tip/hash`.
    TipHash,
    /// Iquidus's `/api/getdifficulty`: every lane's difficulty (JSON), or
    /// one lane's as a bare number with `?algo=`.
    Difficulty {
        algo: Option<u8>,
    },
    /// Iquidus's `/api/getnetworkhashps`: every lane's estimated hashrate
    /// (JSON), or one lane's as a bare number with `?algo=`. Lanes hash
    /// different functions, so there is no one total to give.
    NetworkHashps {
        algo: Option<u8>,
    },
    /// Iquidus's `/ext/getmoneysupply`: coins issued, a bare number.
    MoneySupply,
    /// The network page's counts: nodes by country and release (from the
    /// seed servers), active addresses (docs/design/network-stats.md).
    Network,
}

impl Route {
    /// The key a response is cached under: the parsed request, so
    /// `/blocks` and `/blocks?limit=15` share one entry.
    pub fn cache_key(&self) -> String {
        format!("{self:?}")
    }

    /// Answered as a bare `text/plain` value rather than JSON.
    pub fn is_text(&self) -> bool {
        matches!(
            self,
            Route::SupplyTotal
                | Route::SupplyCirculating
                | Route::BlockCount
                | Route::TipHash
                | Route::MoneySupply
                | Route::Difficulty { algo: Some(_) }
                | Route::NetworkHashps { algo: Some(_) }
        )
    }

    /// The listing-site figures, kept the longer stats cache time: they
    /// change once a block at most, and are polled by machines.
    pub fn is_stats(&self) -> bool {
        self.is_text()
            || matches!(
                self,
                Route::Stats
                    | Route::Supply
                    | Route::Difficulty { algo: None }
                    | Route::NetworkHashps { algo: None }
            )
    }
}

/// An algorithm by the name the API uses for it (`sha256d`, `scrypt`,
/// `randomx`, `kawpow`).
pub fn algo_by_name(name: &str) -> Option<u8> {
    (0..ALGOS as u8).find(|a| algo_name(*a) == Some(name))
}

/// The `algo=` query of the per-lane aliases: absent, or exactly one
/// known algorithm. `None` if malformed.
fn algo_query(query: Option<&str>) -> Option<Option<u8>> {
    match query {
        None => Some(None),
        Some(q) => {
            let value = q.strip_prefix("algo=")?;
            algo_by_name(value).map(Some)
        }
    }
}

/// What a request target is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Parsed {
    Route(Route),
    /// Malformed: refused with 400.
    Bad,
    /// Well-formed but nothing is there: 404.
    NotFound,
}

fn allowed(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'/' | b'?' | b'=' | b'&' | b'-' | b'_')
}

fn is_height(s: &str) -> Option<u64> {
    if (1..=10).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit()) {
        s.parse().ok()
    } else {
        None
    }
}

fn is_hash(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// A list's query: `limit` (1 to [`MAX_LIMIT`], `default` without it) and
/// the raw `before`, each at most once, nothing else. `None` if malformed.
fn list_query(query: Option<&str>, default: u64) -> Option<(u64, Option<&str>)> {
    let mut limit = None;
    let mut before = None;
    if let Some(q) = query {
        for pair in q.split('&') {
            let (key, value) = pair.split_once('=')?;
            let slot = match key {
                "limit" => &mut limit,
                "before" => &mut before,
                _ => return None,
            };
            if value.is_empty() || slot.replace(value).is_some() {
                return None;
            }
        }
    }
    let limit = match limit {
        None => default,
        Some(l) => is_height(l).filter(|n| (1..=MAX_LIMIT).contains(n))?,
    };
    Some((limit, before))
}

/// Parses `target` (the request line's path and query, as sent) for the
/// API under `prefix` (such as `/testnet/v1`) on the network whose
/// addresses start with `hrp`.
pub fn parse(target: &str, prefix: &str, hrp: &str) -> Parsed {
    if target.is_empty() || target.len() > MAX_TARGET || !target.bytes().all(allowed) {
        return Parsed::Bad;
    }
    let (path, query) = match target.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (target, None),
    };
    if path.contains("//") {
        return Parsed::Bad;
    }
    // The compatibility aliases, under the network's root (the prefix
    // without its `/v1`).
    if let Some(root) = prefix.strip_suffix("/v1") {
        if let Some(rest) = path.strip_prefix(root) {
            let alias = match rest {
                "/api/getblockcount" | "/api/blocks/tip/height" => Some(Route::BlockCount),
                "/api/blocks/tip/hash" => Some(Route::TipHash),
                "/ext/getmoneysupply" => Some(Route::MoneySupply),
                "/api/getdifficulty" | "/api/getnetworkhashps" => {
                    let Some(algo) = algo_query(query) else {
                        return Parsed::Bad;
                    };
                    return Parsed::Route(if rest == "/api/getdifficulty" {
                        Route::Difficulty { algo }
                    } else {
                        Route::NetworkHashps { algo }
                    });
                }
                _ => None,
            };
            if let Some(route) = alias {
                if query.is_some() {
                    return Parsed::Bad;
                }
                return Parsed::Route(route);
            }
        }
    }
    let Some(rest) = path
        .strip_prefix(prefix)
        .and_then(|rest| rest.strip_prefix('/'))
    else {
        return Parsed::NotFound;
    };
    let segments: Vec<&str> = rest.split('/').collect();
    let route = match segments.as_slice() {
        ["summary"] => Route::Summary,
        ["blocks"] => {
            let Some((limit, before)) = list_query(query, DEFAULT_BLOCKS_LIMIT) else {
                return Parsed::Bad;
            };
            let before = match before.map(is_height) {
                None => None,
                Some(Some(b)) => Some(b),
                Some(None) => return Parsed::Bad,
            };
            return Parsed::Route(Route::Blocks { limit, before });
        }
        ["block", id] => {
            if let Some(height) = is_height(id) {
                Route::Block { height }
            } else if is_hash(id) {
                Route::BlockHash {
                    hash: id.to_ascii_lowercase(),
                }
            } else {
                return Parsed::Bad;
            }
        }
        ["tx", txid] => {
            if !is_hash(txid) {
                return Parsed::Bad;
            }
            Route::Tx {
                txid: txid.to_ascii_lowercase(),
            }
        }
        ["search", hash] => {
            if !is_hash(hash) {
                return Parsed::Bad;
            }
            Route::Search {
                hash: hash.to_ascii_lowercase(),
            }
        }
        ["address", addr] => {
            if addr.len() > MAX_ADDRESS {
                return Parsed::Bad;
            }
            let Ok(lock) = address::decode(hrp, addr) else {
                return Parsed::Bad;
            };
            let Some((limit, before)) = list_query(query, DEFAULT_ADDRESS_LIMIT) else {
                return Parsed::Bad;
            };
            let before = match before.map(Cursor::parse) {
                None => None,
                Some(Some(c)) => Some(c),
                Some(None) => return Parsed::Bad,
            };
            return Parsed::Route(Route::Address {
                lock,
                limit,
                before,
            });
        }
        ["stake"] => Route::Stake,
        ["funds"] => Route::Funds,
        ["pools"] => Route::Pools,
        ["network"] => Route::Network,
        ["supply"] => Route::Supply,
        ["supply", "total"] => Route::SupplyTotal,
        ["supply", "circulating"] => Route::SupplyCirculating,
        ["stats"] => Route::Stats,
        _ => return Parsed::NotFound,
    };
    // Only the lists take a query.
    if query.is_some() {
        return Parsed::Bad;
    }
    Parsed::Route(route)
}

#[cfg(test)]
mod tests {
    use super::*;

    const P: &str = "/testnet/v1";
    const HRP: &str = "tkstd";

    fn p(target: &str) -> Parsed {
        parse(target, P, HRP)
    }

    fn address() -> String {
        address::encode(HRP, &[7; 32]).unwrap()
    }

    fn blocks(limit: u64, before: Option<u64>) -> Parsed {
        Parsed::Route(Route::Blocks { limit, before })
    }

    #[test]
    fn every_endpoint_parses() {
        let r = |route| Parsed::Route(route);
        assert_eq!(p("/testnet/v1/summary"), r(Route::Summary));
        assert_eq!(p("/testnet/v1/blocks"), blocks(15, None));
        assert_eq!(p("/testnet/v1/blocks?limit=100"), blocks(100, None));
        assert_eq!(p("/testnet/v1/blocks?limit=1"), blocks(1, None));
        assert_eq!(p("/testnet/v1/blocks?before=4000"), blocks(15, Some(4000)));
        assert_eq!(
            p("/testnet/v1/blocks?before=4000&limit=25"),
            blocks(25, Some(4000))
        );
        assert_eq!(
            p("/testnet/v1/blocks?limit=25&before=0"),
            blocks(25, Some(0))
        );
        assert_eq!(p("/testnet/v1/block/0"), r(Route::Block { height: 0 }));
        assert_eq!(
            p("/testnet/v1/block/9999999999"),
            r(Route::Block {
                height: 9_999_999_999
            })
        );
        let upper = "AB".repeat(32);
        assert_eq!(
            p(&format!("/testnet/v1/block/{upper}")),
            r(Route::BlockHash {
                hash: "ab".repeat(32)
            })
        );
        assert_eq!(
            p(&format!("/testnet/v1/tx/{upper}")),
            r(Route::Tx {
                txid: "ab".repeat(32)
            })
        );
        assert_eq!(
            p(&format!("/testnet/v1/search/{upper}")),
            r(Route::Search {
                hash: "ab".repeat(32)
            })
        );
        let addr = |limit, before| {
            r(Route::Address {
                lock: [7; 32],
                limit,
                before,
            })
        };
        assert_eq!(
            p(&format!("/testnet/v1/address/{}", address())),
            addr(25, None)
        );
        assert_eq!(
            p(&format!("/testnet/v1/address/{}?limit=100", address())),
            addr(100, None)
        );
        assert_eq!(
            p(&format!("/testnet/v1/address/{}?before=120", address())),
            addr(
                25,
                Some(Cursor {
                    height: 120,
                    position: None
                })
            )
        );
        assert_eq!(
            p(&format!(
                "/testnet/v1/address/{}?before=120-3&limit=5",
                address()
            )),
            addr(
                5,
                Some(Cursor {
                    height: 120,
                    position: Some(3)
                })
            )
        );
        assert_eq!(p("/testnet/v1/stake"), r(Route::Stake));
        assert_eq!(p("/testnet/v1/funds"), r(Route::Funds));
        assert_eq!(p("/testnet/v1/pools"), r(Route::Pools));
        assert_eq!(p("/testnet/v1/network"), r(Route::Network));
        assert_eq!(p("/testnet/v1/supply"), r(Route::Supply));
        assert_eq!(p("/testnet/v1/supply/total"), r(Route::SupplyTotal));
        // Both spellings of the default share a cache entry.
        assert_eq!(
            Route::Blocks {
                limit: 15,
                before: None
            }
            .cache_key(),
            match p("/testnet/v1/blocks?limit=15") {
                Parsed::Route(route) => route.cache_key(),
                other => panic!("{other:?}"),
            }
        );
    }

    #[test]
    fn the_listing_routes_and_aliases_parse() {
        let r = |route| Parsed::Route(route);
        assert_eq!(p("/testnet/v1/stats"), r(Route::Stats));
        assert_eq!(
            p("/testnet/v1/supply/circulating"),
            r(Route::SupplyCirculating)
        );
        assert_eq!(p("/testnet/api/getblockcount"), r(Route::BlockCount));
        assert_eq!(p("/testnet/api/blocks/tip/height"), r(Route::BlockCount));
        assert_eq!(p("/testnet/api/blocks/tip/hash"), r(Route::TipHash));
        assert_eq!(p("/testnet/ext/getmoneysupply"), r(Route::MoneySupply));
        assert_eq!(
            p("/testnet/api/getdifficulty"),
            r(Route::Difficulty { algo: None })
        );
        assert_eq!(
            p("/testnet/api/getnetworkhashps"),
            r(Route::NetworkHashps { algo: None })
        );
        for (name, algo) in [("sha256d", 0), ("scrypt", 1), ("randomx", 2), ("kawpow", 3)] {
            assert_eq!(algo_by_name(name), Some(algo));
            assert_eq!(
                p(&format!("/testnet/api/getdifficulty?algo={name}")),
                r(Route::Difficulty { algo: Some(algo) })
            );
            assert_eq!(
                p(&format!("/testnet/api/getnetworkhashps?algo={name}")),
                r(Route::NetworkHashps { algo: Some(algo) })
            );
        }
        // Another network's root is another network's.
        assert_eq!(p("/mainnet/api/getblockcount"), Parsed::NotFound);
        assert_eq!(
            parse("/mainnet/api/getblockcount", "/mainnet/v1", "kstd"),
            r(Route::BlockCount)
        );
        // Bare-number routes and the longer-cached ones.
        for route in [
            Route::SupplyTotal,
            Route::SupplyCirculating,
            Route::BlockCount,
            Route::TipHash,
            Route::MoneySupply,
            Route::Difficulty { algo: Some(0) },
            Route::NetworkHashps { algo: Some(3) },
        ] {
            assert!(route.is_text() && route.is_stats(), "{route:?}");
        }
        for route in [
            Route::Stats,
            Route::Supply,
            Route::Difficulty { algo: None },
            Route::NetworkHashps { algo: None },
        ] {
            assert!(!route.is_text() && route.is_stats(), "{route:?}");
        }
        for route in [Route::Summary, Route::Funds, Route::Stake, Route::Pools] {
            assert!(!route.is_text() && !route.is_stats(), "{route:?}");
        }
    }

    /// A small deterministic fuzz of the paths and query parameters,
    /// run with every test (the full one is `fuzz/public_api_route`):
    /// targets built from real pieces, mutated, never panic, and whatever
    /// parses stays within bounds.
    #[test]
    fn mutated_targets_never_escape_their_bounds() {
        const PIECES: &[&str] = &[
            "/testnet",
            "/mainnet",
            "/v1",
            "/api",
            "/ext",
            "/stats",
            "/supply",
            "/total",
            "/circulating",
            "/getblockcount",
            "/getdifficulty",
            "/getnetworkhashps",
            "/getmoneysupply",
            "/blocks",
            "/tip",
            "/height",
            "/hash",
            "/block",
            "/address",
            "?",
            "&",
            "=",
            "algo",
            "limit",
            "before",
            "sha256d",
            "scrypt",
            "randomx",
            "kawpow",
            "0",
            "1",
            "100",
            "101",
            "99999999999",
            "-",
            "-1",
            "_",
            "/",
            "//",
            ".",
            "%2e",
            "ab",
            "AB",
            "\u{0}",
            "\u{e9}",
            " ",
        ];
        let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        const VALID: &[&str] = &[
            "/testnet/v1/stats",
            "/testnet/v1/supply/circulating",
            "/testnet/v1/supply/total",
            "/testnet/v1/blocks?limit=25&before=4000",
            "/testnet/api/getdifficulty?algo=scrypt",
            "/testnet/api/getnetworkhashps?algo=kawpow",
            "/testnet/api/getblockcount",
            "/testnet/api/blocks/tip/hash",
            "/testnet/ext/getmoneysupply",
            "/mainnet/v1/stats",
            "/mainnet/api/getdifficulty",
        ];
        let mut parsed = 0;
        for _ in 0..200_000 {
            // A valid target with 0 to 3 mutations: a piece inserted, a
            // stretch cut out, or a piece appended.
            let mut target = VALID[(next() % VALID.len() as u64) as usize].to_string();
            for _ in 0..(next() % 4) {
                let piece = PIECES[(next() % PIECES.len() as u64) as usize];
                let at = (next() % (target.len() as u64 + 1)) as usize;
                let at = (0..=at)
                    .rev()
                    .find(|i| target.is_char_boundary(*i))
                    .unwrap_or(0);
                match next() % 3 {
                    0 => target.insert_str(at, piece),
                    1 => {
                        let to = (at + (next() % 6) as usize).min(target.len());
                        if target.is_char_boundary(to) {
                            target.replace_range(at..to, "");
                        }
                    }
                    _ => target.push_str(piece),
                }
            }
            for (prefix, hrp) in [("/testnet/v1", "tkstd"), ("/mainnet/v1", "kstd")] {
                let Parsed::Route(route) = parse(&target, prefix, hrp) else {
                    continue;
                };
                parsed += 1;
                assert!(target.len() <= MAX_TARGET && target.bytes().all(allowed));
                assert!(!route.is_text() || route.is_stats());
                match route {
                    Route::Blocks { limit, .. } | Route::Address { limit, .. } => {
                        assert!((1..=MAX_LIMIT).contains(&limit), "{target}");
                    }
                    Route::Difficulty { algo: Some(a) }
                    | Route::NetworkHashps { algo: Some(a) } => {
                        assert!(usize::from(a) < ALGOS, "{target}");
                    }
                    _ => {}
                }
            }
        }
        // The pieces do reach the routes, not only the refusals.
        assert!(parsed > 1_000, "{parsed}");
    }

    #[test]
    fn a_cursor_reads_back_as_written() {
        for text in ["0", "120", "120-0", "120-3"] {
            assert_eq!(Cursor::parse(text).unwrap().text(), text);
        }
    }

    #[test]
    fn list_queries_outside_their_bounds_are_refused() {
        for bad in [
            "limit=0",
            "limit=101",
            "limit=",
            "limit=-1",
            "limit=1&limit=2",
            "limit=99999999999",
            "before=",
            "before=-1",
            "before=1-2",
            "before=1&before=2",
            "before=12345678901",
            "count=5",
            "limit=5&x=1",
            "limit",
            "&",
            "",
        ] {
            assert_eq!(
                p(&format!("/testnet/v1/blocks?{bad}")),
                Parsed::Bad,
                "{bad}"
            );
        }
        for bad in [
            "limit=0",
            "limit=101",
            "before=",
            "before=1-",
            "before=-1",
            "before=1-2-3",
            "before=a",
            "before=1&before=1",
            "x=1",
            "",
        ] {
            assert_eq!(
                p(&format!("/testnet/v1/address/{}?{bad}", address())),
                Parsed::Bad,
                "{bad}"
            );
        }
    }

    #[test]
    fn hostile_targets_are_refused() {
        let long = format!("/testnet/v1/block/{}", "1".repeat(MAX_TARGET));
        for bad in [
            "",
            long.as_str(),
            "/testnet/v1/../v1/summary",
            "/testnet/v1/%2e%2e/summary",
            "/testnet/v1/block/%31",
            "/testnet/v1//summary",
            "//testnet/v1/summary",
            "/testnet/v1/summary\u{0}",
            "/testnet/v1/summary\r",
            "/testnet/v1/sum mary",
            "/testnet/v1/summ\u{e9}ry",
            "/testnet/v1\\summary",
            "/testnet/v1/summary.json",
            "/testnet/v1/summary?x=1",
            "/testnet/v1/pools?limit=5",
            "/testnet/v1/funds?limit=5",
            "/testnet/v1/block/1?limit=5",
            "/testnet/v1/block/12345678901",
            "/testnet/v1/block/-1",
            "/testnet/v1/block/0x10",
            "/testnet/v1/block/",
            "/testnet/v1/block/abc",
            "/testnet/v1/tx/abc",
            "/testnet/v1/tx/12",
            "/testnet/v1/search/abc",
            "/testnet/v1/search/{}",
        ] {
            assert_eq!(p(bad), Parsed::Bad, "{bad:?}");
        }
        for path in ["search", "tx", "block"] {
            let hash63 = format!("/testnet/v1/{path}/{}", "a".repeat(63));
            let hash65 = format!("/testnet/v1/{path}/{}", "a".repeat(65));
            let not_hex = format!("/testnet/v1/{path}/{}g", "a".repeat(63));
            for bad in [hash63, hash65, not_hex] {
                assert_eq!(p(&bad), Parsed::Bad, "{bad}");
            }
        }
    }

    #[test]
    fn addresses_must_be_valid_for_this_network() {
        let good = address();
        // A typo breaks the checksum.
        let mut typo = good.clone();
        let last = typo.pop().unwrap();
        typo.push(if last == 'q' { 'p' } else { 'q' });
        let mainnet = address::encode("kstd", &[7; 32]).unwrap();
        let long = format!("tkstd1{}", "q".repeat(120));
        for bad in [typo, mainnet, long, "tkstd1".to_string()] {
            assert_eq!(
                p(&format!("/testnet/v1/address/{bad}")),
                Parsed::Bad,
                "{bad}"
            );
        }
    }

    #[test]
    fn other_paths_are_not_found() {
        for missing in [
            "/",
            "/testnet",
            "/testnet/v1",
            "/testnet/v1/",
            "/testnet/v2/summary",
            "/mainnet/v1/summary",
            "/testnet/v1/summary/",
            "/testnet/v1/nothing",
            "/testnet/v1/block",
            "/testnet/v1/tx",
            "/testnet/v1/block/1/txs",
            "/testnet/v1/supply/max",
            "/testnet/v1/funds/dev",
            "/testnet/v1summary",
        ] {
            assert_eq!(p(missing), Parsed::NotFound, "{missing}");
        }
    }
}
