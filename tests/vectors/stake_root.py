#!/usr/bin/env python3
"""Stake-root vectors (spec §4.10, header-v4 §3, delegation §5: leaf and
root v2) from a separate implementation of the spec text, not from
Keystead's code.

    python -I tests/vectors/stake_root.py > tests/vectors/stake_root.json

Each stake is written out in full in the JSON (outpoint, height, amount,
lock, vote key, reward lock, and its voter key, commission and node reward
lock), so implementations read the same inputs. The root's minted total and
registry commitment are inputs too (the registry has its own vectors).
"""

import hashlib
import json
import struct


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


def stake(n, vout=0, kstd=None, height=None, node=None, commission=0):
    vote_key = bytes([0x02]) + bytes((n * 7 + i) % 256 for i in range(32))
    out = {
        "txid": sha(bytes([n])).hex(),
        "vout": vout,
        "height": 100 + n if height is None else height,
        "amount": (n * 10 if kstd is None else kstd) * 100_000_000,
        # Non-uniform bytes, so a reversed or shifted field is caught.
        "lock": bytes((0x40 + n + i) % 256 for i in range(32)),
        "vote_key": vote_key,
        "reward_lock": bytes((0x80 + n + 3 * i) % 256 for i in range(32)),
        # Undelegated: its own key, no commission, a zero node lock.
        "voter_key": vote_key,
        "commission": 0,
        "node_reward_lock": bytes(32),
        # Finality (finality.md section 2): the leaf commits the whole output.
        "ffg_key": bytes([0xA0 + n % 16]) + bytes((n * 5 + i) % 256 for i in range(47)),
        "deposit_sig": bytes((0x30 + n + 2 * i) % 256 for i in range(96)),
    }
    if node is not None:
        out["voter_key"] = bytes([0x03]) + bytes((node * 11 + i) % 256 for i in range(32))
        out["commission"] = commission
        out["node_reward_lock"] = bytes((0xC0 + node + 5 * i) % 256 for i in range(32))
    return out


def outpoint_key(s):
    # Outpoint order: txid as 32 bytes, then vout as a number (not the
    # little-endian bytes of the encoding).
    return (bytes.fromhex(s["txid"]), s["vout"])


def leaf(s):
    data = (bytes.fromhex(s["txid"]) + u32(s["vout"]) + u32(s["height"]) + u64(s["amount"])
            + s["lock"] + s["vote_key"] + s["reward_lock"]
            + s["voter_key"] + struct.pack("<H", s["commission"]) + s["node_reward_lock"]
            + s["ffg_key"] + s["deposit_sig"])
    return tagged("KSTD/stake-leaf/v3", data)


def node(l, r):
    return tagged("KSTD/stake-node/v1", l[0] + u64(l[1]) + r[0] + u64(r[1]))


def parent(level):
    out = []
    for i in range(0, len(level), 2):
        if i + 1 < len(level):
            out.append((node(level[i], level[i + 1]), level[i][1] + level[i + 1][1]))
        else:
            out.append(level[i])
    return out


def top(leaves):
    if not leaves:
        return bytes(32), 0
    level = leaves
    while len(level) > 1:
        level = parent(level)
    return level[0]


def branch(leaves, index):
    steps, level = [], leaves
    while len(level) > 1:
        sib = index ^ 1
        if sib < len(level):
            steps.append({"hash": level[sib][0].hex(), "sum": level[sib][1]})
        level = parent(level)
        index //= 2
    return steps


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


def root(drawn, rest, active, minted, registry, registry_count, ffg):
    drawn = sorted(drawn, key=outpoint_key)
    rest = sorted(rest, key=outpoint_key)
    leaves = [(leaf(s), s["amount"]) for s in drawn]
    t, total = top(leaves)
    rest_hash = chunked("KSTD/stake-rest/v2", [leaf(s) for s in rest])
    preimage = (t + u64(total) + u32(len(drawn)) + bytes([1 if active else 0]) + rest_hash
                + u32(len(rest)) + u64(minted) + registry + u32(registry_count) + ffg)
    out = {
        "top": t.hex(), "total": total, "count": len(drawn), "active": active,
        "rest": rest_hash.hex(), "rest_count": len(rest),
        "root": tagged("KSTD/stake-root/v3", preimage).hex(),
        "drawn_order": [[s["txid"], s["vout"]] for s in drawn],
    }
    out["branches"] = [
        {"index": i, "offset": sum(l[1] for l in leaves[:i]), "steps": branch(leaves, i)}
        for i in range(len(leaves))
    ]
    return out


def show(s):
    return {k: (v.hex() if isinstance(v, bytes) else v) for k, v in s.items()}


# Any 32 bytes stand in for the registry hash here.
REGISTRY = sha(b"registry")


def case(name, drawn, rest=(), active=True, minted=0, registry=REGISTRY, registry_count=0, ffg=None):
    ffg = empty_ffg() if ffg is None else ffg
    return {"name": name, "drawn": [show(s) for s in drawn], "rest": [show(s) for s in rest],
            "active": active, "minted": minted, "registry": registry.hex(),
            "registry_count": registry_count, "ffg": ffg.hex(),
            "expected": root(list(drawn), list(rest), active, minted, registry, registry_count, ffg)}


cases = [case("empty, not active", [], active=False)]
for n in (1, 2, 3, 5, 8):
    cases.append(case("%d stakes" % n, [stake(i) for i in range(1, n + 1)]))
cases += [
    # One txid, vouts 1 and 256: numeric order puts 1 first, though its
    # little-endian bytes (01 00 00 00) sort after 256's (00 01 00 00).
    case("vout 1 before vout 256", [stake(9, vout=256), stake(9, vout=1)]),
    case("20 eligible, 5 sitting out: count 15, active",
         [stake(i) for i in range(1, 16)], [stake(i) for i in range(16, 21)]),
    case("rest: maturing only", [stake(i) for i in range(1, 4)], [stake(30, height=5000)]),
    case("rest: maturing and sitting out", [stake(i) for i in range(1, 4)],
         [stake(30, height=5000), stake(4)]),
    case("drawn while voting isn't possible", [stake(i) for i in range(1, 4)], active=False),
    case("delegated: two to one node at 10%, one at 0.5%, minted and a registry",
         [stake(1, node=7, commission=1000), stake(2), stake(3, node=7, commission=1000),
          stake(4, node=8, commission=50)],
         [stake(5, node=7, commission=1000, height=5000)],
         minted=123_456_789_012, registry_count=2),
    case("a finality state other than genesis's", [stake(1), stake(2)], ffg=sha(b"ffg")),
]

# ADR 0082: lists committed in chunks of 1,024, at the boundaries; item
# i is i as a u32, little-endian.
chunked_lists = [{"count": n, "hash": chunked("KSTD/stake-rest/v2", [u32(i) for i in range(n)]).hex()}
                 for n in [0, 1, 1023, 1024, 1025, 2048, 2049, 3000]]

print(json.dumps({
    "description": "Stake roots (spec §4.10, header-v4 §3) computed by tests/vectors/stake_root.py, "
                   "a separate implementation of the spec text. Each case lists its drawn stakes and "
                   "rest stakes in full; 'expected' gives the preimage fields, the root, the drawn "
                   "set's outpoint order, and every leaf's branch and offset.",
    "cases": cases,
    "chunked_lists": chunked_lists,
}, indent=2))
