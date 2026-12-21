#!/usr/bin/env python3
"""Simulations behind the voting-fix decisions (P5-2, docs/design/voting-fixes-options.md §6).

Analysis only: nothing here is consensus code, and nothing reads Keystead's
code. The rules are re-implemented from docs/spec/consensus.md (§4.6 voting
and absence, §5 LWMA-1) with mainnet parameters. Standard library only, and
deterministic (fixed seeds), so the published numbers can be reproduced:

    python tools/voting-sim/sim.py            # every part, a few minutes
    python tools/voting-sim/sim.py ramp       # one part: ramp, absence, grind, adaptive

Parts:
  ramp     Can a private branch's one full-work period (144 blocks) hold more
           work than the honest chain made while the attacker waited out the
           timed-out period? Exact integer LWMA-1.
  absence  How much honest stake one timed-out period removes (today's rule)
           and what the attacker then holds of the next snapshot, today and
           with option 1B's cap. Drawing without replacement, by weight.
  grind    With a share s of the snapshot and no honest votes, what hashrate
           does an attacker need to make on-time blocks that each carry 3
           of its own votes, by grinding block hashes and fixed gap patterns?
  adaptive The same, choosing each gap after seeing the draw (stronger).
"""

import bisect
import math
import random
import sys

# ---- Parameters (consensus.md §8, mainnet) --------------------------------

T = 60  # target spacing, seconds
N = 60  # LWMA window
VOTER_PERIOD = 144
COMMITTEE = 5
VOTES_REQUIRED = 3
VOTE_STEP = 30
VOTE_TIMEOUT = 3_600
MIN_STAKE = 10 * 10**8  # base units
MIN_VOTING_STAKES = 16
POW_LIMIT_BITS = 0x1D00FFFF

# ---- Compact targets and LWMA-1 (§5) ---------------------------------------


def target_from_bits(bits):
    exp, mant = bits >> 24, bits & 0x007FFFFF
    return mant >> (8 * (3 - exp)) if exp <= 3 else mant << (8 * (exp - 3))


def bits_from_target(target):
    """Bitcoin's compact encoding; truncates to 3 significant bytes."""
    size = (target.bit_length() + 7) // 8
    if size <= 3:
        mant = target << (8 * (3 - size))
    else:
        mant = target >> (8 * (size - 3))
    if mant & 0x00800000:
        mant >>= 8
        size += 1
    return (size << 24) | mant


POW_LIMIT = target_from_bits(POW_LIMIT_BITS)


def work(target):
    """Expected hashes for a target, as Bitcoin counts chain work."""
    return (1 << 256) // (target + 1)


def lwma_next(times, targets):
    """Next target from the last n+1 ancestors' times and targets (§5).

    `times` and `targets` hold B_0 .. B_n, oldest first, ending at the parent.
    """
    n = len(times) - 1
    prev, l_sum, s_sum = times[0], 0, 0
    for i in range(1, n + 1):
        t = max(times[i], prev + 1)
        l_sum += min(t - prev, 6 * T) * i
        prev = t
        s_sum += targets[i]
    nxt = s_sum * l_sum // (n * T * n * (n + 1) // 2)
    nxt = min(max(nxt, 1), POW_LIMIT)
    return target_from_bits(bits_from_target(nxt))


class Branch:
    """A chain's timestamps and targets, enough to run LWMA forward."""

    def __init__(self, target, spacing=T):
        # A steady honest history: N+1 blocks at the target spacing.
        self.times = [i * spacing for i in range(N + 1)]
        self.targets = [target] * (N + 1)

    def next_target(self):
        return lwma_next(self.times[-(N + 1):], self.targets[-(N + 1):])

    def add(self, gap):
        """Adds a block `gap` seconds after the tip; returns its work."""
        tgt = self.next_target()
        self.times.append(self.times[-1] + gap)
        self.targets.append(tgt)
        return work(tgt)


# ---- Part 1: the LWMA ramp -------------------------------------------------


