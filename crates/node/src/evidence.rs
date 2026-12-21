//! The evidence gatherer (`docs/spec/finality.md` §8): node policy, not
//! consensus. The node keeps the signed finality votes it sees (wallets'
//! single-signer votes it relays, and the aggregates in recent blocks on any
//! branch) and, when a key's vote conflicts with one it holds (a double or
//! surround vote), builds the evidence for its own templates to carry. No
//! reward goes to whoever includes it (§8), so this is simply what an
//! honest node does.
//!
//! Only checked votes are taken: a relayed vote's signature against the
//! tip's committee, or, for a vote that doesn't fit the tip (another
//! branch's), against the key its relay names, once that key could be
//! burned here (it holds coins, so it is possession-proven, and isn't
//! banned) and the vote's target is near the tip's epoch (ADR 0080); a
//! connected block's aggregate as part of the block; a side block's
//! aggregate once its signature verifies over the keys its branch names. Evidence is checked again in full against the
//! next block's state before a template carries it, so a vote from another
//! branch can never burn a key that didn't sign it (every named key must
//! be possession-proven on this chain, §8). Evidence found here, or
//! relayed and checked, is relayed on (ADR 0080).
//!
//! A block aggregate with more signers than `max_evidence_signers` (64)
//! can't be evidence: past about 1,150 validators every committee is that
//! large, and evidence then comes from relayed single votes (ADR 0080).
//!
//! **Verified admission (ADR 0109 #73, C2).** Evidence is
//! kept in three places:
//! - the **main store**: pieces that passed the check the next block would
//!   make (`apply_evidence` on a copy of that block's state, [`verdict`]),
//!   one per key, at most [`MAX_MAIN`] keys, each place ranked by what the
//!   piece burns of that key's own coins ([`Worth`]). Only these are
//!   offered to templates and relayed again, so every piece offered can be
//!   carried and burns its maker, and a block never meets a piece it
//!   refuses. When it is full, a piece takes a place only from one worth
//!   strictly less, and the piece it displaces waits instead of being
//!   dropped. A main piece that can burn nothing here any more (its key
//!   burned, a reorganisation, a floor that moved) stays in its place at
//!   worth 0, dormant: not offered, the first to give its place up, and
//!   checked again if its key comes back;
//! - the **waiting list** ([`MAX_WAITING`], as large as the main store):
//!   pieces displaced from the main store, refused by a template, or not
//!   yet checked (the chain couldn't be read). On each new tip up to
//!   [`VERIFY_PER_TIP`] pieces are checked again, those that could take a
//!   place first, then the rest by how long ago they were last checked, and
//!   enter the main store when they pass and there is room. A key's waiting
//!   piece is replaced only by a better one;
//! - the **spare pieces** ([`MAX_SPARE`]): pieces the floor doesn't count
//!   yet (a double vote for `first_on - 1`, signed while finality is off)
//!   and pieces that failed the check (they burn nothing here, or were
//!   refused on two tips). They never take a place from a main or waiting
//!   piece; one that comes to count moves to the waiting list.
//!
//! Checking happens outside every lock (`Node::gather`,
//! `Node::evidence_tick`), and ranks are kept in an index, so nothing
//! re-checks the whole store under the chain's lock (seventh review, High
//! 2). A chain error moves no piece out of the main store.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use keystead_common::Hash256;
use keystead_consensus::bls::FfgKey;
use keystead_consensus::ffg::{is_equivocation, Evidence, IndexedVote};
use keystead_consensus::ffg_state::{BodyUndo, Burn, FfgState};
use keystead_consensus::Params;

/// Signed votes kept per key: enough for every recent target.
pub const VOTES_PER_KEY: usize = 16;
/// Signed votes kept in all (each may be shared by up to
/// `max_evidence_signers` keys): past it the oldest targets go first.
const MAX_VOTES: usize = 100_000;
/// Spare pieces kept at most: ones no block here can take yet.
pub const MAX_SPARE: usize = 64;
/// Keys with a checked piece in the main store at most (ADR 0109, C2).
/// A piece is at most about 6.7 KB (two votes of 64 keys), and one piece
/// naming several keys is shared between their places, so the main store
/// and the waiting list together stay under about 55 MB.
pub const MAX_MAIN: usize = 4_096;
/// Keys with a piece waiting for a place at most: as many as the main
/// store, so a main store's worth of displaced pieces all fit (review M1).
pub const MAX_WAITING: usize = 4_096;
/// Pieces checked per new tip, outside every lock: a bounded cost per
/// block however many wait.
pub const VERIFY_PER_TIP: usize = 16;
/// Main pieces offered to one template. Each is checked again under the
/// chain's lock (`Chain::next_evidence`), so this bounds that work; a
/// block takes at most `max_evidence_per_block` (4).
pub const TEMPLATE_TRIES: usize = 16;
/// Main pieces relayed again per round of relay maintenance.
pub const MAX_REBROADCAST: usize = 64;
/// Checks a waiting piece may fail, on different tips, before it goes back
/// to the spare pieces (review M3: one that is always refused mustn't take
/// the checking budget of every tip).
const MAX_REFUSALS: u8 = 2;

/// How many places each store has. The constants above, except in tests
/// and the fuzz target, which use small ones so the caps are reached.
#[derive(Clone, Copy, Debug)]
pub struct Caps {
    pub main: usize,
    pub waiting: usize,
    pub spare: usize,
}

impl Default for Caps {
    fn default() -> Self {
        Self {
            main: MAX_MAIN,
            waiting: MAX_WAITING,
            spare: MAX_SPARE,
        }
    }
}

/// What a piece is worth in one key's place when a full store chooses: the
/// coins it burns of that key, then its earlier target (a later one counts
/// under every floor an earlier one would). A piece not checked, failing
/// the check, or dormant is worth 0 coins, so it never takes the place of
/// one that passed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Worth {
    pub burn: u64,
    pub earlier: u64,
}

/// What the check the next block would make said of a piece ([`verdict`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// It can be carried, and burns this many base units of each key
    /// ([`burns_by_key`]). A key it names but burns nothing of (burned
    /// already, or holding no coins) gets no place for it (review M2: a
    /// piece naming many dead keys mustn't take a place for each).
    Burns(BTreeMap<FfgKey, u64>),
    /// The next block would refuse it.
    Refused,
    /// Names no key with anything to burn here: refused without its
    /// signatures (`Node::gather`). Leaves pieces already held alone; the
    /// tick judges those (third review, Low 1).
    NotLive,
    /// The chain couldn't be read: not checked.
    Unknown,
}

/// A piece in one key's place.
#[derive(Clone)]
struct Slot {
    piece: Arc<Evidence>,
    worth: Worth,
    /// The tip it was last checked on, so it is checked once per tip at
    /// most, and the tick count then, so the pieces checked least lately
    /// go first (review M3).
    tried: Option<(Hash256, u64)>,
    /// The tick that picked it to be checked, until its refusal is
    /// counted: a refusal counts only from that check, once (fourth
    /// review, Low A: a template's refusal or a gathered repeat doesn't).
    picked: Option<u64>,
    /// Checks it failed in a row.
    refusals: u8,
}

impl Slot {
    fn new(piece: &Arc<Evidence>, worth: Worth) -> Self {
        Self {
            piece: piece.clone(),
            worth,
            tried: None,
            picked: None,
            refusals: 0,
        }
    }
}

#[derive(Default)]
pub struct EvidenceGatherer {
    caps: Caps,
    /// By key, then by target epoch: the votes it signed. Two votes for one
    /// target are a double vote, so one is enough per target.
    votes: BTreeMap<FfgKey, BTreeMap<u64, Arc<IndexedVote>>>,
    held: usize,
    /// Checked pieces, one per key; dormant ones at worth 0.
    main: BTreeMap<FfgKey, Slot>,
    /// The main store by worth, lowest first.
    main_rank: BTreeSet<(Worth, FfgKey)>,
    /// Pieces waiting for a place.
    waiting: BTreeMap<FfgKey, Slot>,
    /// The waiting list by worth, lowest first.
    waiting_rank: BTreeSet<(Worth, FfgKey)>,
    /// Pieces no block here can take yet, one per key, kept (not dropped
    /// once the key burns): a reorganisation that undoes the burn, or
    /// moves the floor, finds it here again (f8 review M4).
    spare: BTreeMap<FfgKey, Evidence>,
    /// Spare pieces the check refused (review M3): not moved back to the
    /// waiting list, so a piece always refused isn't checked on every tip.
    /// A new piece for the key clears it.
    refused: BTreeSet<FfgKey>,
    /// Ticks so far: when each piece was last checked.
    ticks: u64,
}

/// The keys both votes of a piece name: the ones it burns.
pub fn shared(evidence: &Evidence) -> impl Iterator<Item = &FfgKey> {
    evidence
        .first
        .keys
        .iter()
        .filter(|k| evidence.second.keys.binary_search(k).is_ok())
}

/// Whether evidence whose earlier target is `target` counts under the
/// chain's evidence floor (ADR 0109): none does before finality has
/// switched on.
fn floor_counts(floor: Option<u64>, target: u64) -> bool {
    floor.is_some_and(|floor| target >= floor)
}

/// A conflict a vote makes with a held one, ranked (whether it counts,
/// its earlier target), first vote, second.
type Pair<'a> = ((bool, u64), &'a Arc<IndexedVote>, &'a Arc<IndexedVote>);

/// What a spare piece is worth when the spare store chooses: whether it
/// can burn a key here, whether it counts under the floor, then its
/// earlier target.
type Rank = (bool, bool, u64);

