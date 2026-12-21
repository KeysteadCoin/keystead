#!/usr/bin/env python3
"""A backdating attacker against the cap escape (ADR 0070, pre-testnet gate).
Analysis only; reuses sim.py's chain model.

The attacker holds a share of the hashrate on every algorithm the chain
mines and publishes its blocks normally, but stamps each one as early as the
rules allow (the median time past + 1). The next honest block, stamped at
real time, can then land 600 s or more after it: under the escape's literal
wording (ADR 0056) that honest block adds no work, while the attacker's own
keep theirs, a selfish-mining amplifier. Four settings:

  literal, none   the literal wording, honest blocks stamped at real time
                  (before ADR 0070);
  literal, A      the literal wording, honest templates stamped at most
                  parent + 599 s (ADR 0070 option A, the node's policy now);
  B, none         option B's wording (only a block that would break the cap
                  must wait, and only it adds no work), real-time stamps;
  B, A            option B's wording with option A's stamps;
  literal, A+c    option A, but an honest template whose parent's stamp
                  trails real time by more than CATCH_UP stamps at real time
                  anyway (that block adds no work; the clock catches up).

For each hashrate profile and attacker share it reports:
  lost %      honest blocks that added no work, of all honest blocks;
  amp         the attacker's share of the chain's counted work divided by
              its share of the blocks: 1 means backdating gains nothing;
  lag         how far the tip's stamp trails real time at the end (minutes,
              the largest over the seeds);
  rate        blocks per day as a share of the target (each mined algorithm
              every 240 s): a clock held back makes LWMA see short solve
              times and raise difficulty.
Honest and attacking finds the cap refuses aren't valid yet: the finder
keeps mining. Work is the §6.1 rule (`recommended`). Fixed seeds:

    python tools/multialgo-sim/backdate.py
"""

import random
import sys

sys.path.insert(0, __file__.rsplit("/", 1)[0].rsplit("\\", 1)[0])
import sim  # noqa: E402

DAYS = 3
SEEDS = 3
SHARES = [0.10, 0.25, 0.40]
PROFILES = {
    "equal (4 lanes)": [1e6, 1e6, 1e6, 1e6],
    "skewed (4 lanes)": [1e6, 1e4, 1e2, 1.0],
    "nokawpow (3 lanes)": [1e6, 1e4, 1e2, 0.0],
    "2 lanes (SHA-256, Scrypt)": [1e6, 1e4, 0.0, 0.0],
    "1 lane (RandomX)": [0.0, 0.0, 1e2, 0.0],
}
SETTINGS = [("literal", False), ("literal", True), ("B", False), ("B", True),
            ("literal", "catch-up")]
CATCH_UP = 1_800
# `backdate.py stall`: the node's catch-up threshold (STALL_SECS, ADR 0070
# addendum 2) at today's hour and lower (testnet, 2026-11-09; see
# hashleave.py for what a lower one buys).
STALL_SETTINGS = [("literal", True), ("literal", ("catch-up", 3_600)),
                  ("literal", ("catch-up", 1_800)), ("literal", ("catch-up", 900))]


def measure(profile, share, wording, option_a, seed):
    rule = sim.RULES["recommended"]
    rng = random.Random(seed)
    chain = sim.warmed(profile, rule, rng)
    t = chain.stamp[-1]
    end = t + DAYS * 86_400
    honest = honest_lost = 0
    attacker_blocks = 0
    work_total = work_attacker = 0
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
        by_attacker = rng.random() < share
        parent = chain.stamp[-1]
        if by_attacker:
            stamp = chain.mtp() + 1
        elif option_a == "catch-up" and int(t) - parent > CATCH_UP:
            stamp = max(int(t), chain.mtp() + 1)
        elif isinstance(option_a, tuple) and int(t) - parent > option_a[1]:
            stamp = max(int(t), chain.mtp() + 1)
        elif option_a:
            stamp = max(min(int(t), parent + sim.ESCAPE - 1), chain.mtp() + 1)
        else:
            stamp = max(int(t), chain.mtp() + 1)
        if chain.cap_blocks(a):
            # Not valid yet: the finder keeps mining; the others carry on.
            continue
        gap = stamp - parent
        chain.add(a, stamp, targets[a], 0)
        w = rule(chain, len(chain.algo) - 1)
        # No block here needs the escape, so under option B every block
        # counts; under the literal wording a late one doesn't.
        counted = 0 if (wording == "literal" and gap >= sim.ESCAPE) else w
        chain.counted[-1] = counted
        work_total += counted
        if by_attacker:
            attacker_blocks += 1
            work_attacker += counted
        else:
            honest += 1
            honest_lost += counted == 0
    blocks = honest + attacker_blocks
    amp = (work_attacker / work_total) / (attacker_blocks / blocks) if attacker_blocks else 1.0
    lag = (t - chain.stamp[-1]) / 60
    lanes = sum(1 for h in profile if h > 0)
    rate = blocks / (DAYS * 86_400 * lanes / sim.T_ALGO)
    return honest, honest_lost, amp, lag, rate


def main():
    settings = STALL_SETTINGS if sys.argv[1:] == ["stall"] else SETTINGS
    label = lambda a: (f"A+c{a[1]}" if isinstance(a, tuple)  # noqa: E731
                       else {False: "none", True: "A", "catch-up": "A+c"}[a])
    head = " ".join(f"{w + ', ' + label(a):>30}" for w, a in settings)
    print(f"{'profile':>26} {'share':>5} {head}")
    print(f"{'':>26} {'':>5} " + " ".join(f"{'lost %  amp    lag  rate':>30}" for _ in settings))
    for name, profile in PROFILES.items():
        for share in SHARES:
            cells = []
            for wording, option_a in settings:
                h = lost = 0
                amps, lags, rates = [], [], []
                for seed in range(SEEDS):
                    hh, ll, amp, lag, rate = measure(profile, share, wording, option_a, seed)
                    h, lost = h + hh, lost + ll
                    amps.append(amp)
                    lags.append(lag)
                    rates.append(rate)
                cells.append(f"{100 * lost / h:>6.2f}% {sum(amps) / SEEDS:>4.2f} "
                             f"{max(lags):>6.0f}m {100 * sum(rates) / SEEDS:>4.0f}%")
            print(f"{name:>26} {share:>5.2f} " + " ".join(f"{c:>30}" for c in cells), flush=True)


if __name__ == "__main__":
    main()
