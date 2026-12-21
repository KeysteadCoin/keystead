#!/usr/bin/env python3
"""Period-derivation vectors (header-v4 §3, §4.4 steps 4, 5 and 7; spec
§4.6, §4.10) from a separate implementation of the spec text, not from
Keystead's code.

    python -I tests/vectors/period_derivation.py > tests/vectors/period_derivation.json

A sequence of voter periods on regtest. For each period's first block E,
the unspent stakes U (written out in full) give: which are eligible at the
target period E + voter_period, whether voting is active, the drawn set,
the rest, and the stake root. Stakes mature, arrive and leave across the
sequence, so eligibility edges and the active threshold are crossed.
Nobody sits out for absence here (absence has its own vectors,
voting_fixes.json).

Root v2 (delegation §5): no stake is delegated, so each leaf's voter is its
own key; nobody registers, so the registry is empty; each case derives from
an empty previous state with nothing minted, over a window of blocks with
no votes, so the minted total at E is the full PoW share of blocks
E - voter_period + 1 to E - 1 (the window's first block's issuance belongs
to the previous state, here zero).
"""

import hashlib
import json
import struct

# Regtest parameters (consensus params.rs, as the spec names them).
VOTER_PERIOD = 10
EPOCH_LENGTH = 20
STAKE_AGE = 20
MIN_VOTING_STAKES = 3
VOTING_START_HEIGHT = 0
INITIAL_SUBSIDY = 499_429_223
HALVING_INTERVAL = 150
COIN = 100_000_000


def sha(b):
    return hashlib.sha256(b).digest()


def tagged(tag, data):
    t = sha(tag.encode())
    return sha(t + t + data)


def chunked(name, items):
    # ADR 0082: a list commits its count and the hash of each run of
    # 1,024 items' encodings: Tagged(name, count:u32 | chunk ...), each
    # chunk Tagged(name with "-chunk" before its version, then "/v1",
    # items ...).
    base = name.rsplit("/", 1)[0]
    chunks = [tagged("%s-chunk/v1" % base, b"".join(items[i:i + 1024]))
              for i in range(0, len(items), 1024)]
    return tagged(name, u32(len(items)) + b"".join(chunks))


def u32(n):
    return struct.pack("<I", n)


def u64(n):
    return struct.pack("<Q", n)


# Spec §4.6: voting is possible for a period past epoch 0 and from the
# network's voting start.
def voting_possible(height):
    epoch_start = height // EPOCH_LENGTH * EPOCH_LENGTH
    period_start = height // VOTER_PERIOD * VOTER_PERIOD
    return epoch_start != 0 and period_start >= VOTING_START_HEIGHT


# header-v4 §2: the snapshot for the period starting at `target` is fixed
# at the first block of the period before.
def snapshot_fixed_at(target):
    period = target // VOTER_PERIOD * VOTER_PERIOD
    if not voting_possible(target) or period < 2 * VOTER_PERIOD:
        return None
    return period - VOTER_PERIOD


def eligible(stake, target):
    return target >= stake["height"] + STAKE_AGE


def stake(n, height, kstd=None, vout=0):
    return {
        "txid": sha(b"stake" + bytes([n])).hex(),
        "vout": vout,
        "height": height,
        "amount": (10 + n if kstd is None else kstd) * 100_000_000,
        "lock": bytes((0x40 + n + i) % 256 for i in range(32)).hex(),
        "vote_key": (bytes([0x02]) + bytes((n * 7 + i) % 256 for i in range(32))).hex(),
        "reward_lock": bytes((0x80 + n + 3 * i) % 256 for i in range(32)).hex(),
        "ffg_key": (bytes([0xA0 + n % 16]) + bytes((n * 5 + i) % 256 for i in range(47))).hex(),
        "deposit_sig": bytes((0x30 + n + 2 * i) % 256 for i in range(96)).hex(),
    }


def key(s):
    return (bytes.fromhex(s["txid"]), s["vout"])


def leaf(s):
    # Not delegated: voter key = vote key, commission 0, zero node lock.
    data = (bytes.fromhex(s["txid"]) + u32(s["vout"]) + u32(s["height"]) + u64(s["amount"])
            + bytes.fromhex(s["lock"]) + bytes.fromhex(s["vote_key"]) + bytes.fromhex(s["reward_lock"])
            + bytes.fromhex(s["vote_key"]) + struct.pack("<H", 0) + bytes(32)
            + bytes.fromhex(s["ffg_key"]) + bytes.fromhex(s["deposit_sig"]))
    return tagged("KSTD/stake-leaf/v3", data)