fn rank(evidence: &Evidence, floor: Option<u64>, live: &dyn Fn(&FfgKey) -> bool) -> Rank {
    (
        shared(evidence).any(live),
        counts(evidence, floor),
        earlier(evidence),
    )
}

/// A piece's earlier target: the one the floor is checked against
/// (`finality.md` §8).
fn earlier(evidence: &Evidence) -> u64 {
    evidence
        .first
        .data
        .target_epoch
        .min(evidence.second.data.target_epoch)
}

/// Whether a piece counts under `floor`: its earlier target is at or above
/// it.
pub fn counts(evidence: &Evidence, floor: Option<u64>) -> bool {
    floor_counts(floor, earlier(evidence))
}

/// What `burns` (from `apply_evidence` on a copy of `before`) took of each
/// key: each burned output's key, read from `before`, where it still was.
/// Sums saturate.
pub fn burns_by_key(before: &FfgState, burns: &[Burn]) -> BTreeMap<FfgKey, u64> {
    let mut out: BTreeMap<FfgKey, u64> = BTreeMap::new();
    for burn in burns {
        let key = before
            .stakes
            .get(&burn.outpoint)
            .map(|s| s.key)
            .or_else(|| before.unbonding.get(&burn.outpoint).map(|u| u.key));
        if let Some(key) = key {
            let sum = out.entry(key).or_default();
            *sum = sum.saturating_add(burn.amount);
        }
    }
    out
}

/// The check the next block on a tip would make of `evidence` (§8), on a
/// copy of that block's `state` at `height`: shape, floor, keys,
/// possession, both signatures, something left to burn. With an empty
/// body, as `Chain::next_evidence` checks a template's pieces. Slow (two
/// aggregate signatures): call it outside every lock.
pub fn verdict(params: &Params, state: &FfgState, height: u64, evidence: &Evidence) -> Verdict {
    if keystead_consensus::ffg::check_data(&[], std::slice::from_ref(evidence), 0, params).is_err()
        || !counts(evidence, state.evidence_floor())
    {
        return Verdict::Refused;
    }
    let mut trial = state.clone();
    match trial.apply_evidence(params, height, evidence, &BodyUndo::default(), true) {
        Ok(burns) => Verdict::Burns(burns_by_key(state, &burns)),
        Err(_) => Verdict::Refused,
    }
}

/// What [`EvidenceGatherer::gather`] did with a vote.
#[derive(Default)]
pub struct Gathered {
    /// The vote is now held for at least one of its keys: new to this node.
    pub kept: bool,
    /// The evidence it completed that counts under the floor: to be checked
    /// ([`verdict`]) and given to [`EvidenceGatherer::admit`]. Never
    /// refused here for want of room (ADR 0109, sixth review).
    pub found: Vec<Evidence>,
}

impl EvidenceGatherer {
    /// A gatherer with other caps (tests and the fuzz target).
    pub fn with_caps(caps: Caps) -> Self {
        Self {
            caps,
            ..Self::default()
        }
    }

    /// Takes a checked vote, on a chain where any target counts, and admits
    /// what it finds as if it had passed the check, burning 1 of each key.
    /// Returns how many new pieces of evidence it made.
    #[cfg(test)]
    pub fn observe(&mut self, vote: IndexedVote, params: &Params) -> usize {
        let found = self.gather(vote, params, Some(0), &|_| true).found;
        let made = found.len();
        for piece in found {
            let each = shared(&piece).map(|k| (*k, 1)).collect();
            self.admit(piece, Verdict::Burns(each), Some(0), &|_| true);
        }
        made
    }

    /// Takes a checked vote: whether it was new, and the evidence it made.
    /// A vote naming more keys than evidence may is skipped.
    ///
    /// `floor` is the chain's evidence floor now (`Chain::evidence_floor`,
    /// ADR 0109). Every conflict is kept, since one the floor doesn't count
    /// yet can count later: a double vote for `first_on - 1` is signed
    /// while finality is still off, and a reorganisation can move the
    /// floor. A piece that [`counts`] is handed back to be checked, and the
    /// vote isn't held (the piece holds it); one that doesn't count is kept
    /// as a spare, and the key's votes are still held, so a piece that
    /// counts can still form. Only a checked piece settles its key
    /// (`holds`, `has`, and no more gathering for it); otherwise a piece
    /// that can't burn would hide the key's later one that can, and the key
    /// would escape its burn. `live` says which keys a piece could burn
    /// here (`Chain::staked_keys`): a full spare store keeps pieces burning
    /// one first.
    pub fn gather(
        &mut self,
        vote: IndexedVote,
        params: &Params,
        floor: Option<u64>,
        live: &dyn Fn(&FfgKey) -> bool,
    ) -> Gathered {
        let ffg = &params.ffg;
        let mut out = Gathered::default();
        if vote.keys.is_empty() || vote.keys.len() > ffg.max_evidence_signers {
            return out;
        }
        let vote = Arc::new(vote);
        let target = vote.data.target_epoch;
        let mut inserted = Vec::new();
        for key in &vote.keys {
            if self.settled(key, floor) {
                continue;
            }
            let held = self.votes.entry(*key).or_default();
            // The pieces this vote makes with those held, best first: one
            // that counts now, and the latest earlier target, which counts
            // under every floor an earlier one would (also through a
            // reorganisation that raises the floor).
            let mut pairs: Vec<Pair> = held
                .values()
                .filter_map(|other| {
                    let (first, second) = if is_equivocation(&other.data, &vote.data) {
                        (other, &vote)
                    } else if is_equivocation(&vote.data, &other.data) {
                        (&vote, other)
                    } else {
                        return None;
                    };
                    let lower = first.data.target_epoch.min(second.data.target_epoch);
                    Some(((floor_counts(floor, lower), lower), first, second))
                })
                .collect();
            pairs.sort_by_key(|pair| std::cmp::Reverse(pair.0));
            // The first with the shape a block needs (a shared key,
            // ascending keys, an equivocation), checked as a block's would
            // be.
            let best = pairs.into_iter().find_map(|(_, first, second)| {
                let evidence = Evidence {
                    first: (**first).clone(),
                    second: (**second).clone(),
                    pops: Vec::new(),
                };
                keystead_consensus::ffg::check_data(&[], std::slice::from_ref(&evidence), 0, params)
                    .is_ok()
                    .then_some(evidence)
            });
            if let Some(evidence) = best {
                if counts(&evidence, floor) {
                    // C2: checked before it is kept, and never turned away
                    // here, so a full store can't make the key's piece
                    // vanish (ADR 0109, sixth review).
                    if !out.found.contains(&evidence) {
                        out.found.push(evidence);
                    }
                    continue;
                }
                self.keep_spare(key, evidence, floor, live, false);
            }
            let Some(held) = self.votes.get_mut(key) else {
                continue;
            };
            if held.contains_key(&target) {
                continue;
            }
            held.insert(target, vote.clone());
            inserted.push(*key);
            self.held += 1;
            while held.len() > VOTES_PER_KEY {
                // The oldest target goes first.
                held.pop_first();
                self.held -= 1;
            }
        }
        while self.held > MAX_VOTES {
            self.evict_oldest();
        }
        // New only if it outlived the eviction: a vote older than all a
        // key holds goes at once, so it is never relayed (ADR 0080: a key
        // signing old targets over and over can't make the network carry
        // them).
        out.kept = inserted.iter().any(|key| {
            self.votes
                .get(key)
                .and_then(|held| held.get(&target))
                .is_some_and(|held| Arc::ptr_eq(held, &vote))
        });
        out
    }

    /// Keeps a piece no block here can take yet as `key`'s spare, if it
    /// counts under more floors than the key's spare (review: an early
    /// double vote must not shield the key's later one) and the spare store
    /// has room for it.
    fn keep_spare(
        &mut self,
        key: &FfgKey,
        evidence: Evidence,
        floor: Option<u64>,
        live: &dyn Fn(&FfgKey) -> bool,
        refused: bool,
    ) -> bool {
        let same = self.spare.get(key).is_some_and(|piece| *piece == evidence);
        let better = self
            .spare
            .get(key)
            .is_none_or(|piece| earlier(&evidence) > earlier(piece));
        if same || (better && self.make_room(key, &evidence, floor, live)) {
            self.spare.insert(*key, evidence);
            if refused {
                self.refused.insert(*key);
            } else if !same {
                self.refused.remove(key);
            }
            return true;
        }
        false
    }

    /// Drops `key`'s spare piece.
    fn drop_spare(&mut self, key: &FfgKey) {
        self.spare.remove(key);
        self.refused.remove(key);
    }

    /// Whether `key` has a checked piece that counts under `floor`: nothing
    /// more is gathered for it.
    fn settled(&self, key: &FfgKey, floor: Option<u64>) -> bool {
        let checked = |slot: &Slot| slot.worth.burn > 0 && counts(&slot.piece, floor);
        self.main.get(key).is_some_and(checked) || self.waiting.get(key).is_some_and(checked)
    }

    /// Whether `key`'s vote `data` is held already, or adds nothing (the
    /// key has a checked piece that counts under `floor`): checked before a
    /// relayed vote's signature is.
    pub fn holds(
        &self,
        key: &FfgKey,
        data: &keystead_consensus::ffg::VoteData,
        floor: Option<u64>,
    ) -> bool {
        self.settled(key, floor)
            || self
                .votes
                .get(key)
                .and_then(|held| held.get(&data.target_epoch))
                .is_some_and(|held| held.data == *data)
    }

    /// Whether a piece would add nothing: every key it burns has a checked
    /// piece here already that counts under `floor`.
    pub fn has(&self, evidence: &Evidence, floor: Option<u64>) -> bool {
        shared(evidence).all(|key| self.settled(key, floor))
    }

