"""Launch difficulty: each lane's starting difficulty at genesis (owner,
2026-12-18, option A) against what hashrate turns up.

The rules are sim.py's (multi-algo.md §7: per-lane LWMA-1 over the lane's
last 61 blocks, solve times capped at 6T, the 40% cap and its 600 s escape),
plus option A: a lane with fewer than 11 blocks mines at its starting
difficulty instead of its limit. Honest miners only, honest timestamps
(never more than 360 s ahead of real time), fixed seeds.

    python tools/multialgo-sim/launch.py            # every scenario, 2,000 blocks
    python tools/multialgo-sim/launch.py --hours 6  # the per-hour table for 6 hours

Hashrates in hashes per second, per lane: SHA-256, Scrypt, RandomX, KawPow.
A lane's starting work is the hashes one block takes on average.
"""

import random
import statistics
import sys

import sim

T = sim.T_ALGO  # 240 s per lane
NAMES = sim.NAMES
BLOCKS = 2_000
SEEDS = 5

# The owner's own hardware at launch, and the outside hashrate expected
# (both owner, 2026-12-18).
OWN = [1.3e12, 12e6, 1_778, 16e6]  # RandomX: the owner's 8-core CPU
OUTSIDE = [10e12, 200e6, 5e3, 20e6]
EXPECTED = [o + x for o, x in zip(OWN, OUTSIDE)]
START_SHARE = 0.25  # each lane starts at ~25% of expected (owner: 10-25%)
HOLD = 11  # a lane's first 11 blocks at its starting bits (multi-algo §7)
STEP = 4  # through a lane's first 61 blocks, at most 4x per block (§7)

# The real limits (params.rs, mainnet) in work terms: hashes per block.
LIMIT_BITS = [0x1D00FFFF, 0x1E0FFFFF, 0x1F00FFFF, 0x1F00FFFF]


def bits_to_target(bits):
    exp, mant = bits >> 24, bits & 0x7FFFFF
    return mant << (8 * (exp - 3)) if exp > 3 else mant >> (8 * (3 - exp))


LIMIT_TARGET = [bits_to_target(b) for b in LIMIT_BITS]


def start_work(share=START_SHARE, expected=EXPECTED):
    return [int(share * e * T) for e in expected]


