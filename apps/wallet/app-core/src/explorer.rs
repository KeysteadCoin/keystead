//! The Explorer's read-only queries (`docs/design/WIRING.md`, Explorer;
//! ADR 0097): the latest blocks, one block by height or hash, and the
//! chain-wide figures, from this computer's own node or, in light mode,
//! from the headers the light client checked itself.
//!
//! Read-only by design (engineering-rules.md, Component boundaries):
//! nothing here signs, holds keys or builds transactions, and this module
//! imports nothing from the wallet or key code (a test below reads its own
//! `use` lines). It moves to `crates/explorer` when the public web explorer is built.

use keystead_common::{Amount, Hash256, MAX_SUPPLY};
use keystead_consensus::multi::{KAWPOW, RANDOMX, SCRYPT, SHA256D};
use keystead_consensus::{BlockHeader, Params};
use keystead_light::votes::Outcome;
use keystead_light::LightSource;
use keystead_node::chain::Chain;
use keystead_wire::ChainStats;
use serde::Serialize;

use crate::network::LaneRate;
use crate::Figures;

/// The most blocks one call returns.
pub const MAX_BLOCKS: u32 = 50;
/// The longest search accepted, in characters.
pub const MAX_QUERY: usize = 100;

/// Where the Explorer reads the chain: the built-in node, or the light
/// client's checked headers.
pub enum View<'a> {
    Full(&'a Chain),
    Light(&'a LightSource),
}

/// The staker votes a block's child carried on it (full mode only).
#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Votes {
    pub approve: u32,
    pub of: u32,
}

#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Confirming,
    Final,
    #[serde(rename = "Rejected by vote")]
    Rejected,
}

/// One block's row.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct BlockRow {
    pub height: u64,
    pub hash: String,
    /// "SHA-256", "Scrypt", "RandomX" or "KawPow".
    pub lane: &'static str,
    /// How its work was proven (ADR 0097). `None` in light mode, which
    /// keeps only a hash of each proof.
    pub source: Option<&'static str>,
    /// `None`: no votes carried yet (the tip, or voting not in force), or
    /// light mode, which checks the outcome but doesn't count votes.
    pub votes: Option<Votes>,
    pub status: Status,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct Blocks {
    /// Light mode: the source and vote counts aren't checked here.
    pub light: bool,
    pub blocks: Vec<BlockRow>,
}

/// A search's answer: a block, or a sentence saying why there is none.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct Lookup {
    pub light: bool,
    pub block: Option<BlockRow>,
    pub message: Option<String>,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct LaneShare {
    pub lane: &'static str,
    /// Whole percent of the last 100 blocks (fewer on a young chain).
    pub percent: u32,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct Summary {
    pub light: bool,
    /// Blocks below it are final (`finality.md` §10); 0 before anything is.
    pub final_height: u64,
    /// KSTD issued so far and the cap, exact decimal strings.
    pub issued: Option<String>,
    pub cap: String,
    pub dev_fund: Option<String>,
    /// Where `issued` and `dev_fund` come from: checked here, or reported
    /// by nodes (light mode, when two agree).
    pub figures: Figures,
    pub next_halving_height: u64,
    /// About how long until then, at the target block time.
    pub next_halving_about: String,
    pub lane_share: Vec<LaneShare>,
}

fn lane_name(algo: u8) -> &'static str {
    match algo {
        SHA256D => "SHA-256",
        SCRYPT => "Scrypt",
        RANDOMX => "RandomX",
        KAWPOW => "KawPow",
        _ => "Unknown",
    }
}

/// The overview's lane names (ADR 0096) as the Explorer shows them.
fn lane_display(name: &str) -> &'static str {
    match name {
        "sha256d" => "SHA-256",
        "scrypt" => "Scrypt",
        "randomx" => "RandomX",
        "kawpow" => "KawPow",
        _ => "Unknown",
    }
}

