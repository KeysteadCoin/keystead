#!/usr/bin/env python3
"""Header v4 vectors (spec §4, §4.1; header-v4 §1) from a separate
implementation of the spec text, not from Keystead's code.

    python -I tests/vectors/header_v4.py > tests/vectors/header_v4.json

Covers the 217-byte header encoding and hash, the stake-change leaf (with
its outpoint order), a merkle root carrying that leaf, and the three
genesis blocks (spec §8), rebuilt from their parameters.
"""

import hashlib
import json
import struct


def sha(b):
    return hashlib.sha256(b).digest()


def sha256d(b):
    return sha(sha(b))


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


def seq(start):
    # Non-uniform bytes, so a reversed, shifted or swapped field is caught.
    return bytes((start + 5 * i) % 256 for i in range(32))


def header_bytes(h):
    out = (u32(h["version"]) + bytes.fromhex(h["prev_hash"]) + bytes.fromhex(h["merkle_root"])
           + bytes.fromhex(h["filter_root"]) + bytes.fromhex(h["stake_root"])
           + bytes.fromhex(h["reserved"]) + u64(h["time"]) + u32(h["bits"])
           + bytes([h["algo"]]) + u64(h["nonce"]) + bytes.fromhex(h["extra"]))
    assert len(out) == 217
    return out


def header_case(name, **over):
    h = {
        "version": 4,
        "prev_hash": seq(1).hex(),
        "merkle_root": seq(2).hex(),
        "filter_root": seq(3).hex(),
        "stake_root": seq(4).hex(),
        "reserved": bytes(32).hex(),
        "time": 1_700_000_123,
        "bits": 0x1D00FFFF,
        "algo": 0,
        "nonce": 0x0102030405060708,
        "extra": bytes(32).hex(),
    }
    h.update(over)
    b = header_bytes(h)
    return {"name": name, "header": h, "encoding": b.hex(), "hash": sha256d(b).hex()}


def outpoint(n, vout=0):
    return {"txid": sha(bytes([n])).hex(), "vout": vout}


def outpoint_key(o):
    # Outpoint order: txid as 32 bytes, then vout as a number.
    return (bytes.fromhex(o["txid"]), o["vout"])


def op_list(ops):
    out = u32(len(ops))
    for o in sorted(ops, key=outpoint_key):
        out += bytes.fromhex(o["txid"]) + u32(o["vout"])
    return out


def change_case(name, spent, created, records=()):
    # Records: txids in block order, not sorted (delegation §5).
    records = list(records)
    leaf = tagged("KSTD/stake-change/v2", op_list(spent) + op_list(created)
                  + u32(len(records)) + b"".join(records))
    return {
        "name": name,
        "spent": spent,
        "created": created,
        "records": [r.hex() for r in records],
        "spent_order": [[o["txid"], o["vout"]] for o in sorted(spent, key=outpoint_key)],
        "created_order": [[o["txid"], o["vout"]] for o in sorted(created, key=outpoint_key)],
        "leaf": leaf.hex(),
    }


def merkle(leaves):
    level = [tagged("KSTD/merkle/leaf", h) for h in leaves]
    while len(level) > 1:
        nxt = []
        for i in range(0, len(level), 2):
            pair = level[i:i + 2]
            nxt.append(tagged("KSTD/merkle/node", pair[0] + pair[1]) if len(pair) == 2 else pair[0])
        level = nxt
    return level[0]


changes = [
    change_case("empty", [], []),
    change_case("one created", [], [outpoint(1)]),
    change_case("one spent", [outpoint(2, 3)], []),
    # Listed out of order; one txid with vouts 256 and 1: numeric order puts
    # 1 first, though its little-endian bytes sort after 256's.
    change_case("both, sorted", [outpoint(5), outpoint(4, 256), outpoint(4, 1)],
                [outpoint(7, 2), outpoint(6)]),
    # Two record transactions, kept in block order (the second txid sorts
    # first).
    change_case("records in block order", [], [], [sha(b"\x09"), sha(b"\x01")]),
]

def empty_registry():
    # Delegation §5: no nodes, no map entries, no tombstones; the epoch's
    # minimum self-stake (100 KSTD before anything is minted) and no active
    # node.
    lists = chunked("KSTD/sn-nodes/v1", []) + chunked("KSTD/sn-pending/v2", []) + chunked("KSTD/sn-tombs/v2", [])
    return tagged("KSTD/sn-registry/v2", lists + u64(100 * 100_000_000) + u32(0))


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


