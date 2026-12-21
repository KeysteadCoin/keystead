//! The pools `/pools` lists: only those in the reviewed config file
//! (`--pools`), never self-registered. Each pool's figures come from its
//! `kstd-pool serve` stats listener on this server; a pool whose stats
//! can't be read is still listed, with nulls for its figures.

use std::collections::BTreeMap;

use keystead_common::Amount;
use keystead_consensus::multi::algo_by_name;
use serde::Deserialize;
use serde_json::{json, Map, Value};

/// Most pools a config may list.
pub const MAX_POOLS: usize = 32;
const MAX_NAME: usize = 64;
const MAX_URL: usize = 200;

/// The config file: `{ "pools": [ ... ] }`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    pools: Vec<Pool>,
}

/// One checked pool, as configured.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Pool {
    pub name: String,
    pub official: bool,
    /// Lane name (`sha256d`, `scrypt`, `randomx`, `kawpow`) to the URL
    /// miners connect to, `stratum+tcp://host:port`.
    pub stratum: BTreeMap<String, String>,
    /// The pool's local stats listener (`kstd-pool serve --stats`), on
    /// this server: `http://127.0.0.1:<port>/<path>`. Optional.
    #[serde(default)]
    pub stats_url: Option<String>,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PoolsError {
    #[error("the pools file is not valid: {0}")]
    Format(String),
    #[error("pool {0}: {1}")]
    Pool(usize, &'static str),
}

fn host_port(rest: &str) -> bool {
    let Some((host, port)) = rest.rsplit_once(':') else {
        return false;
    };
    !host.is_empty()
        && host.len() <= 253
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        && port.parse::<u16>().is_ok_and(|p| p > 0)
}

fn stratum_ok(url: &str) -> bool {
    url.len() <= MAX_URL && url.strip_prefix("stratum+tcp://").is_some_and(host_port)
}

/// Only this server's loopback, so the config can't make the API fetch
/// from elsewhere.
fn stats_ok(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://127.0.0.1:") else {
        return false;
    };
    let (port, path) = rest.split_once('/').unwrap_or((rest, ""));
    url.len() <= MAX_URL
        && port.parse::<u16>().is_ok_and(|p| p > 0)
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_'))
}

/// Reads and checks a pools file.
pub fn parse(text: &str) -> Result<Vec<Pool>, PoolsError> {
    let file: File = serde_json::from_str(text).map_err(|e| PoolsError::Format(e.to_string()))?;
    if file.pools.len() > MAX_POOLS {
        return Err(PoolsError::Format(format!("more than {MAX_POOLS} pools")));
    }
    for (i, pool) in file.pools.iter().enumerate() {
        if pool.name.is_empty()
            || pool.name.chars().count() > MAX_NAME
            || pool.name.chars().any(char::is_control)
        {
            return Err(PoolsError::Pool(
                i,
                "a name of 1 to 64 printable characters",
            ));
        }
        if pool.stratum.is_empty() {
            return Err(PoolsError::Pool(i, "no stratum URL"));
        }
        for (lane, url) in &pool.stratum {
            if algo_by_name(lane).is_none() {
                return Err(PoolsError::Pool(
                    i,
                    "stratum lanes are sha256d, scrypt, randomx or kawpow",
                ));
            }
            if !stratum_ok(url) {
                return Err(PoolsError::Pool(
                    i,
                    "stratum URLs are stratum+tcp://host:port",
                ));
            }
        }
        if pool.stats_url.as_deref().is_some_and(|u| !stats_ok(u)) {
            return Err(PoolsError::Pool(
                i,
                "stats_url must be http://127.0.0.1:<port>/<path> on this server",
            ));
        }
    }
    Ok(file.pools)
}