/// How a block's work was proven, from whether it carries a merge-mining
/// proof (ADR 0097): Monero's for RandomX, an AuxPoW parent's for SHA-256
/// and Scrypt.
fn source_label(algo: u8, merged: bool) -> &'static str {
    match (algo, merged) {
        (RANDOMX, true) => "Merged with Monero",
        (RANDOMX, false) => "Native CPU",
        (SHA256D | SCRYPT, true) => "Merged (AuxPoW)",
        _ => "Native",
    }
}

/// "about 3.6 years", "about 12 days", "about 5 hours": display only.
fn about(secs: u64) -> String {
    const HOUR: u64 = 3_600;
    const DAY: u64 = 24 * HOUR;
    const YEAR: u64 = 365 * DAY;
    if secs >= YEAR {
        let tenths = secs / (YEAR / 10);
        format!("about {}.{} years", tenths / 10, tenths % 10)
    } else if secs >= 2 * DAY {
        format!("about {} days", secs / DAY)
    } else {
        match secs.div_ceil(HOUR).max(1) {
            1 => "about 1 hour".to_string(),
            hours => format!("about {hours} hours"),
        }
    }
}

/// The figures every screen agrees on, plus the next halving and the
/// lanes' shares. `stats` and `lanes` are the overview's (ADR 0096).
pub fn summary(
    view: &View<'_>,
    params: &Params,
    stats: Option<&(ChainStats, bool)>,
    lanes: &[LaneRate],
) -> Result<Summary, String> {
    let (tip_height, final_height) = match view {
        View::Full(chain) => (chain.height(), chain.own_final_height().unwrap_or(0)),
        View::Light(light) => (
            light.known_tip().map_err(|e| e.to_string())?.0,
            light.final_height().unwrap_or(0),
        ),
    };
    let interval = params.halving_interval.max(1);
    let next_halving_height = (tip_height / interval + 1).saturating_mul(interval);
    let target = params.algo_spacing / 4;
    let total: u32 = lanes.iter().map(|l| l.blocks_of_last_100).sum();
    Ok(Summary {
        light: matches!(view, View::Light(_)),
        final_height,
        issued: stats
            .and_then(|(s, _)| s.supply)
            .map(|s| Amount::from_units(s.issued_units).to_kstd_string()),
        cap: MAX_SUPPLY.to_kstd_string(),
        dev_fund: stats.map(|(s, _)| Amount::from_units(s.dev_fund_units).to_kstd_string()),
        figures: match stats {
            Some((_, true)) => Figures::Verified,
            Some((_, false)) => Figures::Nodes,
            None => Figures::Unavailable,
        },
        next_halving_height,
        next_halving_about: about(
            next_halving_height
                .saturating_sub(tip_height)
                .saturating_mul(target),
        ),
        lane_share: lanes
            .iter()
            .map(|l| LaneShare {
                lane: lane_display(l.algo),
                percent: (l.blocks_of_last_100 * 100).checked_div(total).unwrap_or(0),
            })
            .collect(),
    })
}

/// The row for the active chain's block at `height`, if there is one.
fn row(view: &View<'_>, height: u64, final_height: u64) -> Result<Option<BlockRow>, String> {
    let status_for = |cancelled: bool| {
        if cancelled {
            Status::Rejected
        } else if height < final_height {
            Status::Final
        } else {
            Status::Confirming
        }
    };
    match view {
        View::Full(chain) => {
            let Some(hash) = chain.hash_at(height) else {
                return Ok(None);
            };
            let Some(entry) = chain.entry(&hash) else {
                return Ok(None);
            };
            let votes = votes_on(chain, height)?;
            let cancelled = chain.body_voided(&hash).map_err(|e| e.to_string())?;
            Ok(Some(BlockRow {
                height,
                hash: hash.to_string(),
                lane: lane_name(entry.header.algo),
                source: Some(source_label(entry.header.algo, entry.merged)),
                votes,
                status: status_for(cancelled),
            }))
        }
        View::Light(light) => {
            let e = |e: keystead_light::LightError| e.to_string();
            let Some(hash) = light.hash_at(height).map_err(e)? else {
                return Ok(None);
            };
            let Some(header) = light.stored_header(&hash).map_err(e)? else {
                return Ok(None);
            };
            // The client's own check of the votes the next block carried.
            let cancelled = match light.hash_at(height + 1).map_err(e)? {
                Some(child) => light.vote_outcome(&child).map_err(e)? == Some(Outcome::Rejected),
                None => false,
            };
            Ok(Some(light_row(
                height,
                &hash,
                &header,
                status_for(cancelled),
            )))
        }
    }
}

