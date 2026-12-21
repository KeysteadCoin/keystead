//! Which branch the client follows (header-v4 §4.4, §4.5): branches are
//! checked before they are followed, and a reorganisation that reaches too
//! deep, or a chain accepted after too long away, needs more than proof of
//! work.

use std::net::{IpAddr, SocketAddr};

use keystead_common::Hash256;
use keystead_consensus::{Network, Params};

use crate::headers::HeaderChain;
use crate::LightError;

/// A branch of headers: the followed chain up to where the two part
/// (`fork`), then the branch's own headers up to `tip`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Branch {
    pub tip: Hash256,
    pub height: u64,
    pub fork: u64,
    /// The branch's own headers, heights `fork + 1 ..= height`.
    above: Vec<Hash256>,
}

impl Branch {
    /// The branch ending at `tip`. `None` if a header on it above the
    /// followed chain is marked invalid: it is never followed.
    pub fn ending_at(chain: &HeaderChain, tip: &Hash256) -> Result<Option<Branch>, LightError> {
        let mut above = Vec::new();
        let mut cursor = *tip;
        let mut height = chain
            .height_of(tip)?
            .ok_or_else(|| LightError::Corrupt("a branch tip is not stored".into()))?;
        let tip_height = height;
        while !chain.is_active(&cursor)? {
            if chain.is_invalid(&cursor)? {
                return Ok(None);
            }
            above.push(cursor);
            cursor = chain
                .header(&cursor)?
                .ok_or_else(|| LightError::Corrupt("a header's parent is missing".into()))?
                .prev_hash;
            height -= 1;
        }
        above.reverse();
        Ok(Some(Branch {
            tip: *tip,
            height: tip_height,
            fork: height,
            above,
        }))
    }

    /// The followed chain itself, ending at its tip.
    pub fn followed(chain: &HeaderChain) -> Result<Branch, LightError> {
        let (height, tip) = chain.tip()?;
        Ok(Branch {
            tip,
            height,
            fork: height,
            above: Vec::new(),
        })
    }

    /// The block at `height` on this branch.
    pub fn hash_at(&self, chain: &HeaderChain, height: u64) -> Result<Option<Hash256>, LightError> {
        if height <= self.fork {
            return chain.hash_at(height);
        }
        let index = usize::try_from(height - self.fork - 1)
            .map_err(|_| LightError::Corrupt("height out of range".into()))?;
        Ok(self.above.get(index).copied())
    }
}

/// Why following a checked branch needs the user (header-v4 §4.5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NeedsApproval {
    /// More than `light_max_reorg` blocks below the followed tip.
    TooDeep { depth: u64 },
    /// A reorganisation onto a tip more than `stake_age − voter_period`
    /// blocks past the fork, where the client can't check stakes created on
    /// the branch.
    TooFarPastFork { past: u64 },
}

/// Whether switching from the followed tip at `followed` to a branch that
/// parts from it at `fork` and is checked up to `to` needs the user. An
/// extension (`fork == followed`) never does: a long time away is what the
/// staleness rule covers.
pub fn needs_approval(followed: u64, fork: u64, to: u64, params: &Params) -> Option<NeedsApproval> {
    let depth = followed.saturating_sub(fork);
    if depth == 0 {
        return None;
    }
    if depth > params.light_max_reorg() {
        return Some(NeedsApproval::TooDeep { depth });
    }
    let past = to.saturating_sub(fork);
    if past > params.stake_age.saturating_sub(params.voter_period) {
        return Some(NeedsApproval::TooFarPastFork { past });
    }
    None
}

/// How old (by its timestamp) the followed tip may be before the client is
/// stale (header-v4 §4.5): half of `light_max_reorg` blocks' time, allowing
/// for blocks faster than the target. Regtest has no staleness rule.
pub fn stale_after(params: &Params) -> Option<u64> {
    if params.network == Network::Regtest {
        return None;
    }
    Some(params.light_max_reorg() * params.target_spacing / 2)
}

