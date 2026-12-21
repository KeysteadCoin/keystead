#!/usr/bin/env python3
"""Vectors for the multi-algorithm rules (docs/spec/multi-algo.md revision 3,
§6.1, §7, §8.1), computed from the spec's formulas independently of the
Rust code (crates/consensus/src/multi.rs). Standard library only, fixed
seed:

    python tests/vectors/multi_algo.py > tests/vectors/multi_algo.json

Each case is a block's ancestry (its height, the algorithms of its last 100
ancestors, and each algorithm's last blocks with their heights) and the
results: each algorithm's next bits (mainnet), whether the cap is in force
and which algorithms would break it, and the relative work of a block of
each algorithm at a given bits. Seed heights are separate rows.
"""

import json
import random

ALGO_SPACING = 240
LWMA_N = 60
POW_LIMITS = [0x1D00FFFF, 0x1E0FFFFF, 0x1F00FFFF, 0x1F00FFFF]  # mainnet, §10
# Each lane's first 11 blocks (§7, §10; owner 2026-12-18): mainnet.
START_BITS = [0x1A6A4796, 0x1C567089, 0x1E29410C, 0x1D01FD08]
START_HOLD = 11  # a lane's first 11 blocks are at its starting bits (§7)
WARMUP_STEP = 4  # mainnet: through a lane's first 61 blocks, at most 4x per block (§7)
REF_WINDOW = 101
GRACE, SPAN = 25, 75
CAP_WINDOW, CAP_LIMIT, CAP_ALGOS, CAP_BLOCKS = 100, 40, 3, 10
SEED_EPOCH, SEED_LAG = 2048, 64


def target(bits):
    """Compact bits to a target (consensus.md §5; the inputs here are valid)."""
    size, word = bits >> 24, bits & 0x007FFFFF
    return word >> (8 * (3 - size)) if size <= 3 else word << (8 * (size - 3))


def compact(t):
    size = (t.bit_length() + 7) // 8
    word = (t << (8 * (3 - size))) if size <= 3 else (t >> (8 * (size - 3)))
    word &= 0xFFFFFFFF
    if word & 0x00800000:
        word >>= 8
        size += 1
    return word | (size << 24)


def work(bits):
    return (1 << 256) // (target(bits) + 1)


