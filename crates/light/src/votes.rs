//! Checking the votes each block carries, as a full node does (header-v4
//! §4.2, §4.3): from the client's own period states, never a node's word.

use std::collections::BTreeSet;

use keystead_common::Hash256;
use keystead_consensus::block::{BlockHeader, StakeChanges};
use keystead_consensus::bls::FfgKey;
use keystead_consensus::stake::snapshot_fixed_at;
use keystead_consensus::vote::{check_votes, DrawSeed, Snapshot, Verdict, Vote};
use keystead_consensus::Params;

use crate::derive::snapshot_of;
use crate::headers::HeaderChain;
use crate::LightError;

/// What the votes a block carries say about its parent, as checked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// None carried: voting not in force, or the child waited out the
    /// timeout.
    NotVoted,
    Approved,
    /// At least 3 committee rejects: the parent's transactions are
    /// cancelled.
    Rejected,
    /// The child breaks a vote rule (a vote that doesn't verify, too few
    /// on time, votes where none are allowed): it, and its branch, are
    /// invalid.
    Invalid,
}

impl Outcome {
    /// The stored code. Rejected's (2) is also named in the store's
    /// confirmed-transaction query (headers.rs).
    pub fn code(self) -> u8 {
        match self {
            Outcome::NotVoted => 0,
            Outcome::Approved => 1,
            Outcome::Rejected => 2,
            Outcome::Invalid => 3,
        }
    }

    pub fn from_code(code: u8) -> Option<Outcome> {
        Some(match code {
            0 => Outcome::NotVoted,
            1 => Outcome::Approved,
            2 => Outcome::Rejected,
            3 => Outcome::Invalid,
            _ => return None,
        })
    }
}

/// The snapshot governing votes on the block `voted` at `height`: the one
/// fixed a period early (spec §4.6), from the client's own state for that
/// period's first block: its drawn set and `active`, what the stake root
/// commits to and a full node's snapshot holds. `None` while that state
/// isn't derived yet: the block's votes are then pending, not judged.
/// Periods that can't have voters have the empty snapshot.
pub fn governing_snapshot(
    chain: &HeaderChain,
    voted: &Hash256,
    height: u64,
) -> Result<Option<Snapshot>, LightError> {
    match governing_period(chain, voted, height)? {
        Governing::Empty => Ok(Some(Snapshot::default())),
        Governing::At(first) => Ok(chain.period(&first)?.as_ref().map(snapshot_of)),
    }
}

/// Where the snapshot governing votes on `voted` (at `height`) is fixed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Governing {
    /// A period that can't have voters: the empty snapshot.
    Empty,
    /// The first block of the period before, on `voted`'s branch.
    At(Hash256),
}

pub fn governing_period(
    chain: &HeaderChain,
    voted: &Hash256,
    height: u64,
) -> Result<Governing, LightError> {
    let Some(first) = snapshot_fixed_at(height, chain.params()) else {
        return Ok(Governing::Empty);
    };
    // Back to that period's first block on this branch: less than two
    // periods.
    let mut cursor = *voted;
    for _ in first..height {
        cursor = chain
            .header(&cursor)?
            .ok_or_else(|| LightError::Corrupt("a header's parent is missing".into()))?
            .prev_hash;
    }
    Ok(Governing::At(cursor))
}

/// The block a child's votes are about (ADR 0114): its id, which the votes
/// sign, its time, and the draw seed its committee is drawn with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VotedBlock {
    pub id: Hash256,
    pub time: u64,
    pub seed: DrawSeed,
}

impl VotedBlock {
    /// The stored block `id`, if the client holds its header.
    pub fn stored(chain: &HeaderChain, id: &Hash256) -> Result<Option<Self>, LightError> {
        let (Some(header), Some(seed)) = (chain.header(id)?, chain.seed(id)?) else {
            return Ok(None);
        };
        Ok(Some(VotedBlock {
            id: *id,
            time: header.time,
            seed,
        }))
    }
}