/// Whether a client whose followed tip is stamped `tip_time` is stale at
/// `now`.
pub fn is_stale(tip_time: u64, now: u64, params: &Params) -> bool {
    stale_after(params).is_some_and(|after| now.saturating_sub(tip_time) > after)
}

/// Peers in distinct network groups that must agree on the tip before a
/// stale client counts its new chain as stake-verified (header-v4 §4.5).
pub const STALE_QUORUM: usize = 4;
/// How far apart agreeing peers' tips may be: one may extend another by
/// at most this many blocks, for propagation.
pub const AGREE_WITHIN: u64 = 6;

/// A node's network group (header-v4 §4.5): its IPv4 /16, or its IPv6
/// /32 (an IPv4-mapped address counts as IPv4). Without an ASN map, this is
/// how Bitcoin Core groups peers too.
pub fn network_group(addr: &SocketAddr) -> Vec<u8> {
    let ip = match addr.ip() {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
        v4 => v4,
    };
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            vec![4, o[0], o[1]]
        }
        IpAddr::V6(v6) => {
            let o = v6.octets();
            vec![6, o[0], o[1], o[2], o[3]]
        }
    }
}

/// Whether `a` and `b` are on one chain, at most [`AGREE_WITHIN`] blocks
/// apart (one extends the other).
pub fn within_reach(chain: &HeaderChain, a: &Hash256, b: &Hash256) -> Result<bool, LightError> {
    let (Some(ha), Some(hb)) = (chain.height_of(a)?, chain.height_of(b)?) else {
        return Ok(false);
    };
    let (mut high, low, mut gap) = if ha >= hb {
        (*a, *b, ha - hb)
    } else {
        (*b, *a, hb - ha)
    };
    if gap > AGREE_WITHIN {
        return Ok(false);
    }
    while gap > 0 {
        let Some(header) = chain.header(&high)? else {
            return Ok(false);
        };
        high = header.prev_hash;
        gap -= 1;
    }
    Ok(high == low)
}

/// How many distinct network groups among `peers` (each with the tip it
/// last showed) agree with `tip`.
pub fn agreeing_groups(
    chain: &HeaderChain,
    peers: &[(SocketAddr, Hash256)],
    tip: &Hash256,
) -> Result<usize, LightError> {
    let mut groups = std::collections::BTreeSet::new();
    for (addr, shown) in peers {
        if within_reach(chain, shown, tip)? {
            groups.insert(network_group(addr));
        }
    }
    Ok(groups.len())
}