class LaunchChain(sim.Chain):
    def __init__(self, starts, hold=None):
        super().__init__([1] * sim.ALGOS)
        self.hold = HOLD if hold is None else hold
        self.step = 0 if hold == 2 else STEP  # the old rule has no step limit
        self.starts = [sim.target_for_work(w) if w else LIMIT_TARGET[a]
                       for a, w in enumerate(starts)]

    def next_target(self, a):
        idx = self.by_algo[a][-(sim.N + 1):]
        if len(self.by_algo[a]) < self.hold:
            return self.starts[a]
        t = sim.lwma_next([self.stamp[i] for i in idx], [self.target[i] for i in idx])
        t = min(t, LIMIT_TARGET[a])
        if self.step and len(self.by_algo[a]) <= sim.N:
            prev = self.target[self.by_algo[a][-1]]
            t = min(max(t, max(prev // self.step, 1)), min(prev * self.step, LIMIT_TARGET[a]))
        return t


def run(hashrates, starts, seed, blocks=BLOCKS, horizon=14 * 86_400, hold=None):
    rng = random.Random(seed)
    chain = LaunchChain(starts, hold)
    t = 0.0
    while len(chain.algo) < blocks and t < horizon:
        targets = [chain.next_target(a) for a in range(sim.ALGOS)]
        best, best_a = None, None
        for a in range(sim.ALGOS):
            if hashrates[a] <= 0:
                continue
            dt = rng.expovariate(hashrates[a] / sim.work(targets[a]))
            if best is None or dt < best:
                best, best_a = dt, a
        if best is None:
            break
        t += best
        a = best_a
        stamp = max(int(t), chain.mtp() + 1)
        if stamp > t + sim.MAX_FUTURE:
            t = stamp - sim.MAX_FUTURE  # wait until it can be published
        if chain.cap_blocks(a):
            continue  # not valid yet; honest miners keep mining
        chain.add(a, stamp, targets[a], 0)
        chain.real = getattr(chain, "real", []) + [t]
    return chain


def settle_time(chain, a, hashrate):
    """When lane `a`'s difficulty last came within 2x of its equilibrium
    (hashrate x 240 s) and then stayed there; None if it never did."""
    eq = hashrate * T
    idx = chain.by_algo[a]
    last_out = None
    for i in idx:
        w = sim.work(chain.target[i])
        if not (eq / 2 <= w <= eq * 2):
            last_out = i
    if last_out is None:
        return chain.real[idx[0]] if idx else None
    later = [i for i in idx if i > last_out]
    return chain.real[later[0]] if later else None


def per_hour(chain, hours):
    rows = []
    for h in range(hours):
        counts = [0] * sim.ALGOS
        for i, a in enumerate(chain.algo):
            if h * 3600 <= chain.real[i] < (h + 1) * 3600:
                counts[a] += 1
        rows.append(counts)
    return rows


def scenario(name, hashrates, starts, hours, hold=None):
    print(f"\n== {name}")
    print("   hashrate: " + ", ".join(f"{NAMES[a]} {fmt_rate(hashrates[a], a)}" for a in range(4)))
    chains = [run(hashrates, starts, seed, hold=hold) for seed in range(SEEDS)]
    c0 = chains[0]
    total_h = c0.real[-1] / 3600 if c0.real else 0
    print(f"   {len(c0.algo)} blocks in {total_h:.1f} h (seed 0)")
    print("   hour  " + "  ".join(f"{n:>8}" for n in NAMES) + "     all")
    for h, row in enumerate(per_hour(c0, hours)):
        print(f"   {h + 1:>4}  " + "  ".join(f"{c:>8}" for c in row) + f"  {sum(row):>6}")
    for a in range(sim.ALGOS):
        if hashrates[a] <= 0:
            print(f"   {NAMES[a]:>8}: no miners, no blocks; the other lanes carry the chain")
            continue
        settles = [settle_time(c, a, hashrates[a]) for c in chains]
        firsts = [c.real[c.by_algo[a][0]] for c in chains if c.by_algo[a]]
        settled = [s for s in settles if s is not None]
        fast = max((sum(1 for i, x in enumerate(c.algo) if x == a and c.real[i] < 600) for c in chains), default=0)
        print(f"   {NAMES[a]:>8}: first block median {fmt_secs(statistics.median(firsts)) if firsts else '-'}, "
              f"settled (within 2x, for good) median {fmt_secs(statistics.median(settled)) if settled else 'not within the run'}"
              f" ({len(settled)}/{SEEDS} seeds), most blocks in the first 10 min {fast}")


def fmt_rate(h, a):
    for unit, div in (("PH/s", 1e15), ("TH/s", 1e12), ("GH/s", 1e9), ("MH/s", 1e6), ("kH/s", 1e3)):
        if h >= div:
            return f"{h / div:g} {unit}"
    return f"{h:g} H/s"


def fmt_secs(s):
    if s < 120:
        return f"{s:.0f} s"
    if s < 7200:
        return f"{s / 60:.0f} min"
    return f"{s / 3600:.1f} h"


def main():
    hours = 6
    if "--hours" in sys.argv:
        hours = int(sys.argv[sys.argv.index("--hours") + 1])
    starts = start_work()
    print("Starting work (hashes per block) and what it means for one lane alone:")
    for a in range(sim.ALGOS):
        print(f"  {NAMES[a]:>8}: {starts[a]:.3g} hashes = {fmt_rate(starts[a] / T, a)} at 240 s; "
              f"owner alone ({fmt_rate(OWN[a], a)}): one block every {fmt_secs(starts[a] / OWN[a])}")
    scenario("expected (owner + outside)", EXPECTED, starts, hours)
    scenario("before: every lane at its limit for its first 2 blocks (for comparison)", EXPECTED, [0] * 4, hours, hold=2)
    scenario("outside 10x expected", [o + 10 * x for o, x in zip(OWN, OUTSIDE)], starts, hours)
    scenario("outside 100x on SHA-256 and Scrypt (big merge-mining pools)",
             [OWN[0] + 100 * OUTSIDE[0], OWN[1] + 100 * OUTSIDE[1], EXPECTED[2], EXPECTED[3]], starts, hours)
    scenario("outside miners don't show: owner only", OWN, starts, hours)
    for a in range(sim.ALGOS):
        rates = list(EXPECTED)
        rates[a] = 0
        scenario(f"{NAMES[a]} lane: nobody at all", rates, starts, 3)


if __name__ == "__main__":
    main()
