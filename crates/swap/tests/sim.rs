//! A small two-chain world for the swap state machine: one tick is a
//! minute; the first chain (KSTD-like) makes a block every tick and is
//! final 45 blocks after a lock; the second (BTC-like) makes a block every
//! 10 ticks and counts a lock settled at 3 confirmations. Spends are mined
//! at the next block of their chain; when two conflict, the counterparty's
//! wins (the worst case for us).
//!
//! **Pinning** (`docs/design/htlc-pinning.md`): a hostile maker can hold a
//! claim of the taker's lock unmined in mempools, where it blocks the
//! taker's refund, and release it later. A taker with the mempool watch
//! (ADR 0117 mempool watch) reads the secret from it [`WATCH_DELAY`] ticks after it
//! appears; one without learns it only once mined.

use keystead_swap::{next, Action, Lock, Margins, Outcome, Role, Seen, SpentBy, View};
use proptest::prelude::*;

const T_FIRST: u64 = 1_440; // first chain blocks
const T_SECOND: u64 = 72; // second chain blocks
const FINALITY: u64 = 45; // first chain blocks
const CONFIRMATIONS: u64 = 3; // second chain blocks
const MARGINS: Margins = Margins {
    taker_min_remaining: 1_080,
    maker_claim_margin: 18,
    taker_gives_up_at: 120,
};
const TICKS: u64 = 3_600;
/// Ticks between a claim reaching mempools and the watch reading it: the
/// poll interval, a minute or so.
const WATCH_DELAY: u64 = 2;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Who {
    Us,
    Them,
}

#[derive(Clone, Default, Debug)]
struct Coin {
    created: Option<u64>,
    lock_pending: bool,
    as_agreed: bool,
    spent: Option<(SpentBy, Who)>,
    /// Pending spends, in the order sent: (way, by whom).
    pending: Vec<(SpentBy, Who)>,
}

#[derive(Default, Debug)]
struct World {
    tick: u64,
    first: Coin,
    second: Coin,
    /// The secret is in a broadcast claim of the second lock (mempool or
    /// chain): a hostile taker reads it at once.
    secret_broadcast: bool,
    /// A hostile maker's claim of the second lock, held unmined since this
    /// tick: no refund of the second lock can replace it.
    pinned_since: Option<u64>,
    /// Our taker wallet watches mempools for spends of its lock.
    watch: bool,
}

impl World {
    fn first_height(&self) -> u64 {
        self.tick
    }
    fn second_height(&self) -> u64 {
        self.tick / 10
    }
    fn coin(&mut self, first: bool) -> &mut Coin {
        if first {
            &mut self.first
        } else {
            &mut self.second
        }
    }
    fn height(&self, first: bool) -> u64 {
        if first {
            self.first_height()
        } else {
            self.second_height()
        }
    }
    fn refund_at(&self, first: bool) -> Option<u64> {
        let c = if first { &self.first } else { &self.second };
        c.created
            .map(|h| h + if first { T_FIRST } else { T_SECOND })
    }

    /// Consensus: may `who` broadcast this spend now?
    fn can_spend(&self, first: bool, way: SpentBy, knows_secret: bool) -> bool {
        let c = if first { &self.first } else { &self.second };
        if c.created.is_none() || c.spent.is_some() {
            return false;
        }
        match way {
            SpentBy::Claim => knows_secret,
            // A spend is checked against the block it will be mined in,
            // the next one: a refund goes out a block before its height.
            SpentBy::Refund => self
                .refund_at(first)
                .is_some_and(|r| self.height(first) + 1 >= r),
        }
    }

    fn send_spend(&mut self, first: bool, way: SpentBy, who: Who) {
        if !first && way == SpentBy::Claim {
            self.secret_broadcast = true;
        }
        self.coin(first).pending.push((way, who));
    }