/// Checks the votes `child` carries about its parent `voted`, under
/// `snapshot` (from [`governing_snapshot`]), with the consensus crate's
/// own rule: every vote drawn and admissible at its rank, in rank order,
/// its signature valid (low S), at least 3 unless the child waited out the
/// timeout, and none where voting isn't in force.
pub fn check_child(
    voted: &VotedBlock,
    child: &BlockHeader,
    votes: &[Vote],
    snapshot: &Snapshot,
    params: &Params,
) -> Outcome {
    match check_votes(
        votes,
        &voted.id,
        &voted.seed,
        voted.time,
        child.time,
        snapshot,
        snapshot.voting_active(),
        params,
    ) {
        Ok(Verdict::NotVoted) => Outcome::NotVoted,
        Ok(Verdict::Approved) => Outcome::Approved,
        Ok(Verdict::Rejected) => Outcome::Rejected,
        Err(_) => Outcome::Invalid,
    }
}

/// [`check_child`], plus two rules a full node applies that the votes alone
/// don't show:
/// - a vote by a burned stake is invalid (`finality.md` §8, pentest F-29):
///   `banned` is the finality state's banned keys as far as this client has
///   derived them on the branch (the governing period's state). Keys are
///   only ever added along a branch, so these are all banned at the parent
///   too and no honest block is refused; a burn since then is caught when
///   the period is derived ([`crate::derive`]);
/// - a cancelling block carries only its coinbase (`consensus.md` §4.6,
///   pentest F-30). The transaction count can't be read from a tail proof,
///   but what the rest would change can: a cancelling child whose proven
///   stake changes aren't empty is invalid. One carrying only payments
///   isn't caught (an accepted light-client limit, ADR 0087); its branch
///   dies on full nodes and nothing in it is ever shown as final.
pub fn judge_child(
    voted: &VotedBlock,
    child: &BlockHeader,
    votes: &[Vote],
    child_changes: &StakeChanges,
    banned: &BTreeSet<FfgKey>,
    snapshot: &Snapshot,
    params: &Params,
) -> Outcome {
    let by_burned = !banned.is_empty()
        && votes.iter().any(|v| {
            snapshot
                .stake(&v.stake)
                .is_some_and(|s| banned.contains(&s.ffg_key))
        });
    if by_burned {
        return Outcome::Invalid;
    }
    let outcome = check_child(voted, child, votes, snapshot, params);
    let changes_nothing = child_changes.spent.is_empty()
        && child_changes.created.is_empty()
        && child_changes.records.is_empty();
    if outcome == Outcome::Rejected && !changes_nothing {
        Outcome::Invalid
    } else {
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keystead_consensus::Network;

    use keystead_common::Amount;
    use keystead_consensus::stake::Stake;
    use keystead_consensus::tx::OutPoint;
    use keystead_consensus::LockHash;
    use secp256k1::{Message, PublicKey, SecretKey, SECP256K1};

    fn key(n: u8) -> SecretKey {
        SecretKey::from_slice(&[n; 32]).unwrap()
    }

    fn public(n: u8) -> [u8; 33] {
        PublicKey::from_secret_key(SECP256K1, &key(n)).serialize()
    }

    /// Five stakes, keys 1 to 5, eligible and voting at height 200.
    fn voters() -> Snapshot {
        let params = Network::Regtest.params();
        let stakes = (1..=5u8).map(|n| Stake {
            outpoint: OutPoint {
                txid: Hash256::sha256(&[n]),
                vout: 0,
            },
            amount: Amount::from_units(u64::from(n) * 1_000_000_000),
            lock: LockHash([n; 32]),
            vote_key: public(n),
            reward_lock: LockHash([n; 32]),
            height: 1,
            voter_key: public(n),
            commission: 0,
            node_reward_lock: keystead_consensus::tx::LockHash([0; 32]),
            ffg_key: [1; 48],
            deposit_sig: [2; 96],
        });
        let snapshot = Snapshot::at_period_start(stakes, 200, params);
        assert!(snapshot.voting_active());
        snapshot
    }

    /// A format-5 voted block (ADR 0114), whose seed (from a stand-in work
    /// output) is not its id, and its child.
    fn headers() -> (VotedBlock, BlockHeader) {
        let params = Network::Regtest.params();
        let mut header = params.genesis_block().header;
        header.version = params.header_format_at(1);
        header.time = 1_000;
        header.nonce = 7;
        let id = keystead_consensus::block::block_id(
            &header,
            &keystead_consensus::block::PowProof::Native.digest(),
        );
        let seed = keystead_consensus::vote::draw_seed(&header, &Hash256::sha256(b"work"));
        assert_ne!(seed.as_hash(), &id);
        let voted = VotedBlock {
            id,
            time: header.time,
            seed,
        };
        let mut child = header;
        child.prev_hash = id;
        child.time = header.time + 10;
        (voted, child)
    }

    /// The vote of the stake at `rank` in `voted`'s draw (by its seed),
    /// signing its id.
    fn vote(snapshot: &Snapshot, voted: &VotedBlock, rank: usize, approve: bool) -> Vote {
        let params = Network::Regtest.params();
        let stake = snapshot.ranking(voted.seed.as_hash(), rank + 1)[rank];
        let n = (1..=5u8).find(|n| public(*n) == stake.vote_key).unwrap();
        let digest = Vote::digest(params.magic, &stake.outpoint, &voted.id, approve, 0);
        Vote {
            stake: stake.outpoint,
            block: voted.id,
            approve,
            signals: 0,
            sig: SECP256K1
                .sign_ecdsa(&Message::from_digest(digest.0), &key(n))
                .serialize_compact(),
        }
    }

    /// The same signature with `s` replaced by `n − s`: valid in the high-S
    /// form, which libsecp256k1 (and so every node) refuses.
    fn high_s(mut sig: [u8; 64]) -> [u8; 64] {
        const ORDER: [u8; 32] = [
            0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
            0xff, 0xfe, 0xba, 0xae, 0xdc, 0xe6, 0xaf, 0x48, 0xa0, 0x3b, 0xbf, 0xd2, 0x5e, 0x8c,
            0xd0, 0x36, 0x41, 0x41,
        ];
        let mut borrow = 0i16;
        for i in (0..32).rev() {
            let d = i16::from(ORDER[i]) - i16::from(sig[32 + i]) - borrow;
            borrow = i16::from(d < 0);
            sig[32 + i] = d.rem_euclid(256) as u8;
        }
        sig
    }

    #[test]
    fn carried_votes_are_checked_like_a_full_node_checks_them() {
        let params = Network::Regtest.params();
        let snapshot = voters();
        let (voted, child) = headers();
        let check = |votes: &[Vote]| check_child(&voted, &child, votes, &snapshot, params);
        let good: Vec<Vote> = (0..3).map(|r| vote(&snapshot, &voted, r, true)).collect();
        assert_eq!(check(&good), Outcome::Approved);
        let rejects: Vec<Vote> = (0..3).map(|r| vote(&snapshot, &voted, r, false)).collect();
        assert_eq!(check(&rejects), Outcome::Rejected);
        // One bad vote among three good ones makes the block invalid.
        let mut four = good.clone();
        let mut forged = vote(&snapshot, &voted, 3, true);
        forged.sig[5] ^= 1;
        four.push(forged);
        assert_eq!(check(&four), Outcome::Invalid);
        // A high-S signature, otherwise valid.
        let mut high = good.clone();
        high[1].sig = high_s(high[1].sig);
        assert_eq!(check(&high), Outcome::Invalid);
        // Drawn by the id instead of the seed (ADR 0114): signed right, but
        // not this block's committee in rank order.
        let by_id = VotedBlock {
            seed: DrawSeed::from_stored(voted.id),
            ..voted
        };
        let wrong: Vec<Vote> = (0..3).map(|r| vote(&snapshot, &by_id, r, true)).collect();
        assert_ne!(wrong, good);
        assert_eq!(check(&wrong), Outcome::Invalid);
        // Out of rank order.
        let swapped = vec![good[1], good[0], good[2]];
        assert_eq!(check(&swapped), Outcome::Invalid);
        // Too few on time.
        assert_eq!(check(&good[..2]), Outcome::Invalid);
        // A vote by a stake that isn't in the snapshot at all.
        let mut outsider = good.clone();
        outsider[2].stake.txid = Hash256::sha256(b"not a stake");
        assert_eq!(check(&outsider), Outcome::Invalid);
        // Votes where voting isn't in force.
        let none = Snapshot::default();
        assert_eq!(
            check_child(&voted, &child, &good, &none, params),
            Outcome::Invalid
        );
        assert_eq!(
            check_child(&voted, &child, &[], &none, params),
            Outcome::NotVoted
        );
    }

    /// Pentest F-30: a full node refuses a block whose votes cancel its
    /// parent when it carries more than its coinbase; the light client
    /// refuses one whose proven stake changes show it does.
    #[test]
    fn a_cancelling_block_with_stake_changes_is_invalid() {
        let params = Network::Regtest.params();
        let snapshot = voters();
        let (voted, child) = headers();
        let rejects: Vec<Vote> = (0..3).map(|r| vote(&snapshot, &voted, r, false)).collect();
        let approves: Vec<Vote> = (0..3).map(|r| vote(&snapshot, &voted, r, true)).collect();
        let judge = |votes: &[Vote], changes: &StakeChanges| {
            judge_child(
                &voted,
                &child,
                votes,
                changes,
                &BTreeSet::new(),
                &snapshot,
                params,
            )
        };
        let none = StakeChanges::default();
        assert_eq!(judge(&rejects, &none), Outcome::Rejected);
        let an_outpoint = OutPoint {
            txid: Hash256::sha256(b"a stake"),
            vout: 0,
        };
        for changes in [
            StakeChanges {
                spent: vec![an_outpoint],
                ..StakeChanges::default()
            },
            StakeChanges {
                created: vec![an_outpoint],
                ..StakeChanges::default()
            },
            StakeChanges {
                records: vec![Hash256::sha256(b"a record")],
                ..StakeChanges::default()
            },
        ] {
            assert_eq!(judge(&rejects, &changes), Outcome::Invalid);
            // A block that approves its parent may carry anything.
            assert_eq!(judge(&approves, &changes), Outcome::Approved);
        }
    }

    /// Pentest F-29 at the tip: a vote by a stake whose key the client
    /// already knows is burned makes the child invalid at once.
    #[test]
    fn a_vote_by_a_known_burned_stake_is_invalid_at_the_tip() {
        let params = Network::Regtest.params();
        let snapshot = voters();
        let (voted, child) = headers();
        let good: Vec<Vote> = (0..3).map(|r| vote(&snapshot, &voted, r, true)).collect();
        let none = StakeChanges::default();
        let judge = |banned: &BTreeSet<FfgKey>| {
            judge_child(&voted, &child, &good, &none, banned, &snapshot, params)
        };
        assert_eq!(judge(&BTreeSet::new()), Outcome::Approved);
        // Every test stake shares one finality key.
        assert_eq!(judge(&BTreeSet::from([[1u8; 48]])), Outcome::Invalid);
        assert_eq!(judge(&BTreeSet::from([[9u8; 48]])), Outcome::Approved);
    }

    #[test]
    fn the_high_s_helper_gives_a_signature_libsecp256k1_refuses_only_for_its_form() {
        // Sanity: flipping twice gives back the original, which verifies.
        let snapshot = voters();
        let (voted, _) = headers();
        let v = vote(&snapshot, &voted, 0, true);
        assert_eq!(high_s(high_s(v.sig)), v.sig);
        let stake = snapshot.stake(&v.stake).unwrap();
        assert!(v.verify(&stake.vote_key, Network::Regtest.params().magic));
        let mut high = v;
        high.sig = high_s(v.sig);
        assert!(!high.verify(&stake.vote_key, Network::Regtest.params().magic));
    }

    #[test]
    fn outcome_codes_round_trip() {
        for outcome in [
            Outcome::NotVoted,
            Outcome::Approved,
            Outcome::Rejected,
            Outcome::Invalid,
        ] {
            assert_eq!(Outcome::from_code(outcome.code()), Some(outcome));
        }
        assert_eq!(Outcome::from_code(4), None);
    }

    #[test]
    fn a_period_without_a_derived_state_is_pending() {
        let params = Network::Regtest.params();
        let chain = HeaderChain::in_memory(params).unwrap();
        let genesis = params.genesis_block().id();
        // Genesis's own period can't have voters: the empty snapshot.
        let snapshot = governing_snapshot(&chain, &genesis, 0).unwrap().unwrap();
        assert!(snapshot.is_empty() && !snapshot.voting_active());
    }
}
