#!/usr/bin/env python3
"""Honest work lost to the cap escape's literal wording (multi-algo.md §7,
§12 question 7). Analysis only; reuses sim.py's chain model.

Under the literal wording every block stamped 600 s or more after its
parent adds no work, whether or not it needed the escape. This mines an
honest chain (no attacker) and reports, for each hashrate profile:
  late      honest blocks 600 s or more after their parent that did NOT
            need the escape (the literal wording zeroes them; the
            alternative wording would count them), as a share of blocks
            and of the work they would have counted;
  capped    honest finds the cap refused (not valid yet; the miner keeps
            mining and the other algorithms carry on), the same under either
            wording.
Work is the §6.1 rule (`recommended`). Fixed seeds:

    python tools/multialgo-sim/escape_loss.py
"""

import random
import sys

sys.path.insert(0, __file__.rsplit("/", 1)[0].rsplit("\\", 1)[0])
import sim  # noqa: E402

DAYS = 7
SEEDS = 3
PROFILES = {
    "equal (4 lanes)": [1e6, 1e6, 1e6, 1e6],
    "skewed (4 lanes)": [1e6, 1e4, 1e2, 1.0],
    "nokawpow (3 lanes)": [1e6, 1e4, 1e2, 0.0],
    "3 equal lanes": [1e6, 1e6, 1e6, 0.0],
    "2 lanes (SHA-256, Scrypt)": [1e6, 1e4, 0.0, 0.0],
    "2 equal lanes": [1e6, 1e6, 0.0, 0.0],
    "1 lane (RandomX)": [0.0, 0.0, 1e2, 0.0],
}


def measure(profile, seed):
    rule = sim.RULES["recommended"]
    rng = random.Random(seed)
    chain = sim.warmed(profile, rule, rng)
    fork = len(chain.algo)
    t = chain.stamp[-1]
    end = t + DAYS * 86_400
    blocks = late = escape = 0
    work_all = work_late = 0
    while t < end:
        targets = [chain.next_target(a) for a in range(sim.ALGOS)]
        best, best_a = None, None
        for a in range(sim.ALGOS):
            if profile[a] <= 0:
                continue
            dt = rng.expovariate(profile[a] / sim.work(targets[a]))
            if best is None or dt < best:
                best, best_a = dt, a
        t += best
        a = best_a
        stamp = max(int(t), chain.mtp() + 1)
        needs_escape = chain.cap_blocks(a)
        if needs_escape:
            # Not valid yet: an honest miner keeps mining; the others carry on.
            escape += 1
            continue
        gap = stamp - chain.stamp[-1]
        chain.add(a, stamp, targets[a], 0)
        w = rule(chain, len(chain.algo) - 1)
        chain.counted[-1] = 0 if (needs_escape or gap >= sim.ESCAPE) else w
        blocks += 1
        work_all += w
        if gap >= sim.ESCAPE:
            late += 1
            work_late += w
    return blocks, late, escape, work_all, work_late


def main():
    print(f"{'profile':>28} {'blocks':>8} {'late':>6} {'late %':>8} {'work lost %':>12} {'capped':>7}")
    for name, profile in PROFILES.items():
        tb = tl = te = wa = wl = 0
        for seed in range(SEEDS):
            b, l, e, a, w = measure(profile, seed)
            tb, tl, te, wa, wl = tb + b, tl + l, te + e, wa + a, wl + w
        print(f"{name:>28} {tb:>8} {tl:>6} {100 * tl / tb:>7.3f}% {100 * wl / wa:>11.3f}% {te:>7}",
              flush=True)


if __name__ == "__main__":
    main()
