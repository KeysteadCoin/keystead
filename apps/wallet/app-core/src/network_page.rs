//! The Explorer tab's Network panel (Advanced mode; docs/design/network-stats.md):
//! the public API's `/v1/network`, read here and checked, never by the page.
//! Node counts come from the seed servers and can't be checked against the
//! chain: the panel says "Shown by server, not verified". Asked only while
//! the panel is open; the request shows the project's API this computer's
//! address, as the update check does.

use std::io::Read;
use std::time::Duration;

use keystead_consensus::Network;
use serde::Serialize;
use serde_json::Value;

const TIMEOUT: Duration = Duration::from_secs(10);
const MAX_BYTES: u64 = 64 * 1024;
const MAX_COUNTRIES: usize = 300;
const MAX_VERSIONS: usize = 64;

/// Where `network`'s public API is; `None` where there is none yet.
pub fn api_base(network: Network) -> Option<&'static str> {
    match network {
        Network::Testnet => Some("https://api.keysteadcoin.com/testnet/v1"),
        // Mainnet's API comes with mainnet; regtest has none.
        Network::Mainnet | Network::Regtest => None,
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CountryCount {
    /// ISO 3166-1 alpha-2, or "other".
    pub code: String,
    pub count: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct VersionShare {
    /// "0.2.4", or "other".
    pub version: String,
    pub share_bp: u32,
}

/// What the panel shows: the server's word, checked for shape only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct NetworkStats {
    /// The UTC day the node counts cover ("2026-12-09").
    pub day: String,
    /// The community's nodes (everyone but the project).
    pub nodes: u64,
    /// The project's own nodes, apart.
    pub founder: u64,
    pub seeds: u64,
    pub countries: Vec<CountryCount>,
    pub versions: Vec<VersionShare>,
    pub active_addresses: Option<u64>,
    pub unspent_stakes: Option<u64>,
}

fn plain_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
}

fn country_code(s: &str) -> bool {
    s == "other" || (s.len() == 2 && s.bytes().all(|b| b.is_ascii_uppercase()))
}

fn release(s: &str) -> bool {
    if s == "other" {
        return true;
    }
    let parts: Vec<&str> = s.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.len() <= 3 && p.bytes().all(|b| b.is_ascii_digit()))
}

/// The panel's figures from `/v1/network`'s body; `None` if anything in it
/// is out of shape (nothing is shown rather than something wrong).
pub fn parse(body: &[u8]) -> Option<NetworkStats> {
    let v: Value = serde_json::from_slice(body).ok()?;
    let day = v.get("day")?.as_str()?;
    if !plain_date(day) {
        return None;
    }
    let nodes = v.get("nodes")?;
    let countries = v.get("countries")?.as_array()?;
    let versions = v.get("versions")?.as_array()?;
    if countries.len() > MAX_COUNTRIES || versions.len() > MAX_VERSIONS {
        return None;
    }
    let countries = countries
        .iter()
        .map(|c| {
            let code = c.get("code")?.as_str()?;
            let count = c.get("count")?.as_u64()?;
            country_code(code).then(|| CountryCount {
                code: code.to_string(),
                count,
            })
        })
        .collect::<Option<Vec<CountryCount>>>()?;
    let versions = versions
        .iter()
        .map(|r| {
            let version = r.get("version")?.as_str()?;
            let share_bp = u32::try_from(r.get("share_bp")?.as_u64()?).ok()?;
            (release(version) && share_bp <= 10_000).then(|| VersionShare {
                version: version.to_string(),
                share_bp,
            })
        })
        .collect::<Option<Vec<VersionShare>>>()?;
    let active = v.get("active_wallets");
    Some(NetworkStats {
        day: day.to_string(),
        nodes: nodes.get("community")?.as_u64()?,
        founder: nodes.get("founder")?.as_u64()?,
        seeds: nodes.get("seeds")?.as_u64()?,
        countries,
        versions,
        active_addresses: active.and_then(|a| a.get("addresses_30d")?.as_u64()),
        unspent_stakes: active.and_then(|a| a.get("unspent_stakes")?.as_u64()),
    })
}

/// Asks `network`'s public API. `None`: no API for this network, nothing
/// published yet, unreachable, or an answer out of shape.
pub fn fetch(network: Network) -> Option<NetworkStats> {
    let base = api_base(network)?;
    let agent = ureq::AgentBuilder::new()
        .timeout(TIMEOUT)
        .redirects(0)
        .build();
    let response = agent.get(&format!("{base}/network")).call().ok()?;
    let mut body = Vec::new();
    response
        .into_reader()
        .take(MAX_BYTES)
        .read_to_end(&mut body)
        .ok()?;
    parse(&body)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Value {
        serde_json::json!({
            "window_secs": 86400, "day": "2026-12-08",
            "nodes": {"total": 60, "community": 57, "founder": 3, "seeds": 2},
            "countries": [{"code": "US", "count": 21}, {"code": "other", "count": 4}],
            "versions": [{"version": "0.2.4", "share_bp": 6100}, {"version": "other", "share_bp": 3900}],
            "active_wallets": {"addresses_30d": 412, "unspent_stakes": 34}
        })
    }

    #[test]
    fn a_good_answer_reads() {
        let s = parse(sample().to_string().as_bytes()).unwrap();
        assert_eq!((s.nodes, s.founder, s.seeds), (57, 3, 2));
        assert_eq!(
            s.countries[0],
            CountryCount {
                code: "US".into(),
                count: 21
            }
        );
        assert_eq!(s.versions[1].version, "other");
        assert_eq!(
            (s.active_addresses, s.unspent_stakes),
            (Some(412), Some(34))
        );
        let mut without = sample();
        without.as_object_mut().unwrap().remove("active_wallets");
        assert_eq!(
            parse(without.to_string().as_bytes())
                .unwrap()
                .active_addresses,
            None
        );
    }

    #[test]
    fn anything_out_of_shape_shows_nothing() {
        for (path, bad) in [
            ("/day", serde_json::json!("9 Dec")),
            ("/countries/0/code", serde_json::json!("<b>")),
            ("/countries/0/code", serde_json::json!("us")),
            ("/countries/0/count", serde_json::json!(-1)),
            ("/versions/0/version", serde_json::json!("0.2")),
            ("/versions/0/share_bp", serde_json::json!(10_001)),
            ("/nodes/community", serde_json::json!("57")),
            ("/nodes/founder", serde_json::json!(-3)),
        ] {
            let mut v = sample();
            *v.pointer_mut(path).unwrap() = bad.clone();
            assert_eq!(parse(v.to_string().as_bytes()), None, "{path} = {bad}");
        }
        assert_eq!(parse(b"not json"), None);
        let mut many = sample();
        many["countries"] =
            serde_json::json!(vec![serde_json::json!({"code": "US", "count": 1}); 301]);
        assert_eq!(parse(many.to_string().as_bytes()), None);
    }

    #[test]
    fn only_networks_with_an_api_ask() {
        assert!(api_base(Network::Testnet).unwrap().starts_with("https://"));
        assert_eq!(api_base(Network::Regtest), None);
        assert_eq!(api_base(Network::Mainnet), None);
    }
}