    /// Takes a piece with the [`verdict`] the next block's check gave it
    /// (found here, relayed, or checked again). Whether it took a new
    /// place in the main store or the waiting list.
    ///
    /// - `Burns`: for each key it burns coins of, into the main store
    ///   unless that key has a piece there worth as much; when full, only
    ///   by displacing a piece worth strictly less, which then waits.
    ///   Otherwise it waits.
    /// - `Refused`: where it holds a place it counts a refusal: a main
    ///   piece goes back to the waiting list at worth 0, and a piece
    ///   refused on [`MAX_REFUSALS`] tips becomes a spare. Elsewhere it is
    ///   kept as a spare if there is room.
    /// - `Unknown`: it waits, unchecked, for the keys with no main piece,
    ///   where there is room without dropping another (review L1).
    pub fn admit(
        &mut self,
        evidence: Evidence,
        verdict: Verdict,
        floor: Option<u64>,
        live: &dyn Fn(&FfgKey) -> bool,
    ) -> bool {
        let keys: Vec<FfgKey> = shared(&evidence).copied().collect();
        let piece = Arc::new(evidence);
        let mut placed = false;
        match verdict {
            Verdict::Burns(each) => {
                let mut any = false;
                for key in &keys {
                    let burn = each.get(key).copied().unwrap_or(0);
                    if burn == 0 {
                        continue;
                    }
                    any = true;
                    let worth = Worth {
                        burn,
                        earlier: earlier(&piece),
                    };
                    placed |= self.place_main(*key, &piece, worth, floor, live);
                }
                // Passed, but burning no key it names: nothing to rank it
                // by (it can't happen: a passing piece burns something).
                if !any {
                    for key in keys {
                        if !self.main.contains_key(&key) {
                            self.keep_spare(&key, (*piece).clone(), floor, live, true);
                        }
                    }
                }
            }
            Verdict::NotLive => {
                for key in keys {
                    if !self.main.contains_key(&key) && !self.waiting.contains_key(&key) {
                        self.keep_spare(&key, (*piece).clone(), floor, live, false);
                    }
                }
            }
            Verdict::Refused => {
                // A refusal counts toward `MAX_REFUSALS` only from the
                // check of the tick that picked the piece, once (third
                // review, Low 1; fourth review, Low A).
                let ticks = self.ticks;
                let picked_now = |slot: &Slot| slot.piece == piece && slot.picked == Some(ticks);
                for key in keys {
                    if self
                        .main
                        .get(&key)
                        .is_some_and(|s| s.piece == piece && !picked_now(s))
                        || self
                            .waiting
                            .get(&key)
                            .is_some_and(|s| s.piece == piece && !picked_now(s))
                    {
                        continue;
                    }
                    let in_main = self.main.get(&key).is_some_and(|s| s.piece == piece);
                    let waiting = self.waiting.get(&key).is_some_and(|s| s.piece == piece);
                    if in_main {
                        // Dormant in its place (second review, Low 2:
                        // moving it out could drop it).
                        if let Some(slot) = self.take_main(&key) {
                            let refusals = slot.refusals.saturating_add(1);
                            if refusals >= MAX_REFUSALS {
                                self.keep_spare(&key, (*piece).clone(), floor, live, true);
                            } else {
                                self.dormant(
                                    key,
                                    Slot {
                                        refusals,
                                        picked: None,
                                        ..slot
                                    },
                                );
                            }
                        }
                    } else if waiting {
                        if let Some(slot) = self.take_waiting(&key) {
                            let refusals = slot.refusals.saturating_add(1);
                            if refusals >= MAX_REFUSALS {
                                self.keep_spare(&key, (*piece).clone(), floor, live, true);
                            } else {
                                let worth = Worth {
                                    burn: 0,
                                    ..slot.worth
                                };
                                self.place_waiting(
                                    key,
                                    Slot {
                                        worth,
                                        refusals,
                                        picked: None,
                                        ..slot
                                    },
                                    false,
                                );
                            }
                        }
                    } else if !self.main.contains_key(&key) {
                        // Not marked (second review, Medium 1): a piece
                        // refused at first sight, or naming no live key, may
                        // count after a reorganisation, and goes back to be
                        // checked only once its key is live.
                        self.keep_spare(&key, (*piece).clone(), floor, live, false);
                    }
                }
            }
            Verdict::Unknown => {
                let worth = Worth {
                    burn: 0,
                    earlier: earlier(&piece),
                };
                for key in keys {
                    let room =
                        self.waiting.len() < self.caps.waiting || self.waiting.contains_key(&key);
                    if self.main.contains_key(&key) {
                        continue;
                    }
                    if room {
                        placed |= self.place_waiting(key, Slot::new(&piece, worth), false);
                    } else {
                        // Kept where it can be (second review, Low 3): the
                        // vote that made it isn't held.
                        self.keep_spare(&key, (*piece).clone(), floor, live, false);
                    }
                }
            }
        }
        placed
    }

    /// Takes `key`'s main piece out of the store.
    fn take_main(&mut self, key: &FfgKey) -> Option<Slot> {
        let slot = self.main.remove(key)?;
        self.main_rank.remove(&(slot.worth, *key));
        Some(slot)
    }

    /// Takes `key`'s piece off the waiting list.
    fn take_waiting(&mut self, key: &FfgKey) -> Option<Slot> {
        let slot = self.waiting.remove(key)?;
        self.waiting_rank.remove(&(slot.worth, *key));
        Some(slot)
    }

    /// Puts `slot` back in `key`'s main place at worth 0: dormant, not
    /// offered, the first to give its place up, checked again from the
    /// next tip on.
    fn dormant(&mut self, key: FfgKey, slot: Slot) {
        let worth = Worth {
            burn: 0,
            ..slot.worth
        };
        self.main_rank.insert((worth, key));
        self.main.insert(key, Slot { worth, ..slot });
    }

    /// Puts `key`'s checked piece in the main store: replacing the key's
    /// own only if worth more; in a full store only in place of a piece
    /// worth strictly less (dormant ones first, at worth 0; a piece of
    /// equal worth burns its own maker, so a full store of them empties as
    /// they are carried), which then waits. A piece that finds no place
    /// waits itself. `piece` has just passed the check.
    fn place_main(
        &mut self,
        key: FfgKey,
        piece: &Arc<Evidence>,
        worth: Worth,
        floor: Option<u64>,
        live: &dyn Fn(&FfgKey) -> bool,
    ) -> bool {
        if let Some(slot) = self.main.get(&key) {
            if slot.worth >= worth {
                return false;
            }
            self.take_main(&key);
        } else if self.main.len() >= self.caps.main {
            let Some(&(low, _)) = self.main_rank.first() else {
                return false;
            };
            if worth <= low {
                return self.place_waiting(key, Slot::new(piece, worth), true);
            }
        }
        // The key's own waiting piece, if another, gives way to the piece
        // just checked, but is kept as a spare, not dropped (third review,
        // Low 3; fourth review, Low B: its worth is from an older check,
        // so it doesn't displace this one).
        let older = self
            .waiting
            .get(&key)
            .filter(|held| held.piece != *piece)
            .map(|held| (*held.piece).clone());
        // The key's own waiting place frees first, so a piece this one
        // displaces can take it.
        self.take_waiting(&key);
        if self.main.len() >= self.caps.main && !self.main.contains_key(&key) {
            if let Some(&(_, victim)) = self.main_rank.first() {
                if let Some(slot) = self.take_main(&victim) {
                    // Displaced, not dropped (C2).
                    self.place_waiting(victim, slot, false);
                }
            }
        }
        self.main.insert(key, Slot::new(piece, worth));
        self.main_rank.insert((worth, key));
        self.drop_spare(&key);
        if let Some(older) = older {
            self.keep_spare(&key, older, floor, live, false);
        }
        true
    }

    /// Puts `key`'s piece on the waiting list: replacing the key's own only
    /// if worth more, or with the same piece when `rechecked` (it has just
    /// passed the check, so its new worth holds, even lower: third review,
    /// Low 2); in a full list only in place of a piece worth strictly
    /// less, which is dropped.
    fn place_waiting(&mut self, key: FfgKey, slot: Slot, rechecked: bool) -> bool {
        if let Some(held) = self.waiting.get(&key) {
            // Never lowered by an unchecked repeat (second review, Low 3).
            let same = rechecked && held.piece == slot.piece;
            if held.worth >= slot.worth && !same {
                return false;
            }
        } else if self.waiting.len() >= self.caps.waiting {
            let Some(&(low, victim)) = self.waiting_rank.first() else {
                return false;
            };
            if slot.worth <= low {
                return false;
            }
            self.take_waiting(&victim);
        }
        self.take_waiting(&key);
        self.waiting_rank.insert((slot.worth, key));
        self.waiting.insert(key, slot);
        true
    }