/// One pool for `/pools`: its config, and the figures from `stats` (its
/// stats listener's answer) when they are for `network`; nulls otherwise.
pub fn pool_json(pool: &Pool, stats: Option<&Value>, network: &str) -> Value {
    let stats = stats.filter(|s| s["network"] == network);
    let figure = |key: &str| {
        stats
            .and_then(|s| s[key].as_u64())
            .map_or(Value::Null, Value::from)
    };
    let min_payout = stats
        .and_then(|s| s["min_payout"].as_u64())
        .map_or(Value::Null, |units| {
            Value::String(Amount::from_units(units).to_kstd_string())
        });
    let blocks_24h = stats
        .and_then(|s| s["blocks_last_day"]["found"].as_u64())
        .map_or(Value::Null, Value::from);
    let hashrate = stats.and_then(|s| s["lanes"].as_array()).map(|lanes| {
        let mut out = Map::new();
        for lane in lanes {
            if let (Some(algo), Some(rate)) = (
                lane["algo"].as_str().filter(|a| algo_by_name(a).is_some()),
                lane["hashes_per_second"].as_u64(),
            ) {
                out.insert(algo.to_string(), Value::String(rate.to_string()));
            }
        }
        Value::Object(out)
    });
    // Distinct `address.worker` logins per lane, from the same recent
    // shares; a lane whose pool doesn't say (an older kstd-pool) is left out.
    let workers = stats.and_then(|s| s["lanes"].as_array()).map(|lanes| {
        let mut out = Map::new();
        for lane in lanes {
            if let (Some(algo), Some(count)) = (
                lane["algo"].as_str().filter(|a| algo_by_name(a).is_some()),
                lane["workers"].as_u64(),
            ) {
                out.insert(algo.to_string(), Value::from(count));
            }
        }
        Value::Object(out)
    });
    json!({
        "name": pool.name,
        "official": pool.official,
        "fee_bp": figure("fee_bp"),
        "min_payout": min_payout,
        "miners": figure("miners"),
        "blocks_24h": blocks_24h,
        // When the pool last found a block, Unix seconds; null before its
        // first (or from a pool that doesn't say).
        "last_block_secs": figure("last_block_secs"),
        "hashrate": hashrate,
        "workers": workers,
        "stratum": pool.stratum,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = include_str!("../pools.example.json");

    #[test]
    fn the_example_lists_the_official_pool_alone() {
        let pools = parse(EXAMPLE).unwrap();
        assert_eq!(pools.len(), 1);
        assert!(pools[0].official);
        assert!(pools[0].stats_url.is_some());
    }

    #[test]
    fn bad_configs_are_refused() {
        let one = |pool: &str| parse(&format!("{{\"pools\": [{pool}]}}"));
        let ok = r#"{"name": "P", "official": false, "stratum": {"randomx": "stratum+tcp://pool.example.org:3333"}}"#;
        assert!(one(ok).is_ok());
        for bad in [
            // Unknown lane, unknown field, a URL that isn't stratum.
            r#"{"name": "P", "official": false, "stratum": {"sha256": "stratum+tcp://a.b:1"}}"#,
            r#"{"name": "P", "official": false, "stratum": {"randomx": "stratum+tcp://a.b:1"}, "fee": 1}"#,
            r#"{"name": "P", "official": false, "stratum": {"randomx": "http://a.b:1"}}"#,
            r#"{"name": "P", "official": false, "stratum": {"randomx": "stratum+tcp://a b:1"}}"#,
            r#"{"name": "P", "official": false, "stratum": {"randomx": "stratum+tcp://a.b:0"}}"#,
            r#"{"name": "P", "official": false, "stratum": {}}"#,
            r#"{"name": "", "official": false, "stratum": {"randomx": "stratum+tcp://a.b:1"}}"#,
            // Stats from anywhere but this server's loopback.
            r#"{"name": "P", "official": false, "stratum": {"randomx": "stratum+tcp://a.b:1"}, "stats_url": "http://example.org:3380/stats"}"#,
            r#"{"name": "P", "official": false, "stratum": {"randomx": "stratum+tcp://a.b:1"}, "stats_url": "http://127.0.0.1@evil:3380/stats"}"#,
            r#"{"name": "P", "official": false, "stratum": {"randomx": "stratum+tcp://a.b:1"}, "stats_url": "http://127.0.0.1:3380/../x"}"#,
        ] {
            assert!(one(bad).is_err(), "{bad}");
        }
        assert!(parse("[]").is_err());
        assert!(parse("{\"pools\": []}").unwrap().is_empty());
    }

    fn pool() -> Pool {
        parse(EXAMPLE).unwrap().remove(0)
    }

    #[test]
    fn stats_map_to_the_contract() {
        let stats = json!({
            "network": "testnet",
            "fee_bp": 100,
            "min_payout": 1_000_000_000u64,
            "payout_every_secs": 21_600,
            "stratum_port": 3333,
            "miners": 7,
            "recent_blocks": {"found": 3, "of": 100},
            "blocks_last_day": {"found": 41, "of": 1440},
            "last_block_secs": 1_795_061_000u64,
            "lanes": [
                {"algo": "randomx", "hashes_per_second": 1_210_000u64, "workers": 3},
                {"algo": "kawpow", "hashes_per_second": u64::MAX, "workers": 0},
                {"algo": "scrypt", "hashes_per_second": 0, "asic": true},
                {"algo": "nonsense", "hashes_per_second": 5, "workers": 9},
            ],
        });
        let shown = pool_json(&pool(), Some(&stats), "testnet");
        assert_eq!(shown["name"], pool().name);
        assert_eq!(shown["official"], true);
        assert_eq!(shown["fee_bp"], 100);
        assert_eq!(shown["min_payout"], "10");
        assert_eq!(shown["miners"], 7);
        assert_eq!(shown["blocks_24h"], 41);
        assert_eq!(
            shown["hashrate"],
            json!({"randomx": "1210000", "kawpow": u64::MAX.to_string(), "scrypt": "0"})
        );
        assert_eq!(shown["last_block_secs"], 1_795_061_000u64);
        // A lane that doesn't give its workers (an older pool) is left out.
        assert_eq!(shown["workers"], json!({"randomx": 3, "kawpow": 0}));
        assert_eq!(shown["stratum"], json!(pool().stratum));
    }

    #[test]
    fn a_pool_without_readable_stats_is_listed_with_nulls() {
        // Before its first block, a pool's last block is null too.
        let fresh = json!({"network": "testnet", "last_block_secs": null, "lanes": []});
        assert_eq!(
            pool_json(&pool(), Some(&fresh), "testnet")["last_block_secs"],
            Value::Null
        );
        for stats in [
            None,
            // Another network's pool answered on that port.
            Some(json!({"network": "regtest", "fee_bp": 100, "miners": 1})),
        ] {
            let shown = pool_json(&pool(), stats.as_ref(), "testnet");
            assert_eq!(shown["name"], pool().name);
            assert_eq!(shown["stratum"], json!(pool().stratum));
            for key in [
                "fee_bp",
                "min_payout",
                "miners",
                "blocks_24h",
                "last_block_secs",
                "hashrate",
                "workers",
            ] {
                assert_eq!(shown[key], Value::Null, "{key}");
            }
        }
    }
}