/// The staker votes on the active chain's block at `height`: they are
/// carried by the block after it. `None` while there is none yet, or when
/// it carried none (before voting starts, or while voting isn't in force).
pub fn votes_on(chain: &Chain, height: u64) -> Result<Option<Votes>, String> {
    match chain.hash_at(height + 1) {
        Some(child) => votes_in(chain, &child),
        None => Ok(None),
    }
}

/// The votes block `child` carries on its parent, as [`votes_on`].
pub fn votes_in(chain: &Chain, child: &Hash256) -> Result<Option<Votes>, String> {
    Ok(carried_votes(chain, child)?.flatten())
}

/// As [`votes_in`], telling apart a body this node doesn't have (`None`,
/// worth asking again) from one carrying no votes (`Some(None)`). A
/// block's votes never change, so a caller may keep a `Some` by `child`.
pub fn carried_votes(chain: &Chain, child: &Hash256) -> Result<Option<Option<Votes>>, String> {
    Ok(chain.block(child).map_err(|e| e.to_string())?.map(|b| {
        let of = u32::try_from(b.votes.len()).unwrap_or(u32::MAX);
        let approve = b.votes.iter().filter(|v| v.approve).count();
        Some(Votes {
            approve: u32::try_from(approve).unwrap_or(u32::MAX),
            of,
        })
        .filter(|v| v.of > 0)
    }))
}

fn light_row(height: u64, hash: &Hash256, header: &BlockHeader, status: Status) -> BlockRow {
    BlockRow {
        height,
        hash: hash.to_string(),
        lane: lane_name(header.algo),
        source: None,
        votes: None,
        status,
    }
}

fn tip_and_final(view: &View<'_>) -> Result<(u64, u64), String> {
    Ok(match view {
        View::Full(chain) => (chain.height(), chain.own_final_height().unwrap_or(0)),
        View::Light(light) => (
            light.known_tip().map_err(|e| e.to_string())?.0,
            light.final_height().unwrap_or(0),
        ),
    })
}

/// Up to `limit` blocks (at most [`MAX_BLOCKS`]) below `before`, or from
/// the tip, newest first. Genesis is left out: it is no lane's block.
pub fn blocks(view: &View<'_>, before: Option<u64>, limit: u32) -> Result<Blocks, String> {
    let (tip, final_height) = tip_and_final(view)?;
    let start = match before {
        Some(b) => b.saturating_sub(1).min(tip),
        None => tip,
    };
    let mut out = Vec::new();
    let mut height = start;
    while height > 0 && out.len() < limit.min(MAX_BLOCKS) as usize {
        match row(view, height, final_height)? {
            Some(r) => out.push(r),
            // Light mode keeps headers only so far back.
            None => break,
        }
        height -= 1;
    }
    Ok(Blocks {
        light: matches!(view, View::Light(_)),
        blocks: out,
    })
}

/// What a search is, read here so nothing the page sends is trusted.
#[derive(Debug, PartialEq, Eq)]
enum Query {
    Height(u64),
    Hash(Hash256),
    /// A transaction id or an address: needs an index this wallet doesn't
    /// have.
    NeedsIndex,
    Unknown,
}

fn parse(query: &str) -> Query {
    let q = query.trim();
    let digits: String = q
        .trim_start_matches('#')
        .chars()
        .filter(|c| *c != ',')
        .collect();
    if !digits.is_empty() && digits.len() <= 20 && digits.bytes().all(|b| b.is_ascii_digit()) {
        return digits.parse().map_or(Query::Unknown, Query::Height);
    }
    if q.len() == 64 && q.bytes().all(|b| b.is_ascii_hexdigit()) {
        return q.parse().map_or(Query::Unknown, Query::Hash);
    }
    let lower = q.to_ascii_lowercase();
    if ["kstd1", "tkstd1", "rkstd1"]
        .iter()
        .any(|p| lower.starts_with(p))
    {
        return Query::NeedsIndex;
    }
    Query::Unknown
}