def next_bits(samples, a):
    """§7: the lane's starting bits (never easier than its limit) with
    fewer than START_HOLD of its blocks; otherwise LWMA."""
    if len(samples) < START_HOLD:
        start, limit = START_BITS[a], POW_LIMITS[a]
        return start if target(start) <= target(limit) else limit
    bits = lwma(samples, POW_LIMITS[a])
    if len(samples) > LWMA_N:
        return bits
    # Warm-up: within 4x of the lane's previous block's target, either
    # way, and never easier than the limit.
    prev = target(samples[-1][1])
    hardest = max(prev // WARMUP_STEP, 1)
    easiest = min(prev * WARMUP_STEP, target(POW_LIMITS[a]))
    t = target(bits)
    if t < hardest:
        return compact(hardest)
    if t > easiest:
        return compact(easiest)
    return bits


def lwma(samples, limit_bits):
    """LWMA-1 over the last 61 samples (time, bits) at 240 s (§7)."""
    s = samples[-(LWMA_N + 1):]
    if len(s) < 2:
        return limit_bits
    n = len(s) - 1
    weighted, tsum, prev = 0, 0, s[0][0]
    for i in range(1, n + 1):
        t = max(s[i][0], prev + 1)
        weighted += min(t - prev, 6 * ALGO_SPACING) * i
        prev = t
        tsum += target(s[i][1])
    nxt = tsum * weighted // (n * ALGO_SPACING * (n * (n + 1) // 2))
    nxt = min(nxt, target(limit_bits))
    if nxt == 0:
        nxt = 1
    return compact(nxt)


def isqrt(n):
    if n == 0:
        return 0
    x = 1 << ((n.bit_length() + 1) // 2)
    while True:
        y = (x + n // x) // 2
        if y >= x:
            return x
        x = y


def relative_work(algo, bits, height, histories):
    refs = []
    for b in range(4):
        ref0 = work(POW_LIMITS[b])
        samples, last_height = histories[b]
        figures = [work(sb) for (_, sb) in samples[-REF_WINDOW:]]
        if b == algo:
            figures.append(work(bits))
            age = 0
        else:
            age = None if last_height is None else height - last_height
        if age is None:
            refs.append(ref0)
            continue
        figures = figures[-REF_WINDOW:]
        allv = sorted(figures + [ref0] * (REF_WINDOW - len(figures)))
        m = allv[(REF_WINDOW - 1) // 2]
        decay = 0 if age <= GRACE else min(age - GRACE, SPAN)
        refs.append(max(m - m * decay // SPAN, ref0))
    g = isqrt(isqrt(refs[0] * refs[1]) * isqrt(refs[2] * refs[3]))
    return min(g * work(bits) // refs[algo], g)


def cap_in_force(window):
    w = window[-CAP_WINDOW:]
    return sum(1 for a in range(4) if w.count(a) >= CAP_BLOCKS) >= CAP_ALGOS


def breaks_cap(algo, window):
    return cap_in_force(window) and 1 + window[-(CAP_WINDOW - 1):].count(algo) > CAP_LIMIT


def seed_height(h):
    return 0 if h <= SEED_EPOCH + SEED_LAG else (h - SEED_LAG - 1) & ~(SEED_EPOCH - 1)


def random_bits(rng, algo):
    """A bits value between the limit and 2^40 times harder."""
    t = target(POW_LIMITS[algo]) >> rng.randrange(0, 40)
    return compact(max(t, 1))


def case(rng, height, counts, ages, window, jitter):
    histories = []
    for a in range(4):
        n, age = counts[a], ages[a]
        if n == 0:
            histories.append(([], None))
            continue
        last = height - age
        base = rng.choice([random_bits(rng, a) for _ in range(3)])
        samples = []
        t = 1_700_000_000
        for i in range(n):
            t += max(1, int(ALGO_SPACING * rng.choice(jitter)))
            bits = base if rng.random() < 0.7 else random_bits(rng, a)
            samples.append((t, bits))
        histories.append((samples, last))
    bits_for = [random_bits(rng, a) for a in range(4)]
    return {
        "height": height,
        "window": window,
        "algos": [{"samples": [[t, b] for (t, b) in s], "last_height": lh} for (s, lh) in histories],
        "next_bits": [next_bits(histories[a][0], a) for a in range(4)],
        "cap_in_force": cap_in_force(window),
        "breaks_cap": [breaks_cap(a, window) for a in range(4)],
        "block_bits": bits_for,
        "relative_work": [hex(relative_work(a, bits_for[a], height, histories)) for a in range(4)],
    }


def warm_case(rng, n, gamed):
    """§7's warm-up: each lane's own chain of `n` blocks from its first, each
    at the bits the rules gave it, 36 s apart (a lane well above its start);
    with `gamed`, the first stamped 359 s ahead (inside the future limit),
    so the next honest stamps are forced up to it."""
    histories = []
    for a in range(4):
        samples = []
        t = 1_700_000_000
        for i in range(n):
            bits = next_bits(samples, a)
            t += 36
            stamp = t + 359 if (gamed and i == 0) else t
            samples.append((stamp, bits))
        histories.append((samples, 9_300 - 1 - a))
    window = [i % 4 for i in range(min(4 * n, 100))]
    bits_for = [random_bits(rng, a) for a in range(4)]
    return {
        "height": 9_300,
        "window": window,
        "algos": [{"samples": [[t, b] for (t, b) in s], "last_height": lh} for (s, lh) in histories],
        "next_bits": [next_bits(histories[a][0], a) for a in range(4)],
        "cap_in_force": cap_in_force(window),
        "breaks_cap": [breaks_cap(a, window) for a in range(4)],
        "block_bits": bits_for,
        "relative_work": [hex(relative_work(a, bits_for[a], 9_300, histories)) for a in range(4)],
    }


def main():
    rng = random.Random(0x4B53)
    cases = []
    jitters = [[1.0], [0.5, 1, 2], [0.01, 6, 9], [3, 7]]
    shapes = [
        # (sample counts, ages): padding, the median moving, fade edges.
        ([0, 0, 0, 0], [0, 0, 0, 0]),
        ([1, 0, 0, 0], [1, 0, 0, 0]),
        ([2, 2, 2, 2], [1, 2, 3, 4]),
        ([50, 51, 52, 101], [1, 25, 26, 99]),
        ([101, 101, 101, 101], [100, 101, 125, 200]),
        ([150, 30, 0, 61], [1, 2, 0, 3]),
        ([61, 61, 61, 61], [1, 2, 3, 4]),
    ]
    for counts, ages in shapes:
        for jitter in jitters:
            height = 5_000 + rng.randrange(0, 1_000)
            window = [rng.randrange(0, 4) for _ in range(rng.choice([0, 10, 60, 100]))]
            cases.append(case(rng, height, counts, ages, window, jitter))
    # The cap at its edges: exactly 40 of one algorithm in the last 99.
    for heavy in (39, 40, 41):
        for others in ([10, 10, 0], [10, 9, 0], [30, 20, 10]):
            window = [0] * heavy + [1] * others[0] + [2] * others[1] + [3] * others[2]
            window = ([3] * max(0, 99 - len(window)) + window)[-99:]
            window = [1] + window  # the 100th ancestor, outside the last 99
            cases.append(case(rng, 9_000, [61, 61, 61, 61], [1, 2, 3, 4], window, [1.0]))
    # Only the oldest of the 100 ancestors decides activation: algorithm 2
    # has its tenth there (in force), or not (not in force).
    for oldest in (2, 0):
        window = [oldest] + [2] * 9 + [0] * 45 + [1] * 45
        cases.append(case(rng, 9_100, [61, 61, 61, 61], [1, 2, 3, 4], window, [1.0]))
    # The limit counts the block and its last 99 ancestors, not the 100th:
    # 39 or 40 of algorithm 0 among the last 99, with the 100th also 0.
    for zeros in (39, 40):
        window = [0] + [0] * zeros + [1] * 30 + [2] * (99 - zeros - 30)
        cases.append(case(rng, 9_200, [61, 61, 61, 61], [1, 2, 3, 4], window, [1.0]))
    # The warm-up's edges (§7): the hold (10 to 13 blocks) and the step
    # limit (60 to 62), honest and with the first block stamped ahead.
    for count in (10, 11, 12, 13, 20, 60, 61, 62):
        for gamed in (False, True):
            cases.append(warm_case(rng, count, gamed))
    seeds = [[h, seed_height(h)] for h in
             [0, 1, 2048, 2112, 2113, 2114, 4096, 4160, 4161, 4162, 6208, 6209, 1_000_000]]
    print(json.dumps({
        "_note": "Generated by tests/vectors/multi_algo.py from multi-algo.md revision 3 with the starting bits of 2026-12-18, mainnet parameters",
        "cases": cases,
        "seed_heights": seeds,
    }, indent=0))


if __name__ == "__main__":
    main()