def ramp():
    print("== ramp: one full-work period against the honest chain ==")
    print(
        "The attacker forks at a period's first block, stamps a whole period\n"
        "of blocks 3,600 s apart (no votes, no work; under header v4's timing\n"
        "two periods), then makes the next period's 144 blocks with full work,\n"
        "stamped 1 s apart (the steepest LWMA allows; greedy is optimal since\n"
        "the next target only grows with each solve time and earlier target).\n"
    )
    print(
        f"{'honest target':>16} {'timed-out':>9} {'P1 start/honest':>16} "
        f"{'blocks to match':>16} {'max work in 144 / honest':>26}"
    )
    for shift in (0, 2, 4, 6, 8, 16, 32):
        honest_target = POW_LIMIT >> shift
        w_h = work(honest_target)
        for timed_out_periods in (1, 2):
            b = Branch(honest_target)
            for _ in range(timed_out_periods * VOTER_PERIOD):
                b.add(VOTE_TIMEOUT)
            start_ratio = work(b.next_target()) / w_h
            # Honest work made while the attacker's timestamps advanced.
            honest = (timed_out_periods * VOTER_PERIOD * VOTE_TIMEOUT // T) * w_h
            total, match = 0, None
            for i in range(1, VOTER_PERIOD + 1):
                total += b.add(1)
                if match is None and total > honest:
                    match = i
            print(
                f"{'limit >> ' + str(shift):>16} {timed_out_periods:>9} "
                f"{start_ratio:>16.3g} {str(match or '-'):>16} "
                f"{total / honest:>26.3g}"
            )
    print(
        "\nReading: if 'max work' is above 1, 144 blocks can hold the honest\n"
        "chain's work, so the attack is limited only by hashrate (the attacker\n"
        "hashes the full-work period while the timed-out one is published).\n"
    )


# ---- Stake distributions ---------------------------------------------------


def equal_stakes(count, each=100 * 10**8):
    return [each] * count


def heavy_tail_stakes(count, rng):
    """Pareto-like amounts (alpha 1.2), at least the 10 KSTD minimum.

    A guess at an early chain: a few large holders, many near the minimum.
    """
    return [int(MIN_STAKE * rng.paretovariate(1.2)) for _ in range(count)]


class Snapshot:
    """Stakes in outpoint order (index order here) with a weighted draw."""

    def __init__(self, amounts):
        self.amounts = amounts
        self.cum = []
        acc = 0
        for a in amounts:
            acc += a
            self.cum.append(acc)
        self.total = acc

    def draw(self, rng, k, stop=None):
        """Up to `k` distinct stakes by weight, without replacement.

        Rejection sampling: draw by weight, skip repeats. Same distribution as
        removing each drawn stake (§4.6), without rebuilding the sums. `stop`
        ends the draw early when it returns true for the ranks so far.
        """
        k = min(k, len(self.amounts))
        seen, ranks = set(), []
        while len(ranks) < k:
            i = bisect.bisect_right(self.cum, rng.randrange(self.total))
            if i in seen:
                continue
            seen.add(i)
            ranks.append(i)
            if stop and stop(ranks):
                break
        return ranks


# ---- Part 2: absence -------------------------------------------------------


def absence_once(honest, attacker_share, rng, caps):
    """One timed-out period on a private branch; returns per-rule results.

    The attacker holds `attacker_share` of the snapshot in 100 equal stakes,
    never absent (it carries its own votes). Every block times out, so every
    honest committee member is absent (one timed-out seat is enough).
    """
    honest_total = sum(honest)
    attacker_total = honest_total * attacker_share / (1 - attacker_share)
    attacker = [max(MIN_STAKE, int(attacker_total / 100))] * 100 if attacker_share else []
    snap = Snapshot(honest + attacker)
    seats = [0] * len(honest)
    for _ in range(VOTER_PERIOD):
        for i in snap.draw(rng, COMMITTEE):
            if i < len(honest):
                seats[i] += 1
    absent = [i for i in range(len(honest)) if seats[i] > 0]
    results = {}
    a_weight = sum(attacker)
    for cap in caps:
        if cap is None:
            out = absent
        else:
            # Option 1B as ADR 0054 pins it: most timed-out seats first (all
            # seats are timed out here), then outpoint order. A stake is left
            # out only if the weight left out stays at most `cap` of the
            # eligible total and at least MIN_VOTING_STAKES stay in;
            # otherwise it stays and the walk goes on to the next.
            order = sorted(absent, key=lambda i: (-seats[i], i))
            out, left = [], 0
            for i in order:
                if (left + honest[i]) * cap[1] > snap.total * cap[0]:
                    continue
                if len(snap.amounts) - len(out) - 1 < MIN_VOTING_STAKES:
                    break
                out.append(i)
                left += honest[i]
        removed = set(out)
        kept = [honest[i] for i in range(len(honest)) if i not in removed]
        kept_weight = sum(kept)
        results[cap] = (len(kept), a_weight / (a_weight + kept_weight) if a_weight + kept_weight else 0)
    return results


def absence():
    print("== absence: one timed-out period on a private branch ==")
    rng = random.Random(53)
    caps = [None, (1, 3), (1, 4)]
    names = {None: "today", (1, 3): "1B cap 1/3", (1, 4): "1B cap 1/4"}
    trials = 40
    print("Variant A (no attacker stake): honest stakes left; < 16 switches voting off.")
    print(f"{'distribution':>22} {'approx e^-720w':>15} " + " ".join(f"{names[c]:>12}" for c in caps))
    shapes = [(f"equal x{n}", lambda r, n=n: equal_stakes(n), n) for n in (100, 200, 250, 300, 1000)]
    shapes += [(f"heavy tail x{n}", lambda r, n=n: heavy_tail_stakes(n, r), n) for n in (200, 1000, 5000)]
    for name, make, n in shapes:
        left = {c: [] for c in caps}
        off = {c: 0 for c in caps}
        for _ in range(trials):
            res = absence_once(make(rng), 0.0, rng, caps)
            for c in caps:
                left[c].append(res[c][0])
                off[c] += res[c][0] < 16
        approx = f"{n * math.exp(-720 / n):.1f}" if name.startswith("equal") else "-"
        cells = " ".join(
            f"{sum(left[c]) / trials:>7.1f} {100 * off[c] // trials:>3}%" for c in caps
        )
        print(f"{name:>22} {approx:>15} {cells}")
    print("  (each cell: mean honest stakes left, then % of trials with voting switched off)\n")

    print("Variant B: the attacker's share of the next snapshot.")
    print(f"{'distribution':>22} {'share':>6} " + " ".join(f"{names[c]:>12}" for c in caps))
    for name, make in [
        ("equal x200", lambda r: equal_stakes(200)),
        ("equal x1000", lambda r: equal_stakes(1000)),
        ("heavy tail x1000", lambda r: heavy_tail_stakes(1000, r)),
        ("heavy tail x5000", lambda r: heavy_tail_stakes(5000, r)),
    ]:
        for share in (0.05, 0.10, 0.20, 0.33):
            after = {c: 0.0 for c in caps}
            for _ in range(trials):
                res = absence_once(make(rng), share, rng, caps)
                for c in caps:
                    after[c] += res[c][1]
            cells = " ".join(f"{after[c] / trials:>12.2f}" for c in caps)
            print(f"{name:>22} {share:>6.2f} {cells}")
    print()


# ---- Part 3: grinding ------------------------------------------------------


def admissible(gap):
    """Ranks admissible for a block's votes, with option 2A's cap (§4.6)."""
    return COMMITTEE + min(gap, VOTE_TIMEOUT) // VOTE_STEP


def success_rate(honest, share, k, rng, trials):
    """P(at least 3 of the first k ranks are the attacker's), by Monte Carlo.

    The attacker holds `share` of the snapshot in many stakes at the minimum
    (best for it: drawing one barely lowers its remaining weight).
    """
    honest_total = sum(honest)
    count = max(1, int(honest_total * share / (1 - share) / MIN_STAKE))
    snap = Snapshot(honest + [MIN_STAKE] * count)
    h = len(honest)
    hits = 0
    for _ in range(trials):
        mine = 0

        def stop(ranks):
            nonlocal mine
            mine += ranks[-1] >= h
            return mine >= VOTES_REQUIRED

        snap.draw(rng, k, stop)
        hits += mine >= VOTES_REQUIRED
    return hits / trials


def pattern_efficiency(pattern, rate, cycles=40):
    """Counted work per hash for a repeating pattern of gaps.

    Each block costs work/p hashes in expectation (solved blocks whose draw
    fails are thrown away); returns sum(work)/sum(work/p) and the change in
    difficulty over the run (above 1 means the pattern keeps or raises it).
    """
    b = Branch(POW_LIMIT >> 32)
    start = work(b.next_target())
    counted = hashes = 0
    for _ in range(cycles):
        for g in pattern:
            w = b.add(g)
            p = rate[admissible(g)]
            if p == 0:
                return 0.0, 0.0
            counted += w
            hashes += w / p
    return counted / hashes, work(b.next_target()) / start


def grind():
    print("== grind: on-time blocks from the attacker's own stake ==")
    print(
        "No honest votes reach a private branch. Every on-time block must\n"
        "carry 3 attacker votes from its admissible ranks, so the attacker\n"
        "throws away solved blocks whose draw fails. Gaps choose the ranks\n"
        "(5 + gap/30) but also move LWMA: patterns must keep the difficulty\n"
        "(a falling one holds less work per block in real time).\n"
    )
    rng = random.Random(18)
    honest = heavy_tail_stakes(1000, rng)
    gaps = [1, 30, 60, 90, 120, 180, 240, 360, 600, 1200]
    # Patterns: a constant gap, or long gaps mixed with 1-second blocks,
    # with a clamped mean solve time of at most T (the difficulty holds).
    patterns = [[60]]
    for long_gap in gaps:
        for shorts in range(0, 8):
            pat = [long_gap] + [1] * shorts
            if sum(min(g, 6 * T) for g in pat) <= T * len(pat):
                patterns.append(pat)
    ks = sorted({admissible(g) for g in gaps})
    print(f"{'share':>6} {'p(k=7)':>8} {'best pattern':>22} {'efficiency':>10} {'hashrate needed':>16}")
    for share in (0.10, 0.15, 0.20, 0.22, 0.25, 0.33, 0.40, 0.50):
        rate = {k: success_rate(honest, share, k, rng, 4000) for k in ks}
        best = max(patterns, key=lambda pat: pattern_efficiency(pat, rate)[0])
        eff, _ = pattern_efficiency(best, rate)
        shown = "[" + ",".join(map(str, best[:3])) + (",..." if len(best) > 3 else "") + f"] x{len(best)}"
        need = f"{1 / eff:.1f}x honest" if eff else "never"
        print(f"{share:>6.2f} {rate[admissible(60)]:>8.3f} {shown:>22} {eff:>10.3f} {need:>16}")
    print(
        "\nReading: 'hashrate needed' is the attacker's hashrate as a multiple\n"
        "of the honest chain's, for its private branch to gain work as fast.\n"
        "Under option 1B a share s of one snapshot can become up to 1.5 s of\n"
        "the next after a timed-out period (read the 1.5 s row).\n"
    )


def third_rank(snap, h, rng, k):
    """0-based rank of the attacker's third stake in a draw, or None."""
    mine = 0
    found = None

    def stop(ranks):
        nonlocal mine, found
        if ranks[-1] >= h:
            mine += 1
            if mine == VOTES_REQUIRED:
                found = len(ranks) - 1
                return True
        return False

    snap.draw(rng, k, stop)
    return found


def adaptive(honest, share, rng, trials):
    """Best acceptance rate when the gap is chosen after seeing the draw.

    Block N's hash fixes the draw for the votes N+1 carries, and the miner
    of N+1 picks N+1's timestamp afterwards: the smallest gap admitting the
    attacker's third stake is max(1, 30 * (r3 - 4)). It keeps a solved N
    only if that gap is affordable. Holding the difficulty needs a mean
    clamped gap of at most T over kept blocks; the best set of outcomes is
    the cheapest gaps first, with the last one taken in part (a fractional
    knapsack). Returns (acceptance rate, mean clamped gap). A mean clamped
    gap of T is LWMA's fixed point (§5: next = average target x mean
    clamped solve time / T), so the difficulty holds on average.
    """
    honest_total = sum(honest)
    count = max(1, int(honest_total * share / (1 - share) / MIN_STAKE))
    snap = Snapshot(honest + [MIN_STAKE] * count)
    h = len(honest)
    k_max = admissible(VOTE_TIMEOUT - 1)  # on time: below the timeout
    gaps = []
    for _ in range(trials):
        r3 = third_rank(snap, h, rng, k_max)
        if r3 is not None:
            gaps.append(max(1, VOTE_STEP * (r3 - COMMITTEE + 1)))
    gaps.sort(key=lambda g: min(g, 6 * T))
    taken, budget = 0.0, 0.0
    for g in gaps:
        c = min(g, 6 * T)
        # Keep the mean clamped gap at most T: sum(c - T) <= 0.
        if budget + (c - T) <= 0:
            taken += 1
            budget += c - T
        else:
            part = -budget / (c - T)
            taken += part
            budget = 0.0
            break
    rate = taken / trials
    kept = gaps[: int(taken)]
    mean = sum(min(g, 6 * T) for g in kept) / len(kept) if kept else 0.0
    return rate, mean


def grind_adaptive():
    print("== grind, adaptive: the gap chosen after seeing the draw ==")
    rng = random.Random(18)
    honest = heavy_tail_stakes(1000, rng)
    print(f"{'share':>6} {'kept':>8} {'mean gap':>9} {'hashrate needed':>16}")
    for share in (0.10, 0.15, 0.20, 0.22, 0.25, 0.33, 0.40, 0.50):
        rate, mean = adaptive(honest, share, rng, 20000)
        need = f"{1 / rate:.1f}x honest" if rate else "never"
        print(f"{share:>6.2f} {rate:>8.3f} {mean:>9.1f} {need:>16}")
    print(
        "\nReading: as 'grind', but the attacker sees where its third stake\n"
        "lands before stamping the next block, so a lucky deep draw costs a\n"
        "longer gap instead of a thrown-away block. A mean clamped gap of\n"
        "60 s holds the difficulty (below 60 s raises it). The true optimum\n"
        "may be lower still (e.g. policies that let the difficulty fall and\n"
        "recover); treat these as upper bounds on the cost.\n"
    )


PARTS = {"ramp": ramp, "absence": absence, "grind": grind, "adaptive": grind_adaptive}

if __name__ == "__main__":
    for name in sys.argv[1:] or PARTS:
        PARTS[name]()