const NEEDS_INDEX: &str =
    "Transaction and address search come with the address index. Search by block height or block hash for now.";

/// One block by height or hash. A 64-character id that is no block may be
/// a transaction, which needs the index.
pub fn lookup(view: &View<'_>, query: &str) -> Result<Lookup, String> {
    let light = matches!(view, View::Light(_));
    let answer = |block: Option<BlockRow>, message: Option<&str>| Lookup {
        light,
        block,
        message: message.map(str::to_string),
    };
    if query.chars().count() > MAX_QUERY {
        return Ok(answer(None, Some("That search is too long.")));
    }
    let (_, final_height) = tip_and_final(view)?;
    let height = match parse(query) {
        Query::Height(h) => Some(h),
        Query::Hash(hash) => match view {
            View::Full(chain) => chain
                .entry(&hash)
                .map(|e| e.height)
                .filter(|h| chain.hash_at(*h) == Some(hash)),
            View::Light(l) => l
                .height_of(&hash)
                .map_err(|e| e.to_string())?
                .filter(|h| l.hash_at(*h).ok().flatten() == Some(hash)),
        },
        Query::NeedsIndex => return Ok(answer(None, Some(NEEDS_INDEX))),
        Query::Unknown => {
            return Ok(answer(None, Some("Search by block height or block hash.")));
        }
    };
    let found = match height {
        Some(h) if h > 0 => row(view, h, final_height)?,
        _ => None,
    };
    Ok(match found {
        Some(block) => answer(Some(block), None),
        None if matches!(parse(query), Query::Hash(_)) => answer(None, Some(NEEDS_INDEX)),
        None => answer(None, Some("No block at that height on this chain.")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imports_nothing_from_wallet_or_key_code() {
        let source = include_str!("explorer.rs");
        let uses: Vec<&str> = source
            .lines()
            .filter(|l| l.starts_with("use ") || l.starts_with("pub use "))
            .collect();
        assert!(!uses.is_empty());
        for line in uses {
            for banned in [
                "wallet", "secret", "keystore", "::keys", "approval", "signing", "Active",
                "session",
            ] {
                assert!(!line.contains(banned), "explorer.rs imports `{line}`");
            }
        }
    }

    #[test]
    fn searches_are_read_here() {
        assert_eq!(parse("184341"), Query::Height(184_341));
        assert_eq!(parse(" #184,341 "), Query::Height(184_341));
        assert_eq!(
            parse(&"ab".repeat(32)),
            Query::Hash("ab".repeat(32).parse().unwrap())
        );
        assert_eq!(parse("tkstd1qsomething"), Query::NeedsIndex);
        assert_eq!(parse("<script>"), Query::Unknown);
        assert_eq!(parse(&"9".repeat(21)), Query::Unknown);
        assert_eq!(parse(""), Query::Unknown);
    }

    #[test]
    fn each_block_says_how_its_work_was_proven() {
        assert_eq!(source_label(RANDOMX, false), "Native CPU");
        assert_eq!(source_label(RANDOMX, true), "Merged with Monero");
        assert_eq!(source_label(SHA256D, true), "Merged (AuxPoW)");
        assert_eq!(source_label(SCRYPT, false), "Native");
        assert_eq!(source_label(KAWPOW, false), "Native");
    }

    #[test]
    fn the_halving_is_put_in_plain_time() {
        assert_eq!(about(0), "about 1 hour");
        assert_eq!(about(5 * 3_600), "about 5 hours");
        assert_eq!(about(3 * 86_400), "about 3 days");
        assert_eq!(about(365 * 86_400 * 36 / 10), "about 3.6 years");
    }
}
