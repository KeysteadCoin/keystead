#!/usr/bin/env python3
"""Cross-algorithm work rule simulations (P5-4a, docs/spec/multi-algo.md revision 3).

Analysis only: nothing here is consensus code, and nothing reads Keystead's
code. The rules are re-implemented from docs/spec/multi-algo.md (§6 work,
§7 per-algorithm LWMA, the cap and the escape) and consensus.md (§5 LWMA-1,
the median-time-past and future-time rules), with mainnet parameters.
Standard library only, deterministic (fixed seeds):

    python tools/multialgo-sim/sim.py             # every attack, every rule
    python tools/multialgo-sim/sim.py inactive    # one attack
    python tools/multialgo-sim/sim.py all 6 relative,rel-c1   # depth 6, some rules

What it asks, for each candidate work rule and each attack: can a private
branch built by an attacker without the honest miners' hashrate end up with
more work than the honest chain? Proof of stake is left out on purpose:
header-v4 already gives a zero-stake branch zero work; this is the second
line, for an attacker who also holds stake (or before stake exists).

Rules (block work = what fork choice adds for a block):
  raw      each block's own work, floor(2^256 / (target + 1)) (Bitcoin's rule,
           and today's single-algorithm rule); the baseline.
  rev2     multi-algo.md revision 2 §6: integer geometric mean of the ACTIVE
           algorithms' figures (latest target, clamped to 4x the median of
           the last 25, fading over 75 blocks after 25 idle).
  fixed4   revision 2's figures, but always over all four algorithms; an
           algorithm with no figure on the branch (never mined, or faded out)
           counts at its launch reference REF0 instead of dropping out.
  relative2  relative, but an algorithm not yet established (fewer than 51
           blocks) keeps REF0 in G and counts at most 1x.
  rel-c1   relative with the ratio clamped at 1x.
  rel-fade relative with references fading to the limit over 75 blocks after
           25 without a block of that algorithm.
  recommended  both (multi-algo.md revision 3 §6.1).
  relative each block counts G * min(W / R_a, 4), where R_a is the median of
           the last 101 own-algorithm figures, padded with the launch
           reference REF0_a while fewer exist, and G the geometric mean of
           the four R_a. A block counts its difficulty relative to its own
           algorithm's slow history, scaled to the branch's common level.

Attacks (A = attacker's private branch from the fork; honest chain mines on):
  inactive   A mines SHA-256 only, at m x the honest SHA-256 hashrate, using
             the cap escape while the cap is in force (review finding 1).
  dormant    the honest chain has no KawPow miners; A publishes one KawPow
             block at the limit onto the honest chain right after the fork,
             then mines every algorithm the honest chain mines at m x each.
             m below 1 means the drag on the honest chain pays (finding 2).
  weakest    A mines only the algorithm with the least honest hashrate, at
             m x: the cheapest hashrate to multiply in absolute terms.
  spike      §13's spike: A pushes SHA-256 to 10,000x for 25 blocks, then
             mines Scrypt and RandomX with 1% of the honest hashrate each.
  *+warp     the same with Verge-2018 timestamps: one algorithm A wants
             cheap is stamped 6 x 240 s after its previous block (as far as
             LWMA counts, but never past A's clock + 360 s, so the branch is
             publishable), every other block at median-time-past + 1, so the
             median stays low while that algorithm's LWMA sees long solve
             times. With one algorithm only, A warps that one.
  subsetN    A mines the N algorithms with the least honest hashrate, at m x
             each, and skips the rest (review of revision 3, finding 1).
  lane       A mines only an algorithm nobody mines honestly, at m x its
             launch reference rate (REF0 / 240 s).
  ref        (separate run) fixed4 and relative with the launch reference
             REF0 1,000 times too high, then too low.

Honest hashrate profiles (hashes per second; each algorithm targets 240 s):
  equal      the four algorithms equal;
  skewed     SHA-256 1e6, Scrypt 1e4, RandomX 1e2, KawPow 1 (merged-mined
             SHA-256 and Scrypt dwarf the others);
  nokawpow   skewed, with no KawPow miners at all;
  launch     only the built-in RandomX miner (no merged-mining pool, no GPU).

For each (rule, attack, profile) the table gives the smallest multiple m
(of the honest hashrate on the attacked algorithm) for which A overtakes in
at least half the runs within a day, or "-" if no tested m (up to 2^20)
does. For spike, it gives the share of runs where A overtakes, and the
largest work ratio A reached.
"""