/// How old the starting checkpoint may be before the client warns to
/// update the app (header-v4 §4.1): 90 days. None on regtest.
pub fn checkpoint_max_age(params: &Params) -> Option<u64> {
    (params.network != Network::Regtest).then_some(90 * 24 * 60 * 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approval_is_needed_only_for_deep_or_long_reorganisations() {
        let p = Network::Testnet.params();
        let max = p.light_max_reorg();
        let past = p.stake_age - p.voter_period;
        // Extending the followed tip never needs it, however far.
        assert_eq!(needs_approval(100, 100, 100_000, p), None);
        // Within both limits.
        assert_eq!(needs_approval(10_000, 10_000 - max, 10_000 + 5, p), None);
        // Deeper than light_max_reorg.
        assert_eq!(
            needs_approval(10_000, 10_000 - max - 1, 10_001, p),
            Some(NeedsApproval::TooDeep { depth: max + 1 })
        );
        // Shallow, but reaching too far past the fork.
        assert_eq!(
            needs_approval(10_000, 9_990, 9_990 + past + 1, p),
            Some(NeedsApproval::TooFarPastFork { past: past + 1 })
        );
    }

    #[test]
    fn staleness_is_about_ten_hours_and_off_on_regtest() {
        let p = Network::Testnet.params();
        let after = stale_after(p).unwrap();
        assert_eq!(after, 1_151 * 60 / 2);
        assert!(!is_stale(1_000, 1_000 + after, p));
        assert!(is_stale(1_000, 1_000 + after + 1, p));
        assert_eq!(stale_after(Network::Regtest.params()), None);
        assert!(!is_stale(0, u64::MAX, Network::Regtest.params()));
        assert_eq!(checkpoint_max_age(Network::Regtest.params()), None);
        assert_eq!(checkpoint_max_age(p), Some(7_776_000));
    }

    #[test]
    fn network_groups_are_ipv4_slash_16_and_ipv6_slash_32() {
        let g = |s: &str| network_group(&s.parse().unwrap());
        assert_eq!(g("10.1.2.3:1"), g("10.1.200.9:2"));
        assert_ne!(g("10.1.2.3:1"), g("10.2.2.3:1"));
        assert_eq!(g("[2001:db8:1::1]:1"), g("[2001:db8:ffff::2]:1"));
        assert_ne!(g("[2001:db8::1]:1"), g("[2001:db9::1]:1"));
        // An IPv4-mapped IPv6 address is its IPv4 address.
        assert_eq!(g("[::ffff:10.1.2.3]:1"), g("10.1.9.9:1"));
    }

    /// The id of a header with a native proof (ADR 0114).
    fn id(header: &keystead_consensus::BlockHeader) -> Hash256 {
        keystead_consensus::block::block_id(
            header,
            &keystead_consensus::block::PowProof::Native.digest(),
        )
    }

    /// A chain of `count` regtest headers after `from`, each a minute
    /// apart; `seed` makes branches differ.
    fn extend(
        from: &[keystead_consensus::BlockHeader],
        count: usize,
        seed: u8,
    ) -> Vec<keystead_consensus::BlockHeader> {
        use keystead_consensus::pow::{mine, next_bits, HeaderInfo};
        let params = Network::Regtest.params();
        let mut all = from.to_vec();
        let mut out = Vec::new();
        for _ in 0..count {
            let parent = *all.last().unwrap();
            let recent: Vec<HeaderInfo> = all.iter().map(HeaderInfo::from).collect();
            let mut header = parent;
            // Regtest: format 5 above genesis, named by an id covering its
            // (native) proof (ADR 0114).
            header.version = params.header_format_at(1);
            header.prev_hash = id(&parent);
            header.merkle_root = Hash256::sha256(&[seed]);
            header.time = parent.time + 60;
            header.bits = next_bits(&recent, params);
            header.nonce = 0;
            mine(&mut header, params).unwrap();
            all.push(header);
            out.push(header);
        }
        out
    }

    #[test]
    fn peers_agree_within_six_blocks_on_one_chain_and_count_by_group() {
        let params = Network::Regtest.params();
        let mut chain = HeaderChain::in_memory(params).unwrap();
        let genesis = params.genesis_block().header;
        let main = extend(&[genesis], 20, 1);
        chain
            .accept_and_follow(&main, genesis.time + 100_000)
            .unwrap();
        let mut base = vec![genesis];
        base.extend_from_slice(&main[..15]);
        let side = extend(&base, 3, 2);
        chain
            .accept_and_follow(&side, genesis.time + 100_000)
            .unwrap();
        let tip = id(&main[19]);
        // Six back on the same chain agrees; seven back, or another
        // branch, doesn't.
        assert!(within_reach(&chain, &id(&main[13]), &tip).unwrap());
        assert!(within_reach(&chain, &tip, &id(&main[13])).unwrap());
        assert!(!within_reach(&chain, &id(&main[12]), &tip).unwrap());
        assert!(!within_reach(&chain, &id(&side[2]), &tip).unwrap());
        // Four groups agree; a second address in one group counts once,
        // and a peer on the side branch not at all.
        let at = |s: &str| s.parse::<SocketAddr>().unwrap();
        let peers = vec![
            (at("10.1.0.1:1"), tip),
            (at("10.1.9.9:1"), id(&main[18])),
            (at("10.2.0.1:1"), id(&main[17])),
            (at("10.3.0.1:1"), tip),
            (at("[2001:db8::1]:1"), tip),
            (at("10.4.0.1:1"), id(&side[2])),
        ];
        assert_eq!(agreeing_groups(&chain, &peers, &tip).unwrap(), 4);
    }
}