def empty_stake_root():
    # Spec §4.10 and delegation §5: no drawn stakes (zero top, total 0,
    # count 0), not active, an empty rest, nothing minted, an empty registry.
    rest = chunked("KSTD/stake-rest/v2", [])
    return tagged("KSTD/stake-root/v3", bytes(32) + u64(0) + u32(0) + bytes([0]) + rest + u32(0)
                  + u64(0) + empty_registry() + u32(0) + empty_ffg())


def target(bits):
    exp, mant = bits >> 24, bits & 0x7FFFFF
    return mant << (8 * (exp - 3)) if exp > 3 else mant >> (8 * (3 - exp))


# Genesis's filter has no items and chains onto zero; its root depends only
# on the zero parent, so it is the value block_filter.json pins (itself
# reproduced by a separate implementation of §4.5).
GENESIS_FILTER_ROOT = "45ea6c6d64f306c9c5de06bbb88173160440bb970bf1586eb1d336117cdac996"


# finality.md §3: the attestations and evidence leaves are in every block,
# after any extension leaf and before the votes leaf.
EMPTY_ATT = tagged("KSTD/ffg-attestations/v1", u32(0))
EMPTY_EV = tagged("KSTD/ffg-evidence/v1", u32(0))


def genesis(network, time, bits, nonce):
    # The one transaction: version 2, no inputs, no outputs, lock time 0.
    tx = u32(2) + u32(0) + u32(0) + u32(0)
    wtxid = tagged("KSTD/wtxid/v1", tx)
    empty_changes = tagged("KSTD/stake-change/v2", u32(0) + u32(0) + u32(0))
    votes = tagged("KSTD/votes/v1", u32(0))
    h = {
        "version": 4, "prev_hash": bytes(32).hex(),
        "merkle_root": merkle([wtxid, empty_changes, EMPTY_ATT, EMPTY_EV, votes]).hex(),
        "filter_root": GENESIS_FILTER_ROOT, "stake_root": empty_stake_root().hex(),
        "reserved": bytes(32).hex(), "time": time, "bits": bits, "algo": 0,
        "nonce": nonce, "extra": bytes(32).hex(),
    }
    b = header_bytes(h)
    hsh = sha256d(b)
    # Spec §4.3 rule 5: the hash, read as a big-endian integer, meets the target.
    assert int.from_bytes(hsh, "big") <= target(bits), network
    return {"network": network, "header": h, "hash": hsh.hex()}


wtxids = [seq(0x10), seq(0x20)]
changes_leaf = bytes.fromhex(changes[3]["leaf"])
votes_leaf = tagged("KSTD/votes/v1", u32(0))

print(json.dumps({
    "description": "Header v4 (spec §4, §4.1, header-v4 §1) computed by tests/vectors/header_v4.py, "
                   "a separate implementation of the spec text. Headers: fields, 217-byte encoding, "
                   "hash (double SHA-256). Genesis: each network's header rebuilt from its time, bits and nonce, with its hash. Stake-change leaves: lists as given, their sorted order, "
                   "the leaf. The merkle root is two wtxids, the 'both, sorted' leaf, the empty "
                   "attestations and evidence leaves (finality.md §3) and the empty votes leaf.",
    "headers": [
        header_case("all zero but version", prev_hash=bytes(32).hex(), merkle_root=bytes(32).hex(),
                    filter_root=bytes(32).hex(), stake_root=bytes(32).hex(), time=0, bits=0, nonce=0),
        header_case("typical"),
        header_case("signals set", version=4 | 1 << 8 | 1 << 20),
        # Encodings only: such a header decodes but is refused by the
        # contextual checks. `reserved` takes any value (ADR 0081).
        header_case("unknown algorithm 4 (refused)", algo=4),
        header_case("non-zero extra (refused)", extra=seq(9).hex()),
        header_case("non-zero reserved (any value, ADR 0081)", reserved=seq(11).hex()),
    ],
    "stake_changes": changes,
    "empty_stake_root": empty_stake_root().hex(),
    "genesis": [
        genesis("mainnet", 1_798_131_600, 0x1D00FFFF, 387_171_213),
        genesis("testnet", 1_791_849_600, 0x1E00FFFF, 10_378_553),
        genesis("regtest", 1_791_849_600, 0x207FFFFF, 1),
    ],
    "merkle": {
        "wtxids": [w.hex() for w in wtxids],
        "stake_change_leaf": changes_leaf.hex(),
        "votes_leaf": votes_leaf.hex(),
        "root": merkle(wtxids + [changes_leaf, EMPTY_ATT, EMPTY_EV, votes_leaf]).hex(),
    },
}, indent=2))