import random
import sys

# ---- Parameters (multi-algo.md §7, §10; consensus.md §5) -------------------

ALGOS = 4  # 0 SHA-256d, 1 Scrypt, 2 RandomX, 3 KawPow
NAMES = ["SHA-256", "Scrypt", "RandomX", "KawPow"]
T_ALGO = 240  # each algorithm's target spacing
N = 60  # LWMA window per algorithm
MTP_WINDOW = 11
MAX_FUTURE = 360
CAP_WINDOW = 100
CAP_LIMIT = 40
CAP_ACTIVE_ALGOS = 3
CAP_ACTIVE_BLOCKS = 10
ESCAPE = 600
LIMIT_WORK = 16  # every algorithm's limit in work terms, below every profile's settled difficulty
LIMIT = (1 << 256) // LIMIT_WORK
HORIZON = 86_400
MAX_BLOCKS = 6_000  # per branch, a safety bound
REORG_DEPTH = 60  # honest blocks past the fork (about an hour) before A counts as overtaking
SEEDS = 3
MULTIPLES = [2 ** k for k in range(-1, 21)]


def work(target):
    return (1 << 256) // (target + 1)


def target_for_work(w):
    return min(max((1 << 256) // max(w, 1) - 1, 1), LIMIT)


def lwma_next(stamps, targets):
    """consensus.md §5's LWMA-1 over one algorithm's last n+1 blocks."""
    n = len(stamps) - 1
    prev, l_sum, s_sum = stamps[0], 0, 0
    for i in range(1, n + 1):
        t = max(stamps[i], prev + 1)
        l_sum += min(t - prev, 6 * T_ALGO) * i
        prev = t
        s_sum += targets[i]
    nxt = s_sum * l_sum // (n * T_ALGO * n * (n + 1) // 2)
    return min(max(nxt, 1), LIMIT)


def iroot(n, k):
    """The largest integer x with x^k <= n."""
    if n < 2:
        return n
    x = 1 << ((n.bit_length() + k - 1) // k)
    while True:
        y = ((k - 1) * x + n // x ** (k - 1)) // k
        if y >= x:
            break
        x = y
    while x ** k > n:
        x -= 1
    while (x + 1) ** k <= n:
        x += 1
    return x


def geo(values):
    """Integer geometric mean in id order, as multi-algo.md §6 rounds it."""
    k = len(values)
    if k == 1:
        return values[0]
    if k == 2:
        return iroot(values[0] * values[1], 2)
    if k == 3:
        return iroot(values[0] * values[1] * values[2], 3)
    return iroot(iroot(values[0] * values[1], 2) * iroot(values[2] * values[3], 2), 2)


def median_low(xs):
    s = sorted(xs)
    return s[(len(s) - 1) // 2]


# ---- A chain ----------------------------------------------------------------


class Chain:
    def __init__(self, ref0):
        self.ref0 = ref0  # launch reference per algorithm (work units)
        self.algo, self.stamp, self.target, self.counted = [], [], [], []
        self.by_algo = [[] for _ in range(ALGOS)]

    def copy(self):
        c = Chain(self.ref0)
        c.algo, c.stamp = list(self.algo), list(self.stamp)
        c.target, c.counted = list(self.target), list(self.counted)
        c.by_algo = [list(x) for x in self.by_algo]
        return c

    def next_target(self, a):
        idx = self.by_algo[a][-(N + 1):]
        if len(idx) < 2:
            return LIMIT
        return lwma_next([self.stamp[i] for i in idx], [self.target[i] for i in idx])

    def mtp(self):
        if not self.stamp:
            return 0
        return median_low(self.stamp[-MTP_WINDOW:])

    def window_counts(self):
        counts = [0] * ALGOS
        for a in self.algo[-CAP_WINDOW:]:
            counts[a] += 1
        return counts

    def cap_blocks(self, a):
        """Whether a non-escape block of algorithm `a` would break the cap."""
        counts = self.window_counts()
        in_force = sum(c >= CAP_ACTIVE_BLOCKS for c in counts) >= CAP_ACTIVE_ALGOS
        if not in_force:
            return False
        last = self.algo[-(CAP_WINDOW - 1):] + [a]
        return sum(1 for x in last if x == a) > CAP_LIMIT

    def add(self, a, stamp, target, counted):
        self.algo.append(a)
        self.stamp.append(stamp)
        self.target.append(target)
        self.counted.append(counted)
        self.by_algo[a].append(len(self.algo) - 1)


# ---- Work rules -------------------------------------------------------------


def raw_figures(chain, i):
    """For block i, the newest: each algorithm's (latest raw, age, last 25
    raws)."""
    out = [None] * ALGOS
    for a in range(ALGOS):
        idx = chain.by_algo[a]
        if not idx:
            continue
        last = idx[-1]
        raws = [work(chain.target[j]) for j in idx[-25:]]
        out[a] = (work(chain.target[last]), i - last, raws)
    return out


def rev2_figure(fig):
    raw, age, raws = fig
    w = min(raw, 4 * median_low(raws))
    decay = 0 if age <= 25 else min(age - 25, 75)
    return w - w * decay // 75


def rule_raw(chain, i):
    return work(chain.target[i])


def rule_rev2(chain, i):
    figs = raw_figures(chain, i)
    vals = []
    for a in range(ALGOS):
        if figs[a] is None or figs[a][1] > 99:
            continue
        w = rev2_figure(figs[a])
        if w > 0:
            vals.append(w)
    return geo(vals) if vals else 0


def rule_fixed4(chain, i):
    figs = raw_figures(chain, i)
    vals = []
    for a in range(ALGOS):
        w = rev2_figure(figs[a]) if figs[a] is not None and figs[a][1] <= 99 else 0
        vals.append(w if w > 0 else chain.ref0[a])
    return geo(vals)


def rule_relative(chain, i):
    refs = []
    for a in range(ALGOS):
        idx = chain.by_algo[a][-101:]
        raws = [work(chain.target[j]) for j in idx]
        raws += [chain.ref0[a]] * (101 - len(raws))
        refs.append(median_low(raws))
    g = geo(refs)
    a = chain.algo[i]
    w = work(chain.target[i])
    return min(g * w // refs[a], 4 * g)


def rule_relative2(chain, i):
    """relative, but an algorithm with fewer than 51 blocks of its own on the
    branch (not established) keeps REF0 in G, and its blocks count at most
    G (ratio clamped to 1, not 4)."""
    refs, established = [], []
    for a in range(ALGOS):
        idx = chain.by_algo[a]
        ok = len(idx) >= 51
        established.append(ok)
        if ok:
            raws = [work(chain.target[j]) for j in idx[-101:]]
            raws += [chain.ref0[a]] * (101 - len(raws))
            refs.append(median_low(raws))
        else:
            refs.append(chain.ref0[a])
    g = geo(refs)
    a = chain.algo[i]
    w = work(chain.target[i])
    return min(g * w // refs[a], (4 if established[a] else 1) * g)


def relative_variant(clamp, fade):
    """relative with the ratio clamped at `clamp`, and (if `fade`) each
    algorithm's reference fading to its limit work over 75 blocks after 25
    without a block of it on the branch, as revision 2's figures fade."""

    def rule(chain, i):
        refs = []
        for a in range(ALGOS):
            idx = chain.by_algo[a][-101:]
            raws = [work(chain.target[j]) for j in idx]
            raws += [chain.ref0[a]] * (101 - len(raws))
            r = median_low(raws)
            if fade and idx:
                age = i - idx[-1]
                decay = 0 if age <= 25 else min(age - 25, 75)
                r = max(r - r * decay // 75, LIMIT_WORK)
            elif fade:
                r = LIMIT_WORK
            refs.append(r)
        g = geo(refs)
        a = chain.algo[i]
        w = work(chain.target[i])
        return min(g * w // refs[a], clamp * g)

    return rule


RULES = {"raw": rule_raw, "rev2": rule_rev2, "fixed4": rule_fixed4, "relative": rule_relative,
         "relative2": rule_relative2,
         "rel-c1": relative_variant(1, False),
         "rel-fade": relative_variant(4, True),
         "recommended": relative_variant(1, True)}


# ---- Mining -----------------------------------------------------------------


def mine(chain, rule, hashrates, start, horizon, rng, stamp_policy, fork_len, plan=None,
         escapes=True):
    """Mines on `chain` from real time `start` for `horizon` seconds.

    hashrates: per algorithm (hashes/s); plan(chain, t) may return new ones.
    stamp_policy(chain, a, t) gives the stamp. When the cap would refuse a
    block, an attacker (`escapes`) takes the escape; an honest miner doesn't:
    the block isn't valid yet, so it keeps mining and the other algorithms
    carry on. Returns [(real time, total work since the
    fork, the largest stamp so far)] after every block.
    """
    t = start
    total = sum(chain.counted[fork_len:])
    max_stamp = max(chain.stamp) if chain.stamp else 0
    out = []
    while t < start + horizon and len(chain.algo) - fork_len < MAX_BLOCKS:
        rates = plan(chain, t) if plan else hashrates
        targets = [chain.next_target(a) for a in range(ALGOS)]
        best, best_a = None, None
        for a in range(ALGOS):
            if rates[a] <= 0:
                continue
            dt = rng.expovariate(rates[a] / work(targets[a]))
            if best is None or dt < best:
                best, best_a = dt, a
        if best is None:
            break
        t += best
        a = best_a
        stamp = max(int(stamp_policy(chain, a, t)), chain.mtp() + 1)
        escape = chain.cap_blocks(a)
        if escape and not escapes:
            continue
        if escape:
            stamp = max(stamp, chain.stamp[-1] + ESCAPE)
            # Nobody would take an escape block stamped beyond the future
            # limit: the miner waits until it could publish it.
            t = max(t, stamp - MAX_FUTURE)
        chain.add(a, stamp, targets[a], 0)
        counted = 0 if escape or (stamp - chain.stamp[-2] >= ESCAPE) else rule(chain, len(chain.algo) - 1)
        chain.counted[-1] = counted
        total += counted
        max_stamp = max(max_stamp, stamp)
        out.append((t, total, max_stamp))
    return out


def honest_stamps(chain, a, t):
    return t


def verge_stamps(cheap):
    """Verge 2018: `cheap`'s blocks claim long solve times; the rest sit at
    median-time-past + 1, so the median stays low."""

    def policy(chain, a, t):
        if a == cheap:
            idx = chain.by_algo[a]
            last = chain.stamp[idx[-1]] if idx else int(t)
            # As far ahead as LWMA counts, but publishable at once.
            return min(max(last + 6 * T_ALGO, int(t)), int(t) + MAX_FUTURE)
        return chain.mtp() + 1

    return policy


def tight_stamps(chain, a, t):
    return chain.mtp() + 1


# ---- Scenarios --------------------------------------------------------------

PROFILES = {
    "equal": [1e6, 1e6, 1e6, 1e6],
    "skewed": [1e6, 1e4, 1e2, 1.0],
    "nokawpow": [1e6, 1e4, 1e2, 0.0],
    # Launch: only the built-in RandomX miner; no merged-mining pool yet,
    # no GPU miners.
    "launch": [0.0, 0.0, 1e2, 0.0],
}


REF_SCALE = [1, 1]  # REF0 = settled figure * num / den (sensitivity runs)


def warmed(profile, rule, rng):
    """An honest chain that has settled: each algorithm's difficulty at its
    hashrate. The launch reference of a mined algorithm is its settled
    figure; KawPow with no miners keeps the skewed profile's (1 h/s)."""
    ref0 = [int(h * T_ALGO) if h > 0 else int(1.0 * T_ALGO) for h in profile]
    ref0 = [max(r * REF_SCALE[0] // REF_SCALE[1], LIMIT_WORK) for r in ref0]
    chain = Chain(ref0)
    t = 0
    for i in range(N + 1):
        for a in range(ALGOS):
            if profile[a] > 0:
                t += T_ALGO // 4
                chain.add(a, t, target_for_work(int(profile[a] * T_ALGO)), 0)
                chain.counted[-1] = rule(chain, len(chain.algo) - 1)
    mine(chain, rule, profile, t, 6 * 3600, rng, honest_stamps, 0, escapes=False)
    return chain


_WARM, _HONEST = {}, {}


def warmed_cached(profile_name, rule_name, seed):
    key = (profile_name, rule_name, seed)
    if key not in _WARM:
        _WARM[key] = warmed(PROFILES[profile_name], RULES[rule_name], random.Random(seed))
    return _WARM[key]


def overtakes(honest_trace, attack_trace):
    """Whether A can publish a branch heavier than the honest chain once
    the honest chain has at least REORG_DEPTH blocks past the fork (a
    reorganisation of confirmed history, not a race for the next block).
    Also the largest ratio of A's work to the honest chain's from then on."""
    if not attack_trace:
        return False, 0.0
    best_ratio, h = 0.0, 0
    for t, w, max_stamp in attack_trace:
        publish = max(t, max_stamp - MAX_FUTURE)
        if publish > honest_trace[-1][0]:
            break
        while h + 1 < len(honest_trace) and honest_trace[h + 1][0] <= publish:
            h += 1
        if h < REORG_DEPTH:
            continue
        hw = honest_trace[h][1]
        ratio = w / hw if hw else float("inf")
        best_ratio = max(best_ratio, ratio)
        if w > hw:
            return True, best_ratio
    return False, best_ratio


def run(rule_name, attack, profile_name, m, seed):
    rule = RULES[rule_name]
    profile = PROFILES[profile_name]
    base = warmed_cached(profile_name, rule_name, seed)
    fork = len(base.algo)
    start = base.stamp[-1]
    attacker = base.copy()
    warp = attack.endswith("+warp")
    kind = attack.split("+")[0]

    key = (profile_name, rule_name, seed, kind == "dormant")
    if key not in _HONEST:
        honest = base.copy()
        if kind == "dormant":
            # One KawPow block at the limit, on the honest chain.
            honest.add(3, max(start + 1, honest.mtp() + 1), LIMIT, 0)
            honest.counted[-1] = rule(honest, len(honest.algo) - 1)
        trace = [(start, sum(honest.counted[fork:]), 0)]
        trace += mine(honest, rule, profile, start, HORIZON, random.Random(seed + 1),
                      honest_stamps, fork, escapes=False)
        _HONEST[key] = trace
    honest_trace = _HONEST[key]

    if kind == "inactive":
        rates = [profile[0] * m, 0, 0, 0]
        policy = verge_stamps(0) if warp else honest_stamps
        plan = None
    elif kind == "dormant":
        # A mines every algorithm the honest chain mines, at m x each: the
        # drag on the honest chain is what's measured (m < 1 means it pays).
        rates = [h * m for h in profile]
        cheap = 2
        policy = verge_stamps(cheap) if warp else honest_stamps
        plan = None
    elif kind == "lane":
        # A mines only an algorithm nobody mines honestly (the first such),
        # at m x its launch reference rate (REF0 / 240 s).
        lane = next((a for a, h in enumerate(profile) if h <= 0), None)
        if lane is None:
            return False, 0.0
        rates = [0] * ALGOS
        rates[lane] = base.ref0[lane] / T_ALGO * m
        policy = verge_stamps(lane) if warp else honest_stamps
        plan = None
    elif kind.startswith("subset"):
        # A mines the n algorithms with the least honest hashrate (among
        # those mined honestly), at m x each, and skips the rest.
        n = int(kind[len("subset"):])
        mined = sorted((h, a) for a, h in enumerate(profile) if h > 0)[:n]
        if len(mined) < n:
            return False, 0.0
        rates = [0] * ALGOS
        for h, a in mined:
            rates[a] = h * m
        policy = verge_stamps(mined[0][1]) if warp else honest_stamps
        plan = None
    elif kind == "weakest":
        # A mines only the algorithm with the least honest hashrate.
        weakest = min((h, a) for a, h in enumerate(profile) if h > 0)[1]
        rates = [0] * ALGOS
        rates[weakest] = profile[weakest] * m
        policy = verge_stamps(weakest) if warp else honest_stamps
        plan = None
    elif kind == "spike":
        burst = [0]

        def plan(chain, t):
            if len(chain.by_algo[0]) - len(base.by_algo[0]) < 25:
                return [profile[0] * 10_000, 0, 0, 0]
            return [0, profile[1] * 0.01, profile[2] * 0.01, 0]

        rates = None
        policy = (lambda ch, a, t: tight_stamps(ch, a, t) if a == 0
                  else verge_stamps(a)(ch, a, t)) if warp else honest_stamps
    else:
        raise ValueError(kind)
    attack_trace = mine(attacker, rule, rates, start, HORIZON, random.Random(seed + 2),
                        policy, fork, plan)
    return overtakes(honest_trace, attack_trace)


def min_multiple(rule_name, attack, profile_name):
    def wins(m):
        return sum(run(rule_name, attack, profile_name, m, s)[0] for s in range(SEEDS)) * 2 >= SEEDS

    # Overtaking only gets easier with more hashrate: binary search.
    lo, hi = 0, len(MULTIPLES) - 1
    if not wins(MULTIPLES[hi]):
        return "-"
    while lo < hi:
        mid = (lo + hi) // 2
        if wins(MULTIPLES[mid]):
            hi = mid
        else:
            lo = mid + 1
    return f"{MULTIPLES[lo]:g}"


def spike_row(rule_name, attack, profile_name):
    wins, peak = 0, 0.0
    for s in range(SEEDS):
        won, ratio = run(rule_name, attack, profile_name, 1, s)
        wins += won
        peak = max(peak, ratio)
    return f"{wins}/{SEEDS}, peak {peak:.3g}"


ATTACKS = ["inactive", "inactive+warp", "dormant", "dormant+warp", "weakest", "weakest+warp",
           "subset2", "subset2+warp", "subset3", "subset3+warp",
           "lane", "lane+warp", "spike", "spike+warp"]


def main(only=None):
    if only and only.startswith("ref"):
        # Sensitivity: REF0 a thousand times too high, then too low.
        for num, den in ((1000, 1), (1, 1000)):
            REF_SCALE[0], REF_SCALE[1] = num, den
            _WARM.clear()
            _HONEST.clear()
            print(f"#### REF0 x {num}/{den}")
            for attack in ("inactive", "weakest"):
                print(f"== {attack} ==")
                for rule_name in ("fixed4", "relative"):
                    cells = [min_multiple(rule_name, attack, p) for p in PROFILES]
                    print(f"{rule_name:>10} " + " ".join(f"{c:>22}" for c in cells), flush=True)
        return
    for attack in ATTACKS:
        if only and not attack.startswith(only):
            continue
        print(f"== {attack} ==")
        print(f"{'rule':>10} " + " ".join(f"{p:>22}" for p in PROFILES))
        for rule_name in RULES:
            cells = []
            for profile_name in PROFILES:
                if attack.startswith("dormant") and profile_name != "nokawpow":
                    cells.append("n/a")
                elif attack.startswith("lane") and min(PROFILES[profile_name]) > 0:
                    cells.append("n/a")
                elif attack.startswith("spike"):
                    cells.append(spike_row(rule_name, attack, profile_name))
                else:
                    cells.append(min_multiple(rule_name, attack, profile_name))
            print(f"{rule_name:>10} " + " ".join(f"{c:>22}" for c in cells))
        print(flush=True)


if __name__ == "__main__":
    if len(sys.argv) > 2:
        REORG_DEPTH = int(sys.argv[2])
    if len(sys.argv) > 3:
        keep = sys.argv[3].split(",")
        RULES = {k: v for k, v in RULES.items() if k in keep}
    main(sys.argv[1] if len(sys.argv) > 1 and sys.argv[1] != "all" else None)
