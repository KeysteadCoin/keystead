"""The tail of a lane's first LWMA steps (multi-algo §7; separate reviews
of 84e214c and b39c4ba): with the starting bits held for only a lane's
first two blocks, its third block's target is start x solve(1,2) / 240,
one solve time; with an 11-block hold alone, one block stamped 359 s ahead
forces the next fast solves to 1 s. Luck or one gamed timestamp then makes
a target far too hard. Mainnet holds 11 blocks and limits each warm-up
step to 4x; this compares them, honest and with one gamed stamp per launch
(1 s after the one before, or 359 s ahead at the lane's 1st, 11th or 20th
block). A repeated or minority attacker was simulated by the separate
review of 9d99a64 (worst 1% within a few minutes of honest).

For each hold and step limit, many single-lane launches at a given
hashrate: the longest wait for a lane block in the first 12 hours (p50,
p95, p99, max). Lane only: the other lanes don't change this lane's
difficulty.

    python tools/multialgo-sim/launch_tail.py
"""

import random

import sim

T = sim.T_ALGO
RUNS = 400
HORIZON = 12 * 3600


FUTURE = 359  # a stamp just inside the 360 s future limit


def step_limit(target, prev, step):
    """multi-algo §7's warm-up: within `step`x of the previous target."""
    if not step:
        return target
    return min(max(target, max(prev // step, 1)), min(prev * step, sim.LIMIT))


def lane_run(hashrate, start_work, hold, gamed, seed, step=0):
    """gamed: None (honest), "back" (the last held block stamped 1 s after
    the one before) or ("ahead", k) (the lane's k-th block stamped FUTURE s
    ahead of real time)."""
    rng = random.Random(seed)
    start = sim.target_for_work(start_work)
    stamps, targets = [], []
    t = 0.0
    longest = 0.0
    last = 0.0
    while t < HORIZON:
        if len(stamps) < hold:
            target = start
        else:
            idx = slice(-(sim.N + 1), None)
            target = sim.lwma_next(stamps[idx], targets[idx])
            if len(stamps) <= sim.N:
                target = step_limit(target, targets[-1], step)
        dt = rng.expovariate(hashrate / sim.work(target))
        if t + dt > HORIZON:
            longest = max(longest, HORIZON - last)
            break
        t += dt
        longest = max(longest, t - last)
        last = t
        stamp = int(t)
        if stamps:
            stamp = max(stamp, stamps[-1] + 1)
        if gamed == "back" and len(stamps) == hold - 1 and stamps:
            stamp = stamps[-1] + 1  # the last held block, 1 s after the one before
        if isinstance(gamed, tuple) and len(stamps) == gamed[1] - 1:
            stamp = int(t) + FUTURE  # stamped ahead, as far as is valid
        stamps.append(stamp)
        targets.append(target)
    return longest


def pct(xs, p):
    xs = sorted(xs)
    return xs[min(len(xs) - 1, int(p * len(xs)))]


def fmt(s):
    return f"{s / 60:.0f} min" if s < 7200 else f"{s / 3600:.1f} h"


def main():
    # Lane at the expected hashrate, the start at 15% of it (as first
    # proposed) and at 25% (as built), and owner-only Scrypt at 25% (12 of
    # 212 MH/s expected: the owner's weakest share).
    cases = [("expected hashrate, start at 15% (6.7x start)", 1 / 0.15),
             ("expected hashrate, start at 25% (4x start)", 1 / 0.25),
             ("owner only, Scrypt, start at 25% (0.23x start)", 12 / 212 / 0.25)]
    attacks = [(None, "honest"), ("back", "1 s back"), (("ahead", 1), "ahead @1"),
               (("ahead", 11), "ahead @11"), (("ahead", 20), "ahead @20")]
    for name, ratio in cases:
        print(f"\n== {name}: longest wait for a lane block in the first 12 h, {RUNS} launches")
        print("   hold  step  timestamps      p50       p95       p99       max")
        for hold, step in ((2, 0), (11, 0), (11, 4)):
            for gamed, label in attacks:
                waits = [lane_run(ratio, T, hold, gamed, s, step) for s in range(RUNS)]
                print(f"   {hold:>4}  {step or '-':>4}  {label:>10}  {fmt(pct(waits, .5)):>8}  "
                      f"{fmt(pct(waits, .95)):>8}  {fmt(pct(waits, .99)):>8}  {fmt(max(waits)):>8}")


if __name__ == "__main__":
    main()