# Spec §6: the subsidy halves every HALVING_INTERVAL blocks; genesis pays
# nothing. §7: the PoW share is 70%, rounded down.
def pow_share(h):
    subsidy = 0 if h == 0 else INITIAL_SUBSIDY >> (h // HALVING_INTERVAL)
    return subsidy * 70 // 100


def minted_at(e):
    # No block in the window is voted on, so each issues its full PoW share.
    return sum(pow_share(h) for h in range(e - VOTER_PERIOD + 1, e))


def empty_registry():
    # Delegation §5: no nodes, no delegations, no tombstones; the epoch's
    # minimum self-stake, clamp(minted * 5 / 10,000, 100, 10,000 KSTD),
    # is 100 KSTD at these totals, and no node is active.
    lists = chunked("KSTD/sn-nodes/v1", []) + chunked("KSTD/sn-pending/v2", []) + chunked("KSTD/sn-tombs/v2", [])
    return tagged("KSTD/sn-registry/v2", lists + u64(100 * COIN) + u32(0))


def node(l, r):
    return tagged("KSTD/stake-node/v1", l[0] + u64(l[1]) + r[0] + u64(r[1]))


def top(leaves):
    if not leaves:
        return bytes(32), 0
    level = leaves
    while len(level) > 1:
        nxt = []
        for i in range(0, len(level), 2):
            if i + 1 < len(level):
                nxt.append((node(level[i], level[i + 1]), level[i][1] + level[i + 1][1]))
            else:
                nxt.append(level[i])
        level = nxt
    return level[0]


def empty_ffg():
    # finality.md §14: the genesis finality state. Nothing on, the three
    # checkpoints (epoch 0, zero hash as phase0's genesis checkpoints,
    # frontier 0), no bits, nothing burned or credited, frontiers 0, and
    # five empty lists.
    cp = u64(0) + bytes(32) + u32(0)
    lists = b"".join(chunked("KSTD/ffg-%s/v2" % n, [])
                     for n in ("validators", "stakes", "unbonding", "proven", "banned"))
    return tagged("KSTD/ffg-state/v1", bytes(3) + cp + cp + bytes(1) + cp
                  + u64(0) * 5 + u32(0) * 3 + lists)  # burned, four credits (ADR 0078)


def root(drawn, rest, active, minted):
    drawn = sorted(drawn, key=key)
    rest = sorted(rest, key=key)
    t, total = top([(leaf(s), s["amount"]) for s in drawn])
    rest_hash = chunked("KSTD/stake-rest/v2", [leaf(s) for s in rest])
    pre = (t + u64(total) + u32(len(drawn)) + bytes([1 if active else 0]) + rest_hash + u32(len(rest))
           + u64(minted) + empty_registry() + u32(0) + empty_ffg())
    return tagged("KSTD/stake-root/v3", pre)


def derive(e, unspent):
    target = e + VOTER_PERIOD
    elig = sorted((s for s in unspent if eligible(s, target)), key=key)
    active = voting_possible(target) and len(elig) >= MIN_VOTING_STAKES
    # No absence in these vectors: the drawn set is every eligible stake.
    drawn = elig
    drawn_keys = {key(s) for s in drawn}
    rest = [s for s in unspent if key(s) not in drawn_keys]
    return {
        "e": e,
        "unspent": sorted(unspent, key=key),
        "eligible": len(elig),
        "active": active,
        "fixes_snapshot": snapshot_fixed_at(target) == e,
        "drawn": [[s["txid"], s["vout"]] for s in drawn],
        "rest_count": len(rest),
        "minted": minted_at(e),
        # The finality-state field, an input to the light client's
        # derivation (served with the period's pages, finality.md §14).
        "ffg": empty_ffg().hex(),
        "root": root(drawn, rest, active, minted_at(e)).hex(),
    }


# The stakes unspent at each E, with their creation heights. A stake is
# eligible at target t when t >= height + 20.
A, B, C, D = stake(1, 3), stake(2, 10), stake(3, 11), stake(4, 19)
E_ = stake(5, 25)
F, F_low = stake(6, 61, vout=256), stake(6, 61, vout=1)  # one txid: vout 1 sorts first
G = stake(7, 40, kstd=1_000)

sequence = [
    (10, [A]),                   # target 20: A not until 23; not active
    (20, [A, B, C]),             # target 30: A, and B exactly at 30; C misses by one (31): 2, not active
    (30, [A, B, C]),             # target 40: all three: active
    (40, [A, B, C, D, E_]),      # target 50: D (39) yes, E (45) yes
    (50, [B, C, D, E_, G]),      # A gone; target 60: G eligible exactly at 60
    (60, [C, D, E_, G]),         # B gone: four, active
    (70, [D, E_, G, F, F_low]),  # C gone; target 80: F and F_low (81) not yet: active, rest of two
    (80, [D, E_, F, F_low]),     # G gone; target 90: F and F_low eligible, vout 1 before 256
    (90, [F, F_low]),            # only two left: not active
]

cases = [derive(e, u) for e, u in sequence]
for c in cases:
    c["unspent"] = [dict(s) for s in c["unspent"]]

print(json.dumps({
    "description": "Period derivation on regtest (header-v4 §3, §4.4 steps 4, 5, 7; spec §4.6, §4.10), "
                   "computed by tests/vectors/period_derivation.py, a separate implementation of the "
                   "spec text. For each period's first block e: the unspent stakes in full, the count "
                   "eligible at e + voter_period, whether voting is active, whether e fixes a snapshot, "
                   "the drawn set in outpoint order, how many are in the rest, and the stake root. "
                   "No absence (see voting_fixes.json).",
    "params": {"network": "regtest", "voter_period": VOTER_PERIOD, "epoch_length": EPOCH_LENGTH,
               "stake_age": STAKE_AGE, "min_voting_stakes": MIN_VOTING_STAKES,
               "voting_start_height": VOTING_START_HEIGHT},
    "cases": cases,
}, indent=1))