    /// On a new tip:
    /// - main pieces that can burn nothing here any more (their keys
    ///   burned, or gone with a reorganisation) or no longer count become
    ///   dormant in place, at worth 0 (review M1: moving them out could
    ///   drop thousands at once);
    /// - spare pieces that now count, with a key `live` names, start
    ///   waiting;
    /// - up to [`VERIFY_PER_TIP`] pieces are handed back to be checked
    ///   ([`verdict`], then [`Self::admit`]): first checked waiting pieces
    ///   that could take a place, best first; then dormant main pieces and
    ///   unchecked waiting ones, those checked least lately first. Each
    ///   must count, name a key `live` names, and not have been checked on
    ///   `tip` (review M3).
    pub fn tick(
        &mut self,
        tip: &Hash256,
        floor: Option<u64>,
        live: &dyn Fn(&FfgKey) -> bool,
        reorganised: bool,
    ) -> Vec<Evidence> {
        self.ticks += 1;
        // A reorganisation can make a refused piece good (second review,
        // Medium 1): every spare may be checked again. At most the spare
        // store's size.
        if reorganised {
            self.refused.clear();
        }
        // A place is stale when its piece no longer counts or its own key
        // has nothing left to burn (second review, Low 1).
        let stale = |key: &FfgKey, slot: &Slot| {
            slot.worth.burn > 0 && (!counts(&slot.piece, floor) || !live(key))
        };
        let dead: Vec<FfgKey> = self
            .main
            .iter()
            .filter(|(key, slot)| stale(key, slot))
            .map(|(key, _)| *key)
            .collect();
        for key in dead {
            if let Some(slot) = self.take_main(&key) {
                self.dormant(key, slot);
            }
        }
        // Stale waiting pieces too (second review, Medium 2): at worth 0
        // they settle nothing and are the first to go.
        let dead: Vec<FfgKey> = self
            .waiting
            .iter()
            .filter(|(key, slot)| stale(key, slot))
            .map(|(key, _)| *key)
            .collect();
        for key in dead {
            if let Some(slot) = self.take_waiting(&key) {
                let worth = Worth {
                    burn: 0,
                    ..slot.worth
                };
                self.waiting_rank.insert((worth, key));
                self.waiting.insert(key, Slot { worth, ..slot });
            }
        }
        let ready: Vec<FfgKey> = self
            .spare
            .iter()
            .filter(|(key, piece)| {
                counts(piece, floor)
                    && !self.refused.contains(*key)
                    && live(key)
                    && !self.main.contains_key(*key)
                    && !self.waiting.contains_key(*key)
            })
            .map(|(key, _)| *key)
            .collect();
        for key in ready {
            if let Some(piece) = self.spare.get(&key).cloned() {
                let worth = Worth {
                    burn: 0,
                    earlier: earlier(&piece),
                };
                if self.place_waiting(key, Slot::new(&Arc::new(piece), worth), false) {
                    self.drop_spare(&key);
                }
            }
        }
        let eligible = |key: &FfgKey, slot: &Slot| {
            slot.tried.is_none_or(|(at, _)| at != *tip) && counts(&slot.piece, floor) && live(key)
        };
        // A checked waiting piece is worth checking only if it could take a
        // place: room, or worth more than the least main piece.
        let floor_worth = (self.main.len() >= self.caps.main)
            .then(|| self.main_rank.first().map(|(w, _)| *w))
            .flatten();
        let mut picked: Vec<(bool, FfgKey)> = self
            .waiting_rank
            .iter()
            .rev()
            .take_while(|(worth, _)| worth.burn > 0)
            .filter(|(worth, _)| floor_worth.is_none_or(|low| *worth > low))
            .filter(|(_, key)| self.waiting.get(key).is_some_and(|s| eligible(key, s)))
            .map(|(_, key)| (false, *key))
            .take(VERIFY_PER_TIP)
            .collect();
        if picked.len() < VERIFY_PER_TIP {
            let mut rest: Vec<(u64, bool, FfgKey)> = self
                .main
                .iter()
                .filter(|(k, s)| s.worth.burn == 0 && eligible(k, s))
                .map(|(k, s)| (s.tried.map_or(0, |(_, n)| n), true, *k))
                .chain(
                    self.waiting
                        .iter()
                        .filter(|(k, s)| s.worth.burn == 0 && eligible(k, s))
                        .map(|(k, s)| (s.tried.map_or(0, |(_, n)| n), false, *k)),
                )
                .collect();
            rest.sort_unstable();
            picked.extend(
                rest.into_iter()
                    .take(VERIFY_PER_TIP - picked.len())
                    .map(|(_, main, key)| (main, key)),
            );
        }
        let mut out: Vec<Evidence> = Vec::new();
        let stamp = Some((*tip, self.ticks));
        for (main, key) in picked {
            let store = if main {
                &mut self.main
            } else {
                &mut self.waiting
            };
            if let Some(slot) = store.get_mut(&key) {
                slot.tried = stamp;
                slot.picked = Some(self.ticks);
                if !out.iter().any(|e| *e == *slot.piece) {
                    out.push((*slot.piece).clone());
                }
            }
        }
        out
    }

    /// Drops every vote for the oldest target held (f8 review H3: a full
    /// store must keep taking new votes).
    fn evict_oldest(&mut self) {
        let Some(oldest) = self
            .votes
            .values()
            .filter_map(|held| held.keys().next().copied())
            .min()
        else {
            self.held = 0;
            return;
        };
        for held in self.votes.values_mut() {
            held.remove(&oldest);
        }
        self.votes.retain(|_, held| !held.is_empty());
        self.held = self.votes.values().map(BTreeMap::len).sum();
    }

    /// Makes room in a full spare store for `key`'s piece `incoming`, by
    /// dropping the piece worth least: one burning no key `live` names
    /// (its keys are burned, or not on this chain) first, then one that
    /// doesn't count under `floor`, then the earliest. Whether there is
    /// room: only by dropping a piece worth less (fourth and fifth
    /// reviews: pieces that cost nothing, because they can never burn,
    /// mustn't push out ones that can). Replacing a key's piece needs no
    /// room. The spare store is small, so the scan is short.
    fn make_room(
        &mut self,
        key: &FfgKey,
        incoming: &Evidence,
        floor: Option<u64>,
        live: &dyn Fn(&FfgKey) -> bool,
    ) -> bool {
        if self.spare.contains_key(key) || self.spare.len() < self.caps.spare {
            return true;
        }
        let Some((victim, worth)) = self
            .spare
            .iter()
            .map(|(k, e)| (*k, rank(e, floor, live)))
            .min_by_key(|(_, worth)| *worth)
        else {
            return true;
        };
        if rank(incoming, floor, live) <= worth {
            return false;
        }
        self.drop_spare(&victim);
        true
    }

    /// Checked evidence a block might carry, best first, one piece per
    /// key and each once, at most `limit`: leaving out dormant pieces,
    /// pieces that don't count under `floor` and pieces for keys `burned`
    /// says are burned. Only main pieces, so a template never meets one
    /// it refuses.
    pub fn pending(
        &self,
        burned: &dyn Fn(&FfgKey) -> bool,
        floor: Option<u64>,
        limit: usize,
    ) -> Vec<Evidence> {
        let mut out: Vec<Evidence> = Vec::new();
        let mut seen: Vec<&Arc<Evidence>> = Vec::new();
        for (worth, key) in self.main_rank.iter().rev() {
            if out.len() == limit || worth.burn == 0 {
                break;
            }
            let Some(slot) = self.main.get(key) else {
                continue;
            };
            // One piece can name several keys, and arrive more than once:
            // carried once.
            if !counts(&slot.piece, floor)
                || burned(key)
                || seen
                    .iter()
                    .any(|p| Arc::ptr_eq(p, &slot.piece) || ***p == *slot.piece)
            {
                continue;
            }
            seen.push(&slot.piece);
            out.push((*slot.piece).clone());
        }
        out
    }

    /// Notes that the next block on `tip` refused these main pieces: they
    /// wait at worth 0 and are checked again from the next tip on (C2: a
    /// refused piece is kept, not dropped).
    pub fn refuse(&mut self, tip: Hash256, pieces: &[Evidence]) {
        for piece in pieces {
            let keys: Vec<FfgKey> = shared(piece)
                .filter(|key| self.main.get(*key).is_some_and(|s| *s.piece == *piece))
                .copied()
                .collect();
            for key in keys {
                if let Some(slot) = self.take_main(&key) {
                    let tried = Some((tip, self.ticks));
                    self.dormant(key, Slot { tried, ..slot });
                }
            }
        }
    }

    /// How many keys hold a place in each store: main, waiting, spare.
    pub fn sizes(&self) -> (usize, usize, usize) {
        (self.main.len(), self.waiting.len(), self.spare.len())
    }

    /// Whether `key` holds a place in the main store or the waiting list
    /// with exactly `piece`.
    pub fn keeps(&self, key: &FfgKey, piece: &Evidence) -> bool {
        self.main
            .get(key)
            .or_else(|| self.waiting.get(key))
            .is_some_and(|s| *s.piece == *piece)
    }

