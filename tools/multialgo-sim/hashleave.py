#!/usr/bin/env python3
"""A big miner joins, then leaves: how fast difficulty recovers under each
template stamping policy (testnet, 2026-11-09). Analysis only; reuses
sim.py's chain model (per-algorithm LWMA-1 over 60 blocks, solve times
counted up to 6 x 240 s, median time past).

Seen on the private testnet: RandomX blocks a minute apart while a tester
mined, then 10 to 40 minutes apart once they stopped, every block stamped
599 s after its parent (ADR 0070 option A), so the stamps fell half an hour
behind real time. LWMA sees the stamps, not real time: a block that took 40
minutes but is stamped 599 s after its parent counts as 599 s, and
difficulty comes down more slowly than the real solve times call for.

Policies, for every honest template:
  real        stamped at real time (before ADR 0070);
  A           at most parent + 599 s, never caught up;
  A+stall N   at most parent + 599 s, unless the tip's stamp is more than
              N s behind real time: then at real time (the node's policy,
              ADR 0070 addendum 2, N = STALL_SECS = 3,600 today).

For each case, from the moment the visitor leaves:
  recover     real hours until the algorithm's difficulty is back within 2x
              of what the remaining miners settle at ("-": not in 3 days);
  blocks      that algorithm's blocks in that time;
  worst gap   the longest real wait between two blocks of the chain (min);
  lag         the furthest the tip's stamp fell behind real time (min);
  6h          blocks in the 6 hours after leaving, as a share of the target.
The median over the seeds. Fixed seeds:

    python tools/multialgo-sim/hashleave.py
"""

import random
import statistics
import sys

sys.path.insert(0, __file__.rsplit("/", 1)[0].rsplit("\\", 1)[0])
import sim  # noqa: E402

SEEDS = 7
DAYS = 3
POLICIES = [("real", None), ("A", None), ("A+stall 3600", 3600),
            ("A+stall 1800", 1800), ("A+stall 900", 900)]
PROFILES = {
    "RandomX only": [0.0, 0.0, 1e2, 0.0],
    "RandomX + KawPow": [0.0, 0.0, 1e2, 1e2],
}
VISITS = [(12, 1), (12, 6), (50, 6)]  # (hashrate multiple, hours)
ALGO = 2  # the visitor mines RandomX


def stamp_for(policy_stall, policy_name, chain, t):
    parent = chain.stamp[-1]
    floor = chain.mtp() + 1
    if policy_name == "real":
        return max(int(t), floor)
    if policy_stall is not None and int(t) - parent > policy_stall:
        return max(int(t), floor)
    return max(min(int(t), parent + sim.ESCAPE - 1), floor)


def step(chain, profile, t, rng, name, stall):
    targets = [chain.next_target(a) for a in range(sim.ALGOS)]
    best, best_a = None, None
    for a in range(sim.ALGOS):
        if profile[a] <= 0:
            continue
        dt = rng.expovariate(profile[a] / sim.work(targets[a]))
        if best is None or dt < best:
            best, best_a = dt, a
    t += best
    chain.add(best_a, stamp_for(stall, name, chain, t), targets[best_a], 0)
    return t, best_a, best


def measure(profile, multiple, hours, name, stall, seed):
    rng = random.Random(seed)
    rule = sim.RULES["recommended"]
    chain = sim.warmed(profile, rule, rng)
    t = float(chain.stamp[-1])
    settled = profile[ALGO] * sim.T_ALGO
    visiting = list(profile)
    visiting[ALGO] *= 1 + multiple
    end_visit = t + hours * 3600
    while t < end_visit:
        t, _, _ = step(chain, visiting, t, rng, name, stall)
    left = t
    recovered = None
    blocks = worst = lag = in6h = 0
    end = left + DAYS * 86_400
    while t < end:
        t, a, wait = step(chain, profile, t, rng, name, stall)
        worst = max(worst, wait)
        lag = max(lag, t - chain.stamp[-1])
        if t - left <= 6 * 3600:
            in6h += 1
        if recovered is None:
            blocks += a == ALGO
            if sim.work(chain.next_target(ALGO)) <= 2 * settled:
                recovered = (t - left) / 3600
                if t - left > 6 * 3600:
                    break
        elif t - left > 6 * 3600:
            break
    lanes = sum(1 for h in profile if h > 0)
    target6h = 6 * 3600 * lanes / sim.T_ALGO
    return recovered, blocks, worst / 60, lag / 60, in6h / target6h


def main():
    print(f"{'profile':>17} {'visit':>9} {'policy':>13} {'recover':>8} {'blocks':>6} "
          f"{'worst gap':>9} {'lag':>6} {'6h':>5}")
    for pname, profile in PROFILES.items():
        for multiple, hours in VISITS:
            for name, stall in POLICIES:
                rows = [measure(profile, multiple, hours, name, stall, s) for s in range(SEEDS)]
                rec = [r[0] for r in rows]
                done = [r for r in rec if r is not None]
                rec_s = (f"{statistics.median(done):7.1f}h" if len(done) * 2 > SEEDS else "      -")
                med = lambda i: statistics.median(r[i] for r in rows)  # noqa: E731
                print(f"{pname:>17} {f'{multiple}x {hours}h':>9} {name:>13} {rec_s:>8} "
                      f"{med(1):6.0f} {med(2):8.0f}m {med(3):5.0f}m {100 * med(4):4.0f}%",
                      flush=True)
            print()


if __name__ == "__main__":
    main()