    /// One tick: mine the first chain, and the second every 10 ticks.
    fn advance(&mut self) {
        self.tick += 1;
        let heights = [(true, self.first_height()), (false, self.second_height())];
        let mined_second = self.tick.is_multiple_of(10);
        for (first, height) in heights {
            if !first && !mined_second {
                continue;
            }
            // A pinned claim keeps our refund out of every block.
            let pinned = !first && self.pinned_since.is_some();
            let c = self.coin(first);
            if c.lock_pending {
                c.lock_pending = false;
                c.created = Some(height);
            }
            let mut stuck = Vec::new();
            if pinned {
                let (ours, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut c.pending)
                    .into_iter()
                    .partition(|(way, who)| *way == SpentBy::Refund && *who == Who::Us);
                stuck = ours;
                c.pending = rest;
            }
            if c.spent.is_none() && !c.pending.is_empty() {
                // Theirs before ours.
                let mut pending = std::mem::take(&mut c.pending);
                pending.sort_by_key(|(_, who)| *who == Who::Us);
                c.spent = Some(pending[0]);
            }
            c.pending.clear();
            if c.spent.is_none() {
                c.pending = stuck;
            }
        }
    }
}

/// What a wallet in `role` sees.
fn view_of(world: &World, role: Role, me: Who) -> View {
    let lock = |first: bool| {
        let c = if first { &world.first } else { &world.second };
        let mine = (role == Role::Maker) == first;
        match c.created {
            Some(created) => {
                let settled = if first {
                    world.first_height() >= created + FINALITY
                } else {
                    world.second_height() + 1 >= created + CONFIRMATIONS
                };
                Lock::Seen(Seen {
                    as_agreed: c.as_agreed,
                    settled,
                    refund_at: world.refund_at(first).unwrap(),
                    spent: c.spent.map(|(way, _)| way),
                })
            }
            None if mine && c.lock_pending => Lock::Sent,
            None => Lock::NotSent,
        }
    };
    let secret_known = match role {
        Role::Maker => true,
        // An honest taker reads the secret from the maker's mined claim,
        // and with the watch from one waiting in mempools.
        Role::Taker => {
            let mined = matches!(world.second.spent, Some((SpentBy::Claim, _)));
            let in_mempool = world.second.pending.contains(&(SpentBy::Claim, Who::Them))
                || world
                    .pinned_since
                    .is_some_and(|t| world.tick >= t + WATCH_DELAY);
            mined || (world.watch && in_mempool)
        }
    };
    let spend_pending = world
        .first
        .pending
        .iter()
        .chain(&world.second.pending)
        .any(|(_, who)| *who == me);
    let claim_pending = world
        .first
        .pending
        .iter()
        .chain(&world.second.pending)
        .any(|p| *p == (SpentBy::Claim, me));
    View {
        first: lock(true),
        second: lock(false),
        first_height: world.first_height(),
        second_height: world.second_height(),
        secret_known,
        spend_pending,
        claim_pending,
    }
}

/// Carries out a wallet's action. Panics if an honest wallet asks for
/// something consensus would refuse: that would be a bug in `next`.
fn act(world: &mut World, role: Role, me: Who, action: Action) {
    let knows = view_of(world, role, me).secret_known;
    let spend = |world: &mut World, first: bool, way: SpentBy| {
        assert!(
            world.can_spend(first, way, knows),
            "{role:?} asked for an invalid {way:?} of the {} lock at tick {}",
            if first { "first" } else { "second" },
            world.tick
        );
        world.send_spend(first, way, me);
    };
    match action {
        Action::LockFirst => {
            world.first.lock_pending = true;
            world.first.as_agreed = true;
        }
        Action::LockSecond => {
            world.second.lock_pending = true;
            world.second.as_agreed = true;
        }
        Action::ClaimSecond => spend(world, false, SpentBy::Claim),
        Action::ClaimFirst => spend(world, true, SpentBy::Claim),
        Action::RefundFirst => spend(world, true, SpentBy::Refund),
        Action::RefundSecond => spend(world, false, SpentBy::Refund),
        Action::Wait | Action::Done(_) => {}
    }
}

/// What the hostile counterparty tries each tick (if consensus allows).
#[derive(Clone, Copy, Debug)]
enum Move {
    Nothing,
    LockAsAgreed,
    LockOther,
    Claim,
    Refund,
    /// The maker pins a claim of our lock (see the module notes).
    Pin,
    /// The maker lets its pinned claim be mined.
    Release,
}