    /// Checks the store's own bookkeeping: each index matches its store,
    /// no store is over its cap, every piece is kept only for a key it
    /// burns, and every held vote is counted. For tests and the fuzz
    /// target.
    pub fn check_invariants(&self) -> Result<(), String> {
        let ranks = |store: &BTreeMap<FfgKey, Slot>| -> BTreeSet<(Worth, FfgKey)> {
            store.iter().map(|(k, s)| (s.worth, *k)).collect()
        };
        if ranks(&self.main) != self.main_rank {
            return Err("main index out of step".into());
        }
        if ranks(&self.waiting) != self.waiting_rank {
            return Err("waiting index out of step".into());
        }
        if self.main.len() > self.caps.main
            || self.waiting.len() > self.caps.waiting
            || self.spare.len() > self.caps.spare
        {
            return Err("a store over its cap".into());
        }
        if self.refused.iter().any(|k| !self.spare.contains_key(k)) {
            return Err("a refused mark without its spare".into());
        }
        if self.main.keys().any(|k| self.waiting.contains_key(k)) {
            return Err("a key both in the main store and waiting".into());
        }
        if self
            .main
            .iter()
            .chain(&self.waiting)
            .any(|(k, s)| !shared(&s.piece).any(|x| x == k))
            || self.spare.iter().any(|(k, e)| !shared(e).any(|x| x == k))
        {
            return Err("a piece kept for a key it doesn't burn".into());
        }
        if self.votes.values().map(BTreeMap::len).sum::<usize>() != self.held
            || self.held > MAX_VOTES
            || self.votes.values().any(|h| h.len() > VOTES_PER_KEY)
        {
            return Err("held votes miscounted".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keystead_consensus::ffg::VoteData;
    use keystead_consensus::Network;

    fn params() -> &'static Params {
        Network::Regtest.params()
    }

    fn vote(keys: &[u8], source: u64, target: u64, hash: u8) -> IndexedVote {
        IndexedVote {
            keys: keys.iter().map(|&k| [k; 48]).collect(),
            data: VoteData {
                slot_height: target * params().ffg.checkpoint_interval + 2,
                source_epoch: source,
                source_hash: Hash256::ZERO,
                target_epoch: target,
                target_hash: Hash256([hash; 32]),
            },
            sig: [0; 96],
        }
    }

    fn key(n: u32) -> FfgKey {
        let mut k = [0u8; 48];
        k[..4].copy_from_slice(&n.to_be_bytes());
        k
    }

    fn single(n: u32, source: u64, target: u64, hash: u8) -> IndexedVote {
        IndexedVote {
            keys: vec![key(n)],
            ..vote(&[1], source, target, hash)
        }
    }

    /// Key `n`'s double vote for `target`, as a piece.
    fn piece(n: u32, target: u64) -> Evidence {
        Evidence {
            first: single(n, 0, target, 1),
            second: single(n, 0, target, 2),
            pops: Vec::new(),
        }
    }

    /// A check that passed, burning `burn` of every key the piece names.
    fn each(piece: &Evidence, burn: u64) -> Verdict {
        Verdict::Burns(shared(piece).map(|k| (*k, burn)).collect())
    }

    fn small() -> Caps {
        Caps {
            main: 8,
            waiting: 8,
            spare: 4,
        }
    }

    fn all(g: &EvidenceGatherer) -> Vec<Evidence> {
        g.pending(&|_| false, Some(0), usize::MAX)
    }

    /// Gathers a vote and admits what it finds as the check would judge it
    /// here: it burns 1 of each `live` key, or is refused if none is.
    fn take(
        g: &mut EvidenceGatherer,
        vote: IndexedVote,
        floor: Option<u64>,
        live: &dyn Fn(&FfgKey) -> bool,
    ) -> Gathered {
        let gathered = g.gather(vote, params(), floor, live);
        for found in &gathered.found {
            let burns: BTreeMap<FfgKey, u64> =
                shared(found).filter(|k| live(k)).map(|k| (*k, 1)).collect();
            let verdict = if burns.is_empty() {
                Verdict::Refused
            } else {
                Verdict::Burns(burns)
            };
            g.admit(found.clone(), verdict, floor, live);
        }
        g.check_invariants().unwrap();
        gathered
    }

    /// A tick, with every piece it hands back checked as burning `burn` of
    /// each key.
    fn tick_all(
        g: &mut EvidenceGatherer,
        tip: u8,
        floor: Option<u64>,
        live: &dyn Fn(&FfgKey) -> bool,
        burn: u64,
    ) -> usize {
        let picked = g.tick(&Hash256([tip; 32]), floor, live, false);
        let n = picked.len();
        for piece in picked {
            let verdict = each(&piece, burn);
            g.admit(piece, verdict, floor, live);
        }
        g.check_invariants().unwrap();
        n
    }

    #[test]
    fn a_double_vote_makes_evidence_once() {
        let mut g = EvidenceGatherer::default();
        assert_eq!(g.observe(vote(&[1], 0, 5, 1), params()), 0);
        // The same vote again, and another key's: nothing.
        assert_eq!(g.observe(vote(&[1], 0, 5, 1), params()), 0);
        assert_eq!(g.observe(vote(&[2], 0, 5, 2), params()), 0);
        assert_eq!(g.observe(vote(&[1], 0, 5, 2), params()), 1);
        let pending = all(&g);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].first.data.target_hash, Hash256([1; 32]));
        assert_eq!(pending[0].second.data.target_hash, Hash256([2; 32]));
        // A third conflicting vote by the same key adds nothing.
        assert_eq!(g.observe(vote(&[1], 0, 5, 3), params()), 0);
        assert_eq!(all(&g).len(), 1);
    }

    /// f8 review M1, M4: evidence isn't offered while its key is burned,
    /// and a piece the next block refuses isn't offered again on that tip;
    /// both are kept, and checked again on a later tip.
    #[test]
    fn evidence_is_kept_through_burns_and_refusals() {
        let mut g = EvidenceGatherer::default();
        g.observe(vote(&[1], 0, 5, 1), params());
        g.observe(vote(&[1], 0, 5, 2), params());
        assert!(g.pending(&|k| *k == [1; 48], Some(0), 16).is_empty());
        assert_eq!(all(&g).len(), 1);
        let piece = all(&g);
        g.refuse(Hash256::ZERO, &piece);
        assert!(all(&g).is_empty());
        // Dormant in its place (second review, Low 2).
        assert_eq!(g.sizes(), (1, 0, 0));
        // Not checked again on the tip that refused it.
        assert!(g.tick(&Hash256::ZERO, Some(0), &|_| true, false).is_empty());
        // The next tip checks it again; passing, it is offered again.
        assert_eq!(tick_all(&mut g, 1, Some(0), &|_| true, 5), 1);
        assert_eq!(all(&g), piece);
        // Its key burned: dormant in its place, not offered.
        assert_eq!(tick_all(&mut g, 2, Some(0), &|_| false, 5), 0);
        assert!(all(&g).is_empty());
        assert_eq!(g.sizes(), (1, 0, 0));
        // The burn undone: checked again, and back.
        assert_eq!(tick_all(&mut g, 3, Some(0), &|_| true, 5), 1);
        assert_eq!(all(&g), piece);
    }

    /// ADR 0080: a vote is new only once; one older than every target its
    /// key holds is dropped at once and not counted as new, so it is never
    /// relayed; found and relayed evidence is held once per key, and only
    /// once checked.
    #[test]
    fn only_votes_kept_count_as_new_and_evidence_is_admitted_once() {
        let mut g = EvidenceGatherer::default();
        assert!(
            g.gather(vote(&[1], 0, 50, 1), params(), Some(0), &|_| true)
                .kept
        );
        assert!(
            !g.gather(vote(&[1], 0, 50, 1), params(), Some(0), &|_| true)
                .kept
        );
        for target in 51..(50 + VOTES_PER_KEY as u64) {
            assert!(
                g.gather(vote(&[1], 0, target, 1), params(), Some(0), &|_| true)
                    .kept
            );
        }
        assert!(
            !g.gather(vote(&[1], 0, 10, 1), params(), Some(0), &|_| true)
                .kept,
            "too old"
        );
        let found = g
            .gather(vote(&[1], 0, 50, 2), params(), Some(0), &|_| true)
            .found;
        assert_eq!(found.len(), 1);
        // Found, not yet checked: nothing settled, nothing offered.
        assert!(!g.has(&found[0], Some(0)));
        assert!(all(&g).is_empty());
        let v = each(&found[0], 1);
        assert!(g.admit(found[0].clone(), v.clone(), Some(0), &|_| true));
        assert!(g.has(&found[0], Some(0)));
        assert!(!g.admit(found[0].clone(), v.clone(), Some(0), &|_| true));
        let mut h = EvidenceGatherer::default();
        assert!(!h.has(&found[0], Some(0)));
        assert!(h.admit(found[0].clone(), v, Some(0), &|_| true));
        assert!(h.has(&found[0], Some(0)));
        assert_eq!(all(&h), found);
    }

    #[test]
    fn a_surround_vote_puts_the_surrounding_vote_first() {
        let mut g = EvidenceGatherer::default();
        g.observe(vote(&[1], 3, 4, 1), params());
        assert_eq!(g.observe(vote(&[1], 2, 6, 1), params()), 1);
        let evidence = &all(&g)[0];
        assert_eq!(
            (
                evidence.first.data.source_epoch,
                evidence.first.data.target_epoch
            ),
            (2, 6)
        );
        assert!(is_equivocation(&evidence.first.data, &evidence.second.data));
    }

    /// A block's aggregate and a single vote share one key: evidence names
    /// both votes whole, and burns the shared key.
    #[test]
    fn an_aggregate_and_a_single_vote_conflict_on_their_shared_key() {
        let mut g = EvidenceGatherer::default();
        g.observe(vote(&[1, 2, 3], 0, 5, 1), params());
        assert_eq!(g.observe(vote(&[2], 0, 5, 2), params()), 1);
        let evidence = &all(&g)[0];
        assert_eq!(evidence.first.keys.len(), 3);
        assert_eq!(evidence.second.keys, vec![[2; 48]]);
    }

    /// Old votes stay (a key with stake can be burned for them whenever),
    /// up to [`VOTES_PER_KEY`] targets per key; a vote naming more keys
    /// than evidence may isn't kept.
    #[test]
    fn votes_are_kept_by_key_and_too_many_signers_are_skipped() {
        let mut g = EvidenceGatherer::default();
        let many: Vec<u8> = (1..=params().ffg.max_evidence_signers as u8 + 1).collect();
        g.observe(vote(&many, 0, 5, 1), params());
        assert_eq!(g.held, 0);
        g.observe(vote(&[1], 0, 5, 1), params());
        for target in 100..(100 + VOTES_PER_KEY as u64 - 1) {
            g.observe(vote(&[1], 0, target, 1), params());
        }
        assert_eq!(g.held, VOTES_PER_KEY);
        assert_eq!(g.observe(vote(&[1], 0, 5, 2), params()), 1);
        // One more target pushes the oldest out.
        let mut h = EvidenceGatherer::default();
        h.observe(vote(&[1], 0, 5, 1), params());
        for target in 100..(100 + VOTES_PER_KEY as u64) {
            h.observe(vote(&[1], 0, target, 1), params());
        }
        assert_eq!(h.observe(vote(&[1], 0, 5, 2), params()), 0);
    }

