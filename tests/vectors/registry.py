#!/usr/bin/env python3
"""Service-node registry vectors (delegation §5) from a separate
implementation of the spec text, not from Keystead's code.

    python -I tests/vectors/registry.py > tests/vectors/registry.json

Each case writes out a registry in full (nodes with every field, the
delegation map, tombstones, the epoch's figures) and gives the registry
commitment and node count that the stake root commits.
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


def u8(n):
    return bytes([n])


def u16(n):
    return struct.pack("<H", n)


def u32(n):
    return struct.pack("<I", n)


def u64(n):
    return struct.pack("<Q", n)


def lst(b):
    return u32(len(b)) + b


COIN = 100_000_000


def key(n):
    # A compressed-key-shaped value; the commitment doesn't check points.
    return bytes([0x02 + n % 2]) + bytes((n * 13 + i) % 256 for i in range(32))


def lock(n):
    return bytes((0x50 + n + 7 * i) % 256 for i in range(32))


def outpoint(n, vout=0):
    return {"txid": sha(b"stake" + bytes([n])).hex(), "vout": vout}


def node_leaf(n):
    # The layout of delegation §5's node_leaf, field by field.
    b = u8(0) + bytes.fromhex(n["node_key"]) + u32(n["seq"]) + bytes.fromhex(n["reward_lock"])
    b += u16(n["commission"]) + u32(n["services"]) + lst(bytes.fromhex(n["address"]))
    f = n["pending_fields"]
    if f is None:
        b += u8(0)
    else:
        b += u8(1) + bytes.fromhex(f["reward_lock"]) + u32(f["services"]) + lst(bytes.fromhex(f["address"]))
    c = n["pending_commission"]
    b += u8(0) if c is None else u8(1) + u16(c["commission"]) + u64(c["from"])
    b += u8(n["new"]) + u8(n["retiring"]) + u8(n["active"]) + u64(n["met_min"])
    g = n["grace_until"]
    b += u8(0) if g is None else u8(1) + u64(g)
    b += u8(n["inactive_epochs"]) + u32(n["seats"]) + u32(n["carried"])
    b += u8(n["degraded"]) + u8(n["degraded_epochs"])
    return tagged("KSTD/sn-node/v1", b)


def entry_bytes(e):
    # Delegation §5: current (zero for none), a flag (0 none, 1 a node,
    # 2 a revocation) and the pending key (zero unless a node).
    zero = bytes(33)
    current = bytes.fromhex(e["current"]) if e["current"] else zero
    p = e["pending"]
    if p is None:
        flag, pend = 0, zero
    elif p == "revoke":
        flag, pend = 2, zero
    else:
        flag, pend = 1, bytes.fromhex(p)
    return u32(e["seq"]) + current + u8(flag) + pend


def outpoint_key(o):
    return (bytes.fromhex(o["txid"]), o["vout"])


def registry(nodes, entries, tombs, min_self_stake, active_count):
    nodes = sorted(nodes, key=lambda n: bytes.fromhex(n["node_key"]))
    entries = sorted(entries, key=lambda e: outpoint_key(e["stake"]))
    tombs = sorted(tombs, key=lambda t: bytes.fromhex(t["node_key"]))
    pending = [bytes.fromhex(e["stake"]["txid"]) + u32(e["stake"]["vout"]) + entry_bytes(e) for e in entries]
    tomb_items = [bytes.fromhex(t["node_key"]) + u32(t["seq"]) for t in tombs]
    pre = (chunked("KSTD/sn-nodes/v1", [node_leaf(n) for n in nodes])
           + chunked("KSTD/sn-pending/v2", pending) + chunked("KSTD/sn-tombs/v2", tomb_items)
           + u64(min_self_stake) + u32(active_count))
    return tagged("KSTD/sn-registry/v2", pre).hex(), len(nodes)


def node(n, **over):
    out = {
        "node_key": key(n).hex(), "seq": 1, "reward_lock": lock(n).hex(), "commission": 500,
        "services": 0, "address": b"", "pending_fields": None, "pending_commission": None,
        "new": 0, "retiring": 0, "active": 1, "met_min": 100 * COIN, "grace_until": None,
        "inactive_epochs": 0, "seats": 0, "carried": 0, "degraded": 0, "degraded_epochs": 0,
    }
    out["address"] = b"10.0.0.%d:39333" % n
    out.update(over)
    out["address"] = out["address"].hex() if isinstance(out["address"], bytes) else out["address"]
    return out


def case(name, nodes=(), entries=(), tombs=(), min_self_stake=100 * COIN, active_count=0):
    root, count = registry(list(nodes), list(entries), list(tombs), min_self_stake, active_count)
    return {"name": name, "nodes": list(nodes), "entries": list(entries), "tombs": list(tombs),
            "min_self_stake": min_self_stake, "active_count": active_count,
            "registry": root, "count": count}


cases = [
    case("empty"),
    case("one active node", [node(1)], active_count=1),
    case("every optional field set",
         [node(2, seq=4, pending_fields={"reward_lock": lock(9).hex(), "services": 7,
                                          "address": b"new.example:1".hex()},
                pending_commission={"commission": 1000, "from": 160}, new=1, retiring=1,
                active=0, grace_until=9, inactive_epochs=2, seats=6, carried=0,
                degraded=1, degraded_epochs=2)],
         min_self_stake=101 * COIN),
    case("nodes, delegations, tombstones and figures",
         [node(3), node(4, commission=0, seats=4, carried=1), node(1, services=3)],
         [{"stake": outpoint(1), "seq": 1, "current": key(3).hex(), "pending": None},
          {"stake": outpoint(2), "seq": 2, "current": None, "pending": key(4).hex()},
          {"stake": outpoint(3), "seq": 3, "current": key(4).hex(), "pending": "revoke"},
          {"stake": outpoint(4), "seq": 5, "current": None, "pending": None},
          # One txid, vouts 256 and 1: numeric order puts 1 first.
          {"stake": outpoint(5, 256), "seq": 1, "current": key(1).hex(), "pending": key(3).hex()},
          {"stake": outpoint(5, 1), "seq": 1, "current": None, "pending": None}],
         [{"node_key": key(7).hex(), "seq": 3}, {"node_key": key(6).hex(), "seq": 1}],
         min_self_stake=250 * COIN, active_count=3),
]

print(json.dumps({
    "description": "Service-node registry commitments (delegation §5) computed by "
                   "tests/vectors/registry.py, a separate implementation of the spec text. Each "
                   "case lists the nodes in full, the delegation map, the tombstones and the "
                   "epoch's figures, and gives the registry hash and node count.",
    "cases": cases,
}, indent=1))