fn hostile_move(world: &mut World, their_role: Role, mv: Move) {
    let theirs_is_first = their_role == Role::Maker;
    let theirs = world.coin(theirs_is_first);
    match mv {
        Move::LockAsAgreed | Move::LockOther
            if theirs.created.is_none() && !theirs.lock_pending =>
        {
            theirs.lock_pending = true;
            theirs.as_agreed = matches!(mv, Move::LockAsAgreed);
        }
        Move::Claim => {
            // They claim our lock: the maker always knows the secret, a
            // hostile taker as soon as it is broadcast.
            let knows = their_role == Role::Maker || world.secret_broadcast;
            if world.can_spend(!theirs_is_first, SpentBy::Claim, knows) {
                world.send_spend(!theirs_is_first, SpentBy::Claim, Who::Them);
            }
        }
        Move::Refund if world.can_spend(theirs_is_first, SpentBy::Refund, false) => {
            world.send_spend(theirs_is_first, SpentBy::Refund, Who::Them);
        }
        Move::Pin
            if their_role == Role::Maker
                && world.pinned_since.is_none()
                && world.can_spend(false, SpentBy::Claim, true) =>
        {
            world.secret_broadcast = true;
            world.pinned_since = Some(world.tick);
        }
        Move::Release if world.pinned_since.take().is_some() => {
            world.second.pending.push((SpentBy::Claim, Who::Them));
        }
        _ => {}
    }
}

/// Runs our wallet against a hostile counterparty. `moves[t]` is theirs at
/// tick t; we are offline in `[start, start + len)` for each gap.
fn run(role: Role, moves: &[Move], gaps: &[(u64, u64)]) -> (Outcome, World) {
    run_for(role, moves, gaps, TICKS, &MARGINS)
}

/// As [`run_for`], with the mempool watch on or off.
fn run_watching(
    role: Role,
    moves: &[Move],
    gaps: &[(u64, u64)],
    ticks: u64,
    margins: &Margins,
    watch: bool,
) -> (Outcome, World) {
    run_in(
        World {
            watch,
            ..World::default()
        },
        role,
        moves,
        gaps,
        ticks,
        margins,
    )
}

/// As [`run`], over `ticks` and with `margins`; the last 300 ticks always
/// online, so it finishes.
fn run_for(
    role: Role,
    moves: &[Move],
    gaps: &[(u64, u64)],
    ticks: u64,
    margins: &Margins,
) -> (Outcome, World) {
    run_watching(role, moves, gaps, ticks, margins, true)
}

fn run_in(
    mut world: World,
    role: Role,
    moves: &[Move],
    gaps: &[(u64, u64)],
    ticks: u64,
    margins: &Margins,
) -> (Outcome, World) {
    let their_role = match role {
        Role::Maker => Role::Taker,
        Role::Taker => Role::Maker,
    };
    let mut outcome = None;
    for t in 0..ticks {
        let online = t >= ticks - 300 || !gaps.iter().any(|(s, l)| t >= *s && t < s + l);
        if online && outcome.is_none() {
            match next(role, margins, &view_of(&world, role, Who::Us)) {
                Action::Done(o) => outcome = Some(o),
                action => act(&mut world, role, Who::Us, action),
            }
        }
        hostile_move(&mut world, their_role, moves[(t as usize) % moves.len()]);
        world.advance();
    }
    let outcome = outcome.unwrap_or_else(|| panic!("never finished: {world:?}"));
    (outcome, world)
}

/// Our own ledger, read from the chains, whatever `next` said.
fn really_lost(role: Role, world: &World) -> bool {
    let (ours, theirs) = match role {
        Role::Maker => (&world.first, &world.second),
        Role::Taker => (&world.second, &world.first),
    };
    let ours_taken = matches!(ours.spent, Some((SpentBy::Claim, Who::Them)));
    let got_theirs = matches!(theirs.spent, Some((SpentBy::Claim, Who::Us)));
    ours_taken && !got_theirs
}

#[test]
fn two_honest_wallets_swap() {
    let mut world = World::default();
    let mut done = [None, None];
    for _ in 0..TICKS {
        for (i, (role, who)) in [(Role::Maker, Who::Us), (Role::Taker, Who::Them)]
            .into_iter()
            .enumerate()
        {
            if done[i].is_none() {
                match next(role, &MARGINS, &view_of(&world, role, who)) {
                    Action::Done(o) => done[i] = Some(o),
                    action => act(&mut world, role, who, action),
                }
            }
        }
        world.advance();
    }
    assert_eq!(done, [Some(Outcome::Swapped), Some(Outcome::Swapped)]);
}