    /// ADR 0109 (reviews of the burns-wait merge): a piece the floor
    /// doesn't count doesn't settle its key, so the key's later double vote
    /// at or above the floor is still found and replaces it.
    #[test]
    fn a_piece_below_the_floor_does_not_hide_later_evidence() {
        let mut g = EvidenceGatherer::default();
        let floor = Some(10);
        let live = |_: &FfgKey| true;
        assert!(take(&mut g, vote(&[1], 0, 5, 1), floor, &live).kept);
        take(&mut g, vote(&[1], 0, 5, 2), floor, &live);
        assert!(g.pending(&|_| false, floor, 16).is_empty());
        assert_eq!(g.sizes(), (0, 0, 1));
        assert!(!g.holds(&[1; 48], &vote(&[1], 0, 12, 1).data, floor));
        // Its votes are still held; the floor's own target counts.
        assert!(take(&mut g, vote(&[1], 0, 10, 1), floor, &live).kept);
        take(&mut g, vote(&[1], 0, 10, 2), floor, &live);
        let pending = g.pending(&|_| false, floor, 16);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].first.data.target_epoch, 10);
        assert!(g.has(&pending[0], floor));
        assert!(g.holds(&[1; 48], &vote(&[1], 0, 12, 1).data, floor));
        // The checked piece took the spare's place.
        assert_eq!(g.sizes(), (1, 0, 0));
        // A surround vote reaching below the floor isn't evidence either.
        let mut h = EvidenceGatherer::default();
        take(&mut h, vote(&[2], 6, 7, 1), floor, &live);
        take(&mut h, vote(&[2], 5, 12, 1), floor, &live);
        assert!(h.pending(&|_| false, floor, 16).is_empty());
    }

    /// ADR 0109 (second review): a double vote for `first_on - 1` is
    /// signed while finality is still off, with no floor yet; it is kept,
    /// and once the switch-on sets the floor to its target it is checked
    /// on the next tip and offered.
    #[test]
    fn a_double_vote_before_the_switch_on_counts_once_it_is_on() {
        let mut g = EvidenceGatherer::default();
        let live = |_: &FfgKey| true;
        assert!(take(&mut g, vote(&[1], 0, 5, 1), None, &live).kept);
        take(&mut g, vote(&[1], 0, 5, 2), None, &live);
        assert!(g.pending(&|_| false, None, 16).is_empty());
        // Before the switch-on nothing settles the key.
        assert!(!g.holds(&[1; 48], &vote(&[1], 0, 6, 1).data, None));
        let on = Some(5);
        assert_eq!(tick_all(&mut g, 1, on, &live, 10), 1);
        let pending = g.pending(&|_| false, on, 16);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].first.data.target_hash, Hash256([1; 32]));
        assert_eq!(pending[0].second.data.target_hash, Hash256([2; 32]));
        assert!(g.has(&pending[0], on));
        assert!(!g.has(&pending[0], Some(6)));
    }

    /// Third review (High): before the switch-on nothing counts, so an
    /// early double vote must not shield the key's double vote for
    /// `first_on - 1`: a piece with a later earlier target replaces it.
    #[test]
    fn an_early_double_vote_does_not_shield_a_later_one() {
        let mut g = EvidenceGatherer::default();
        let live = |_: &FfgKey| true;
        take(&mut g, vote(&[1], 0, 3, 1), None, &live);
        take(&mut g, vote(&[1], 0, 3, 2), None, &live);
        take(&mut g, vote(&[1], 0, 5, 1), None, &live);
        take(&mut g, vote(&[1], 0, 5, 2), None, &live);
        // An older one doesn't replace it.
        take(&mut g, vote(&[1], 0, 4, 1), None, &live);
        take(&mut g, vote(&[1], 0, 4, 2), None, &live);
        tick_all(&mut g, 1, Some(5), &live, 10);
        let pending = g.pending(&|_| false, Some(5), 16);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].first.data.target_epoch, 5);
    }

    /// Replacing a key's piece doesn't evict another key's from a full
    /// store: spare or main.
    #[test]
    fn replacing_a_piece_evicts_nothing() {
        let live = |_: &FfgKey| true;
        let mut g = EvidenceGatherer::default();
        for n in 0..MAX_SPARE as u32 {
            let target = if n == 0 { 25 } else { 20 };
            take(&mut g, single(n, 0, target, 1), None, &live);
            take(&mut g, single(n, 0, target, 2), None, &live);
        }
        take(&mut g, single(0, 0, 31, 1), None, &live);
        take(&mut g, single(0, 0, 31, 2), None, &live);
        assert_eq!(g.spare.len(), MAX_SPARE);
        assert!((0..MAX_SPARE as u32).all(|n| g.spare.contains_key(&key(n))));
        assert_eq!(g.spare[&key(0)].first.data.target_epoch, 31);
        // The main store: a better piece for a key there replaces only its own.
        let mut h = EvidenceGatherer::with_caps(small());
        for n in 0..8 {
            h.admit(piece(n, 20), each(&piece(n, 20), 10), Some(0), &live);
        }
        assert!(h.admit(piece(0, 21), each(&piece(0, 21), 10), Some(0), &live));
        assert_eq!(h.sizes(), (8, 0, 0));
        assert_eq!(h.main[&key(0)].piece.first.data.target_epoch, 21);
        h.check_invariants().unwrap();
    }

    /// Fourth and fifth reviews (Medium), for the spare store: a piece
    /// that can never burn doesn't push out one that can; a piece burning
    /// a live key pushes out a dead one; ties are refused.
    #[test]
    fn a_full_spare_store_drops_dead_pieces_first() {
        let big = MAX_SPARE as u32;
        let live = |k: &FfgKey| *k == key(big);
        let mut g = EvidenceGatherer::default();
        for n in 0..MAX_SPARE as u32 {
            take(&mut g, single(n, 0, 20, 1), None, &live);
            take(&mut g, single(n, 0, 20, 2), None, &live);
        }
        assert_eq!(g.spare.len(), MAX_SPARE);
        take(&mut g, single(big, 0, 3, 1), None, &live);
        take(&mut g, single(big, 0, 3, 2), None, &live);
        assert!(g.spare.contains_key(&key(big)));
        assert_eq!(g.spare.len(), MAX_SPARE);
        // With every key live, a piece worth the same as all the store
        // holds doesn't push one out.
        let mut h = EvidenceGatherer::default();
        for n in 0..MAX_SPARE as u32 {
            take(&mut h, single(n, 0, 20, 1), None, &|_| true);
            take(&mut h, single(n, 0, 20, 2), None, &|_| true);
        }
        take(&mut h, single(big, 0, 20, 1), None, &|_| true);
        take(&mut h, single(big, 0, 20, 2), None, &|_| true);
        assert!(!h.spare.contains_key(&key(big)));
    }

    /// A relayed piece that counts and passed the check replaces a spare
    /// one that doesn't count.
    #[test]
    fn a_relayed_piece_that_counts_replaces_one_that_does_not() {
        let mut g = EvidenceGatherer::default();
        let floor = Some(10);
        take(&mut g, vote(&[1], 0, 5, 1), floor, &|_| true);
        take(&mut g, vote(&[1], 0, 5, 2), floor, &|_| true);
        let mut other = EvidenceGatherer::default();
        take(&mut other, vote(&[1], 0, 11, 1), floor, &|_| true);
        take(&mut other, vote(&[1], 0, 11, 2), floor, &|_| true);
        let piece = other.pending(&|_| false, floor, 16).remove(0);
        assert!(!g.has(&piece, floor));
        let v = each(&piece, 1);
        assert!(g.admit(piece.clone(), v.clone(), floor, &|_| true));
        assert!(!g.admit(piece.clone(), v, floor, &|_| true));
        assert_eq!(g.pending(&|_| false, floor, 16), vec![piece]);
        assert_eq!(g.sizes(), (1, 0, 0));
    }

    /// f8 review H3: a full store drops its oldest targets and keeps
    /// taking new votes, so a new double vote is still found.
    #[test]
    fn a_full_store_drops_the_oldest_targets() {
        let mut g = EvidenceGatherer::default();
        let keys = (MAX_VOTES / VOTES_PER_KEY) as u32 + 100;
        for target in 0..VOTES_PER_KEY as u64 {
            for n in 0..keys {
                g.observe(single(n, 0, target, 1), params());
            }
        }
        assert!(g.held <= MAX_VOTES);
        let last = VOTES_PER_KEY as u64;
        g.observe(single(7, 0, last, 1), params());
        assert_eq!(g.observe(single(7, 0, last, 2), params()), 1);
    }

    // --- Verified admission (ADR 0109 C2) ---

    /// The sixth review's attack: the store is full of cheap pieces (one
    /// minimum stake each) for the current epoch when a large key
    /// double-signs for it. Its piece used to tie and be refused, and was
    /// never formed again. Now it outranks them by what it burns, and the
    /// piece it displaces waits. At the real caps.
    #[test]
    fn a_large_key_is_not_crowded_out_by_cheap_pieces() {
        let floor = Some(10);
        let live = |_: &FfgKey| true;
        let mut g = EvidenceGatherer::default();
        for n in 0..MAX_MAIN as u32 {
            g.admit(piece(n, 20), each(&piece(n, 20), 10), floor, &live);
        }
        let big = MAX_MAIN as u32;
        let found = g.gather(single(big, 0, 20, 1), params(), floor, &live);
        assert!(found.found.is_empty());
        let found = g
            .gather(single(big, 0, 20, 2), params(), floor, &live)
            .found;
        assert_eq!(found.len(), 1, "found even with every store full");
        let v = each(&found[0], 1_365);
        assert!(g.admit(found[0].clone(), v, floor, &live));
        assert_eq!(g.pending(&|_| false, floor, 1)[0], found[0]);
        assert_eq!(g.sizes(), (MAX_MAIN, 1, 0));
        g.check_invariants().unwrap();
    }

    /// The same attack when the key's piece is worth no more than the
    /// fillers: it waits (it isn't dropped), its key counts as settled, and
    /// it is checked and offered once the fillers are carried and burn.
    #[test]
    fn a_tied_piece_waits_and_takes_a_place_once_one_frees() {
        let floor = Some(10);
        let mut g = EvidenceGatherer::with_caps(small());
        for n in 0..8 {
            g.admit(piece(n, 20), each(&piece(n, 20), 10), floor, &|_| true);
        }
        let tied = piece(8, 20);
        assert!(g.admit(tied.clone(), each(&tied, 10), floor, &|_| true));
        assert_eq!(g.sizes(), (8, 1, 0));
        assert!(g.has(&tied, floor), "waiting and checked: settled");
        assert!(!all(&g).contains(&tied));
        // With every place taken by a piece worth as much, checking it
        // again is pointless: the tick's budget goes elsewhere (review M3).
        assert_eq!(tick_all(&mut g, 1, floor, &|_| true, 10), 0);
        // Two fillers carried: their keys burn, and their places go dormant.
        let live = |x: &FfgKey| *x != key(0) && *x != key(1);
        assert_eq!(tick_all(&mut g, 2, floor, &live, 10), 1);
        assert!(g.pending(&|_| false, floor, usize::MAX).contains(&tied));
        assert_eq!(g.sizes(), (8, 1, 0), "a dormant filler waits in its stead");
    }

    /// Seventh review (High 1): a piece that failed the check (a key proven
    /// only on another branch, or burning nothing) never reaches the main
    /// store or a template, and can't take a checked piece's place.
    #[test]
    fn a_piece_that_fails_the_check_is_never_offered() {
        let floor = Some(10);
        let live = |_: &FfgKey| true;
        let mut g = EvidenceGatherer::default();
        g.gather(single(1, 0, 20, 1), params(), floor, &live);
        let found = g.gather(single(1, 0, 20, 2), params(), floor, &live).found;
        assert!(!g.admit(found[0].clone(), Verdict::Refused, floor, &live));
        assert!(all(&g).is_empty());
        assert_eq!(g.sizes(), (0, 0, 1));
        assert!(!g.has(&found[0], floor), "a refused piece settles nothing");
        // Full stores of checked pieces aren't displaced by unchecked ones
        // (review L1: nor are unchecked ones dropped for them).
        let mut h = EvidenceGatherer::with_caps(small());
        for n in 0..16 {
            h.admit(piece(n, 20), each(&piece(n, 20), 10), floor, &live);
        }
        assert_eq!(h.sizes(), (8, 8, 0));
        assert!(!h.admit(piece(16, 30), Verdict::Unknown, floor, &live));
        assert!(!h.keeps(&key(16), &piece(16, 30)));
        h.check_invariants().unwrap();
    }

    /// A chain error leaves the piece waiting, unchecked; the next tip
    /// checks it.
    #[test]
    fn an_unchecked_piece_waits_for_the_next_tip() {
        let floor = Some(0);
        let live = |_: &FfgKey| true;
        let mut g = EvidenceGatherer::default();
        assert!(g.admit(piece(1, 5), Verdict::Unknown, floor, &live));
        assert!(all(&g).is_empty());
        assert!(!g.has(&piece(1, 5), floor));
        assert_eq!(tick_all(&mut g, 1, floor, &live, 7), 1);
        assert_eq!(all(&g), vec![piece(1, 5)]);
        // A key with a main piece doesn't take an unchecked one.
        assert!(!g.admit(piece(1, 6), Verdict::Unknown, floor, &live));
    }

    /// Each tip checks at most [`VERIFY_PER_TIP`] pieces, each once per
    /// tip, the least lately checked first, so every waiting piece is
    /// reached; a template is offered at most its limit, best first.
    #[test]
    fn work_per_tip_and_per_template_is_bounded() {
        let floor = Some(0);
        let live = |_: &FfgKey| true;
        let mut g = EvidenceGatherer::default();
        for n in 0..100u32 {
            g.admit(piece(n, 5), Verdict::Unknown, floor, &live);
        }
        let tip = Hash256([1; 32]);
        let mut seen = BTreeSet::new();
        loop {
            let picked = g.tick(&tip, floor, &live, false);
            assert!(picked.len() <= VERIFY_PER_TIP);
            if picked.is_empty() {
                break;
            }
            for p in picked {
                assert!(seen.insert(p.first.keys[0]), "once per tip");
            }
        }
        assert_eq!(seen.len(), 100);
        // On new tips, the least lately checked go first: 100 pieces are
        // all reached again within seven tips.
        let mut again = BTreeSet::new();
        for t in 2..9u8 {
            for p in g.tick(&Hash256([t; 32]), floor, &live, false) {
                again.insert(p.first.keys[0]);
            }
        }
        assert_eq!(again.len(), 100);
        for n in 0..100u32 {
            g.admit(
                piece(n, 5),
                each(&piece(n, 5), u64::from(n) + 1),
                floor,
                &live,
            );
        }
        let offered = g.pending(&|_| false, floor, TEMPLATE_TRIES);
        assert_eq!(offered.len(), TEMPLATE_TRIES);
        assert_eq!(offered[0], piece(99, 5), "best first");
    }

    /// One piece naming several keys takes a place for each key it burns
    /// coins of, ranked by that key's own coins, and is offered once
    /// (review M2: dead keys it names get no place).
    #[test]
    fn a_piece_takes_places_only_for_keys_it_burns() {
        let mut g = EvidenceGatherer::default();
        g.observe(vote(&[1, 2, 3], 0, 5, 1), params());
        assert_eq!(g.observe(vote(&[1, 2, 3], 0, 5, 2), params()), 1);
        assert_eq!(g.sizes().0, 3);
        assert_eq!(all(&g).len(), 1);
        let p = all(&g).remove(0);
        let mut h = EvidenceGatherer::default();
        let burns = BTreeMap::from([([2; 48], 500)]);
        assert!(h.admit(p.clone(), Verdict::Burns(burns), Some(0), &|_| true));
        assert_eq!(h.sizes(), (1, 0, 0));
        assert_eq!(h.main[&[2; 48]].worth.burn, 500);
        // A check that passed but names no key it burns: kept as a spare
        // for each key.
        let mut j = EvidenceGatherer::default();
        assert!(!j.admit(p, Verdict::Burns(BTreeMap::new()), Some(0), &|_| true));
        assert_eq!(j.sizes(), (0, 0, 3));
    }

    /// Review M1: a reorganisation that leaves every main piece unable to
    /// burn (across the switch-on: no floor) drops none of them; when the
    /// floor comes back they are checked again and offered.
    #[test]
    fn a_reorganisation_drops_no_main_piece() {
        let live = |_: &FfgKey| true;
        let mut g = EvidenceGatherer::with_caps(small());
        for n in 0..8 {
            g.admit(piece(n, 20), each(&piece(n, 20), 10), Some(10), &live);
        }
        for n in 8..16 {
            g.admit(piece(n, 20), each(&piece(n, 20), 9), Some(10), &live);
        }
        assert_eq!(g.sizes(), (8, 8, 0));
        assert_eq!(tick_all(&mut g, 1, None, &live, 10), 0);
        assert_eq!(g.sizes(), (8, 8, 0), "dormant, not dropped");
        assert!(g.pending(&|_| false, Some(10), 16).is_empty());
        let mut reached = 0;
        for t in 2..10u8 {
            reached += tick_all(&mut g, t, Some(10), &live, 10);
        }
        assert!(reached >= 8);
        assert_eq!(g.pending(&|_| false, Some(10), 16).len(), 8);
    }

    /// Review M3: a piece refused on two tips goes back to the spare
    /// pieces, so it stops taking the checking budget.
    #[test]
    fn a_piece_refused_twice_becomes_a_spare() {
        let floor = Some(0);
        let live = |_: &FfgKey| true;
        let mut g = EvidenceGatherer::default();
        g.admit(piece(1, 5), Verdict::Unknown, floor, &live);
        for t in 1..=2u8 {
            let picked = g.tick(&Hash256([t; 32]), floor, &live, false);
            assert_eq!(picked.len(), 1);
            g.admit(picked[0].clone(), Verdict::Refused, floor, &live);
        }
        assert_eq!(g.sizes(), (0, 0, 1));
        // It isn't moved back to be checked on every tip.
        assert!(g.tick(&Hash256([3; 32]), floor, &live, false).is_empty());
        g.check_invariants().unwrap();
        // A reorganisation can make it good: checked again (second review,
        // Medium 1).
        assert_eq!(g.tick(&Hash256([4; 32]), floor, &live, true).len(), 1);
        g.check_invariants().unwrap();
    }

    /// Second review, Medium 1: a piece refused at first sight (or naming
    /// no live key) isn't marked, so it is checked once its key is live.
    #[test]
    fn a_piece_refused_at_first_sight_is_checked_once_its_key_is_live() {
        let floor = Some(0);
        let mut g = EvidenceGatherer::default();
        g.admit(piece(1, 5), Verdict::Refused, floor, &|_| false);
        assert_eq!(g.sizes(), (0, 0, 1));
        assert!(g
            .tick(&Hash256([1; 32]), floor, &|_| false, false)
            .is_empty());
        assert_eq!(tick_all(&mut g, 2, floor, &|_| true, 3), 1);
        assert_eq!(all(&g), vec![piece(1, 5)]);
    }

    /// Second review, Medium 2: a checked waiting piece whose key has
    /// nothing left to burn loses its worth, so it settles nothing and is
    /// the first to go.
    #[test]
    fn a_stale_waiting_piece_settles_nothing() {
        let floor = Some(0);
        let mut g = EvidenceGatherer::with_caps(small());
        for n in 0..9 {
            g.admit(piece(n, 5), each(&piece(n, 5), 10), floor, &|_| true);
        }
        assert_eq!(g.sizes(), (8, 1, 0));
        assert!(g.has(&piece(8, 5), floor));
        g.tick(&Hash256([1; 32]), floor, &|k| *k != key(8), false);
        assert!(!g.has(&piece(8, 5), floor));
        assert_eq!(g.waiting[&key(8)].worth.burn, 0);
        g.check_invariants().unwrap();
    }

    /// Third review, Low 1: refusals that don't come from a tick's own
    /// check (a gathered repeat, a key not live) count nothing, and leave
    /// a held piece where it is.
    #[test]
    fn only_a_ticks_own_check_counts_a_refusal() {
        let floor = Some(0);
        let live = |_: &FfgKey| true;
        let mut g = EvidenceGatherer::default();
        g.admit(piece(1, 5), each(&piece(1, 5), 5), floor, &live);
        g.tick(&Hash256([1; 32]), floor, &|_| false, false);
        for _ in 0..3 {
            g.admit(piece(1, 5), Verdict::NotLive, floor, &live);
            g.admit(piece(1, 5), Verdict::Refused, floor, &live);
        }
        assert_eq!(g.sizes(), (1, 0, 0), "still dormant in its place");
        assert_eq!(g.main[&key(1)].refusals, 0);
        g.check_invariants().unwrap();
        // Fourth review, Low A: a template's refusal doesn't count, and a
        // tick's pick counts one refusal, not one per repeat.
        let mut h = EvidenceGatherer::default();
        h.admit(piece(1, 5), each(&piece(1, 5), 5), floor, &live);
        h.refuse(Hash256([1; 32]), &[piece(1, 5)]);
        h.admit(piece(1, 5), Verdict::Refused, floor, &live);
        assert_eq!(h.main[&key(1)].refusals, 0, "a template's refusal");
        let picked = h.tick(&Hash256([2; 32]), floor, &live, false);
        assert_eq!(picked.len(), 1);
        for _ in 0..3 {
            h.admit(piece(1, 5), Verdict::Refused, floor, &live);
        }
        assert_eq!(h.sizes(), (1, 0, 0), "one refusal: still in its place");
        assert_eq!(h.main[&key(1)].refusals, 1);
        h.check_invariants().unwrap();
    }

    /// Third review, Low 2: a real check of a waiting piece sets its worth,
    /// even lower.
    #[test]
    fn a_recheck_sets_a_waiting_pieces_worth() {
        let floor = Some(0);
        let live = |_: &FfgKey| true;
        let mut g = EvidenceGatherer::with_caps(small());
        for n in 0..9 {
            g.admit(piece(n, 5), each(&piece(n, 5), 10), floor, &live);
        }
        assert_eq!(g.waiting[&key(8)].worth.burn, 10);
        g.admit(piece(8, 5), each(&piece(8, 5), 4), floor, &live);
        assert_eq!(g.waiting[&key(8)].worth.burn, 4);
        g.check_invariants().unwrap();
    }

    /// Third review, Low 3: a worse piece for a key doesn't throw away its
    /// better waiting one.
    #[test]
    fn a_worse_piece_keeps_the_better_waiting_one() {
        let floor = Some(0);
        let live = |_: &FfgKey| true;
        let mut g = EvidenceGatherer::with_caps(small());
        for n in 0..8 {
            g.admit(piece(n, 5), each(&piece(n, 5), 10), floor, &live);
        }
        g.admit(piece(8, 9), each(&piece(8, 9), 9), floor, &live);
        assert_eq!(g.sizes(), (8, 1, 0));
        // Key 0 burned: its place is dormant, and room opens.
        g.tick(&Hash256([1; 32]), floor, &|k| *k != key(0), false);
        g.admit(piece(8, 6), each(&piece(8, 6), 5), floor, &live);
        // The piece just checked takes the place; the older one, whose
        // worth is from an earlier check, is kept as a spare (fourth
        // review, Low B).
        assert!(g.keeps(&key(8), &piece(8, 6)));
        assert_eq!(g.spare.get(&key(8)), Some(&piece(8, 9)));
        g.check_invariants().unwrap();
    }

    /// Second review, Low 3: an unchecked repeat never lowers a checked
    /// waiting piece's worth.
    #[test]
    fn an_unchecked_repeat_keeps_a_check() {
        let floor = Some(0);
        let live = |_: &FfgKey| true;
        let mut g = EvidenceGatherer::with_caps(small());
        for n in 0..9 {
            g.admit(piece(n, 5), each(&piece(n, 5), 10), floor, &live);
        }
        g.admit(piece(8, 5), Verdict::Unknown, floor, &live);
        assert_eq!(g.waiting[&key(8)].worth.burn, 10);
    }

    mod property {
        use super::*;
        use proptest::prelude::*;

        #[derive(Debug, Clone)]
        enum Op {
            Vote {
                keys: Vec<u8>,
                source: u64,
                target: u64,
                hash: u8,
            },
            Admit {
                n: u8,
                target: u64,
                verdict: u8,
                burn: u64,
            },
            Tick {
                tip: u8,
                dead: u8,
            },
            Refuse {
                tip: u8,
                take: u8,
            },
            Floor(Option<u64>),
        }

        fn op() -> impl Strategy<Value = Op> {
            prop_oneof![
                (
                    prop::collection::vec(0u8..12, 1..4),
                    0u64..6,
                    0u64..12,
                    0u8..3
                )
                    .prop_map(|(mut keys, source, target, hash)| {
                        keys.sort_unstable();
                        keys.dedup();
                        Op::Vote {
                            keys,
                            source,
                            target,
                            hash,
                        }
                    }),
                (0u8..32, 0u64..12, 0u8..3, 0u64..4).prop_map(|(n, target, verdict, burn)| {
                    Op::Admit {
                        n,
                        target,
                        verdict,
                        burn,
                    }
                }),
                (0u8..4, 0u8..32).prop_map(|(tip, dead)| Op::Tick { tip, dead }),
                (0u8..4, 0u8..8).prop_map(|(tip, take)| Op::Refuse { tip, take }),
                prop::option::of(0u64..8).prop_map(Op::Floor),
            ]
        }

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(512))]

            /// Any sequence of hostile operations, with small caps so they
            /// are reached, keeps the bookkeeping sound, offers only checked
            /// pieces that count, each once, and keeps a checked piece
            /// while either store has room or holds one worth less.
            #[test]
            fn the_stores_stay_sound(ops in prop::collection::vec(op(), 1..200)) {
                let mut g = EvidenceGatherer::with_caps(small());
                let mut floor = Some(0);
                let mut dead: u8 = u8::MAX;
                for op in ops {
                    let live = |k: &FfgKey| k[0] != dead && k[3] != dead;
                    match op {
                        Op::Vote { keys, source, target, hash } => {
                            take(&mut g, vote(&keys, source.min(target), target, hash), floor, &live);
                        }
                        Op::Admit { n, target, verdict, burn } => {
                            let p = piece(u32::from(n), target);
                            let k = key(u32::from(n));
                            let verdict = match verdict {
                                0 => each(&p, burn),
                                1 => Verdict::Refused,
                                _ => Verdict::Unknown,
                            };
                            let worth = Worth { burn, earlier: target };
                            let room = g.main.len() < g.caps.main
                                || g.waiting.len() < g.caps.waiting
                                || g.main_rank.first().is_some_and(|(w, _)| *w < worth)
                                || g.waiting_rank.first().is_some_and(|(w, _)| *w < worth);
                            let held_better = g.main.get(&k).or_else(|| g.waiting.get(&k))
                                .is_some_and(|s| s.worth >= worth);
                            let burns = matches!(verdict, Verdict::Burns(_));
                            g.admit(p.clone(), verdict, floor, &live);
                            if burns && burn > 0 && room && !held_better {
                                prop_assert!(g.keeps(&k, &p), "a checked piece dropped with room");
                            }
                        }
                        Op::Tick { tip, dead: d } => {
                            dead = d;
                            let live = |k: &FfgKey| k[0] != dead && k[3] != dead;
                            let picked = g.tick(&Hash256([tip; 32]), floor, &live, false);
                            prop_assert!(picked.len() <= VERIFY_PER_TIP);
                            for p in picked {
                                prop_assert!(counts(&p, floor));
                                let v = each(&p, 1);
                                g.admit(p, v, floor, &live);
                            }
                        }
                        Op::Refuse { tip, take: t } => {
                            let offered = g.pending(&|_| false, floor, usize::from(t));
                            prop_assert!(offered.len() <= usize::from(t));
                            g.refuse(Hash256([tip; 32]), &offered);
                            for p in &offered {
                                prop_assert!(!g.pending(&|_| false, floor, usize::MAX).contains(p));
                            }
                        }
                        Op::Floor(f) => floor = f,
                    }
                    g.check_invariants().map_err(TestCaseError::fail)?;
                    let offered = g.pending(&|_| false, floor, usize::MAX);
                    for (i, p) in offered.iter().enumerate() {
                        prop_assert!(counts(p, floor));
                        prop_assert!(!offered[..i].contains(p));
                    }
                }
            }
        }
    }
}
