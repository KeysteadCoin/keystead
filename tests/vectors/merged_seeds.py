#!/usr/bin/env python3
"""Vectors for merged RandomX seeds (multi-algo.md §8, ADR 0061), from a
separate implementation of the spec text, not from Keystead's code.

- Monero's seed height, as monero-project/monero src/crypto/rx-slow-hash.c
  defines it (epoch 2048, lag 64), with `next` = the seed 64 blocks ahead.
- Keystead's merged-seed rule: a seed is live while h - f < K (f = its
  latest introduction), h - u < U (u = its latest use) and it hasn't been
  evicted since f. A new seed may be introduced unless another seed was
  introduced at i with h - i <= G (among the last 1,000 blocks; a seed's
  own earlier introduction doesn't count). With S seeds live, the
  introduction evicts the live seed whose latest use is oldest. (Each block
  names one seed, so no two seeds share a latest-use height.)

    python -I tests/vectors/merged_seeds.py > tests/vectors/merged_seeds.json

Each scenario starts from empty state. Heights are KSTD heights of merged
RandomX blocks; seeds are short names standing for 32-byte values, ordered
as their names sort.
"""

import json

EPOCH, LAG = 2048, 64
K, U, S, G, LOOKBACK = 6144, 360, 3, 128, 1000


def rx_seedheight(h):
    return 0 if h <= EPOCH + LAG else (h - LAG - 1) & ~(EPOCH - 1)


class Seeds:
    def __init__(self):
        self.intro = {}    # seed -> latest introduction height
        self.last = {}     # seed -> latest use height
        self.evicted = set()
        self.intros = []   # (height, seed), every introduction

    def live(self, seed, h):
        return (
            seed in self.intro
            and seed not in self.evicted
            and h - self.intro[seed] < K
            and h - self.last[seed] < U
        )

    def apply(self, h, seed):
        """Returns (accepted, kind, evicted_seed, reason)."""
        if self.live(seed, h):
            self.last[seed] = h
            return True, "use", None, "live"
        blocked = [
            x for (i, x) in self.intros
            if x != seed and h - i <= G and h - i <= LOOKBACK
        ]
        if blocked:
            return False, "intro", None, "another seed introduced within G"
        evicted = None
        live = sorted((self.last[x], x) for x in self.intro if self.live(x, h))
        if len(live) >= S:
            evicted = live[0][1]
            self.evicted.add(evicted)
        self.intro[seed] = h
        self.last[seed] = h
        self.evicted.discard(seed)
        self.intros.append((h, seed))
        return True, "intro", evicted, "introduced"


def run(name, steps):
    state = Seeds()
    rows = []
    for h, seed in steps:
        ok, kind, evicted, reason = state.apply(h, seed)
        rows.append({
            "height": h, "seed": seed, "accept": ok, "kind": kind,
            "evicted": evicted, "reason": reason,
            "live_after": sorted(x for x in state.intro if state.live(x, h)),
        })
    return {"name": name, "steps": rows}


scenarios = [
    run("U boundary: a seed lapses after 360 blocks unused, then comes back as new", [
        (10_000, "A"), (10_359, "A"), (10_719, "A"), (11_079, "A"),
    ]),
    run("K boundary: a seed used every 300 blocks expires 6,144 after its latest introduction", [
        (10_000 + 300 * n, "A") for n in range(21)
    ] + [(16_143, "A"), (16_144, "A"), (16_400, "A")]),
    run("G boundary (<=): another seed is refused at 128 blocks, accepted at 129", [
        (10_000, "A"), (10_127, "B"), (10_128, "B"), (10_129, "B"),
    ]),
    run("A seed's own earlier introduction doesn't trigger G", [
        (10_000, "A"), (10_360, "A"),
    ]),
    run("A fourth seed evicts the least recently used one, and the evicted seed can come back", [
        (10_000, "A"), (10_130, "B"), (10_200, "A"), (10_260, "C"),
        (10_300, "B"), (10_350, "A"), (10_380, "C"),
        (10_400, "D"),            # live: A (last use 10,350), B (10,300), C (10,380): B is evicted
        (10_420, "B"),            # B isn't live, and D was introduced 20 blocks ago: refused by G
        (10_530, "B"),            # B re-introduced, evicting A (last use 10,350, now the oldest)
        (10_540, "A"),            # A isn't live, and B was introduced 10 blocks ago: refused by G
    ]),
    run("A seed in steady use is never evicted by squatting", [
        (10_000, "REAL"),
    ] + [
        step for n in range(1, 9)
        for step in ((10_000 + 140 * n, "REAL"), (10_000 + 140 * n + 1, "FAKE%d" % n))
    ]),
]

seedheights = [
    {"monero_height": h, "seed_height": rx_seedheight(h), "next_seed_height": rx_seedheight(h + LAG)}
    for h in [0, 1, 2047, 2048, 2111, 2112, 2113, 2114, 4095, 4096, 4159, 4160, 4161, 4162,
              2_998_336, 2_998_337, 3_000_000]
]

print(json.dumps({
    "description": "Merged RandomX seed rule (multi-algo.md §8.2, ADR 0061) and Monero's "
                   "rx_seedheight, computed by tests/vectors/merged_seeds.py from the spec text. "
                   "K 6,144, U 360, S 3, G 128 (<=), 1,000-block lookback, eviction of the least "
                   "recently used live seed.",
    "params": {"K": K, "U": U, "S": S, "G": G, "lookback": LOOKBACK},
    "rx_seedheight": seedheights,
    "scenarios": scenarios,
}, indent=2))