#[test]
fn a_silent_counterparty_leaves_us_refunded_or_untouched() {
    let (maker, _) = run(Role::Maker, &[Move::Nothing], &[]);
    assert_eq!(maker, Outcome::Refunded);
    let (taker, _) = run(Role::Taker, &[Move::Nothing], &[]);
    assert_eq!(taker, Outcome::NothingLocked);
}

#[test]
fn a_maker_who_locks_and_never_claims_leaves_the_taker_refunded() {
    let mut moves = vec![Move::LockAsAgreed];
    moves.extend(std::iter::repeat_n(Move::Nothing, 10_000));
    let (taker, world) = run(Role::Taker, &moves, &[]);
    assert_eq!(taker, Outcome::Refunded);
    assert!(!really_lost(Role::Taker, &world));
}

/// Offline too long is the one way to lose (`atomic-swaps.md` §1): a taker
/// away from the moment the secret is out until past the maker's refund.
#[test]
fn a_taker_offline_past_the_maker_s_refund_can_lose() {
    // The maker locks, waits for our lock, claims at once, and refunds the
    // first lock the moment it may.
    let moves: Vec<Move> = (0..TICKS)
        .map(|t| match t {
            0 => Move::LockAsAgreed,
            _ if t % 2 == 0 => Move::Claim,
            _ => Move::Refund,
        })
        .collect();
    // The first lock is mined at tick 1 and final at 46, when we lock;
    // then we're away until long after the maker's refund (tick 1,441).
    let (outcome, world) = run(Role::Taker, &moves, &[(48, 2_000)]);
    assert_eq!(outcome, Outcome::Lost);
    assert!(really_lost(Role::Taker, &world));
}

/// The race the claim margin exists for: the maker, back just before the
/// taker's refund opens, claims; the taker's refund wins the block, and the
/// secret, now public, claims the maker's lock. With the margin the maker
/// doesn't claim that late and refunds instead.
#[test]
fn the_claim_margin_keeps_a_late_maker_out_of_the_refund_race() {
    // A greedy taker: locks at once, then refunds and claims whenever it
    // may. Its lock is mined at tick 10 (second chain height 1), so its
    // refund opens at height 73 (tick 730) and may be sent from tick 720.
    let moves = [Move::LockAsAgreed, Move::Refund, Move::Claim];
    // We lock at tick 0, then are away until tick 725 (height 72).
    let gaps = [(2, 723)];
    let (outcome, world) = run_for(Role::Maker, &moves, &gaps, TICKS, &MARGINS);
    assert_eq!(outcome, Outcome::Refunded);
    assert!(!really_lost(Role::Maker, &world));
    let no_margin = Margins {
        maker_claim_margin: 0,
        ..MARGINS
    };
    let (outcome, world) = run_for(Role::Maker, &moves, &gaps, TICKS, &no_margin);
    assert_eq!(outcome, Outcome::Lost);
    assert!(really_lost(Role::Maker, &world));
}

/// HTLC pinning (S-1, ADR 0117 mempool watch): the maker locks, pins a claim of our
/// lock as soon as it is settled, refunds its own lock the moment it may,
/// then releases the claim. Without the mempool watch the taker learns the
/// secret too late and loses; with it, the taker claims the first lock
/// long before the maker's refund opens.
#[test]
fn the_mempool_watch_beats_a_pinned_claim() {
    let moves: Vec<Move> = (0..TICKS)
        .map(|t| match t {
            0 => Move::LockAsAgreed,
            _ if t % 3 == 0 => Move::Pin,
            _ if t % 3 == 1 => Move::Refund,
            _ => Move::Release,
        })
        .collect();
    // Release only after the maker's refund was mined: keep the pin until
    // then.
    let hold_pin = |world: &World| world.first.spent.is_none();
    let attack = |watch: bool| {
        let mut world = World {
            watch,
            ..World::default()
        };
        let mut outcome = None;
        for t in 0..TICKS {
            if outcome.is_none() {
                match next(
                    Role::Taker,
                    &MARGINS,
                    &view_of(&world, Role::Taker, Who::Us),
                ) {
                    Action::Done(o) => outcome = Some(o),
                    action => act(&mut world, Role::Taker, Who::Us, action),
                }
            }
            let mv = moves[t as usize];
            if !(matches!(mv, Move::Release) && hold_pin(&world)) {
                hostile_move(&mut world, Role::Maker, mv);
            }
            world.advance();
        }
        (outcome, world)
    };
    let (outcome, world) = attack(false);
    assert!(really_lost(Role::Taker, &world), "{world:?}");
    assert_eq!(outcome, Some(Outcome::Lost));
    let (outcome, world) = attack(true);
    assert_eq!(outcome, Some(Outcome::Swapped), "{world:?}");
    assert!(!really_lost(Role::Taker, &world));
    // The claim was seen while still pinned, well before the maker's
    // refund could open.
    assert!(matches!(world.first.spent, Some((SpentBy::Claim, Who::Us))));
}

/// Review F-1: the maker pins its claim exactly as the taker's refund
/// opens, so the taker's refund goes out and sticks, pending, behind it.
/// The watch shows the secret a moment later; the taker must still claim
/// the first lock, though a refund of its own is pending.
#[test]
fn a_claim_pinned_at_our_refund_height_is_still_beaten() {
    let mut world = World {
        watch: true,
        ..World::default()
    };
    let mut outcome = None;
    for _ in 0..TICKS {
        if outcome.is_none() {
            match next(
                Role::Taker,
                &MARGINS,
                &view_of(&world, Role::Taker, Who::Us),
            ) {
                Action::Done(o) => outcome = Some(o),
                action => act(&mut world, Role::Taker, Who::Us, action),
            }
        }
        let refund_open = world
            .refund_at(false)
            .is_some_and(|r| world.second_height() + 1 >= r);
        let mv = if world.first.created.is_none() {
            Move::LockAsAgreed
        } else if world.pinned_since.is_none() && refund_open && !world.second.pending.is_empty() {
            // Our refund is out: pin now, behind it.
            Move::Pin
        } else if world.first.spent.is_some() {
            Move::Release
        } else {
            Move::Refund
        };
        hostile_move(&mut world, Role::Maker, mv);
        world.advance();
    }
    assert!(world.pinned_since.is_none() || world.first.spent.is_some());
    assert_eq!(outcome, Some(Outcome::Swapped), "{world:?}");
    assert!(!really_lost(Role::Taker, &world), "{world:?}");
}

fn moves() -> impl Strategy<Value = Vec<Move>> {
    prop::collection::vec(
        prop_oneof![
            6 => Just(Move::Nothing),
            2 => Just(Move::LockAsAgreed),
            1 => Just(Move::LockOther),
            2 => Just(Move::Claim),
            2 => Just(Move::Refund),
            1 => Just(Move::Pin),
            1 => Just(Move::Release),
        ],
        1..400,
    )
}

/// Offline gaps of up to two hours: well inside every margin.
fn gaps() -> impl Strategy<Value = Vec<(u64, u64)>> {
    prop::collection::vec((0..TICKS - 400, 1u64..120), 0..6)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(400))]

    /// Whatever the counterparty does, a wallet that is never away for
    /// more than two hours ends with the other coin, its own coin back, or
    /// nothing ever locked; and what it reports matches the chains.
    #[test]
    fn a_hostile_counterparty_never_takes_our_coin(
        maker in any::<bool>(),
        moves in moves(),
        gaps in gaps(),
    ) {
        let role = if maker { Role::Maker } else { Role::Taker };
        let (outcome, world) = run(role, &moves, &gaps);
        prop_assert_ne!(outcome, Outcome::Lost);
        prop_assert!(!really_lost(role, &world), "{:?}", world);
    }

    /// The maker's only way to lose is revealing the secret in a claim the
    /// taker's refund beats. The claim margin rules that out however long
    /// the maker was away: back late, it refunds instead.
    #[test]
    fn a_maker_never_loses_however_long_it_is_away(
        moves in moves(),
        gaps in prop::collection::vec((0..3_000u64, 1u64..2_500), 0..4),
    ) {
        // Room after the last gap for a late lock to reach its refund.
        let (outcome, world) = run_for(Role::Maker, &moves, &gaps, 9_000, &MARGINS);
        prop_assert_ne!(outcome, Outcome::Lost);
        prop_assert!(!really_lost(Role::Maker, &world), "{:?}", world);
    }
}
