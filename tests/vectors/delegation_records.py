#!/usr/bin/env python3
"""Delegation record vectors (delegation.md §2, §2.1, §5; consensus.md §2,
§3, §3.2 rule 1) from a separate implementation of the spec text, not from
Keystead's code.

    python3 -I tests/vectors/delegation_records.py

writes tests/vectors/delegation_records.json beside this file (the run is
deterministic, so re-running it leaves the file unchanged).

Covers:
- transaction extension type 2, NodeRecord, for each action (register,
  update, retire), with boundary values: commission 0 and 1,000 (the most,
  10%), an empty and a 64-byte address, seq and expires at 0 and 2^32 - 1,
  an anchor with vout >= 256;
- transaction extension type 3, DelegationRecord, with one delegation, one
  revocation (a zero target) and the most entries (7);
- each record's signed message (node_msg, deleg_msg) under a network's
  magic and the transaction's first input, and a low-S compact ECDSA
  signature over it by the right key (node key, or the stake's vote key);
- a version 3 transaction carrying both types: its stripped and full
  encodings, txid, wtxid, and the stake-change leaf listing it;
- malformed records that must be refused (every §2.1 rule that the bytes
  alone can break, plus truncation and trailing bytes), and a record in a
  coinbase.

The elliptic-curve code below exists only to make test signatures and
public keys. It is not used by Keystead.
"""

import hashlib
import hmac
import json
import os
import struct

# --- encoding (consensus.md §2) ---------------------------------------------


def sha(b):
    return hashlib.sha256(b).digest()


def tagged(tag, data):
    t = sha(tag.encode())
    return sha(t + t + data)


def u8(n):
    return bytes([n])


def u16(n):
    # §2 lists u8, u32 and u64; u16 (the commission) is fixed width,
    # little-endian, like them.
    return struct.pack("<H", n)


def u32(n):
    return struct.pack("<I", n)


def u64(n):
    return struct.pack("<Q", n)


def lst(items):
    # A list: u32 count, then the items.
    return u32(len(items)) + b"".join(items)


def byte_list(b):
    return u32(len(b)) + b


MAGIC = {"mainnet": b"KSTM", "testnet": b"KSTT", "regtest": b"KSTR"}

# --- secp256k1, for test keys and signatures only ---------------------------

P = 2**256 - 2**32 - 977
N = 0xFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFEBAAEDCE6AF48A03BBFD25E8CD0364141
G = (0x79BE667EF9DCBBAC55A06295CE870B07029BFCDB2DCE28D959F2815B16F81798,
     0x483ADA7726A3C4655DA4FBFC0E1108A8FD17B448A68554199C47D08FFB10D4B8)


def point_add(a, b):
    if a is None:
        return b
    if b is None:
        return a
    if a[0] == b[0] and (a[1] + b[1]) % P == 0:
        return None
    if a == b:
        m = 3 * a[0] * a[0] * pow(2 * a[1], -1, P) % P
    else:
        m = (b[1] - a[1]) * pow(b[0] - a[0], -1, P) % P
    x = (m * m - a[0] - b[0]) % P
    return (x, (m * (a[0] - x) - a[1]) % P)


def point_mul(k, pt=G):
    out = None
    while k:
        if k & 1:
            out = point_add(out, pt)
        pt = point_add(pt, pt)
        k >>= 1
    return out


def compress(pt):
    return bytes([2 + (pt[1] & 1)]) + pt[0].to_bytes(32, "big")


def secret(label):
    return int.from_bytes(sha(b"delegation vector key " + label.encode()), "big") % N


def pubkey(label):
    return compress(point_mul(secret(label)))


def sign(label, digest):
    # Compact r || s, s low (the verifier accepts only low-S, as for
    # votes). The nonce is any secret, deterministic value; verification
    # doesn't depend on how it was chosen.
    d = secret(label)
    z = int.from_bytes(digest, "big")
    k = int.from_bytes(hmac.new(d.to_bytes(32, "big"), digest, hashlib.sha256).digest(), "big") % N
    r = point_mul(k)[0] % N
    s = pow(k, -1, N) * (z + r * d) % N
    if s > N // 2:
        s = N - s
    assert r and s
    # Check it with the textbook verification equation.
    w = pow(s, -1, N)
    q = point_mul(d)
    x = point_add(point_mul(z * w % N), point_mul(r * w % N, q))[0] % N
    assert x == r
    return r.to_bytes(32, "big") + s.to_bytes(32, "big")


def not_a_point():
    # 0x02 | x for the smallest x with no y on the curve (x^3 + 7 is not
    # a square mod p).
    x = 1
    while pow((x ** 3 + 7) % P, (P - 1) // 2, P) == 1:
        x += 1
    return bytes([2]) + x.to_bytes(32, "big")


# --- records (delegation.md §2) ---------------------------------------------


def outpoint(o):
    return bytes.fromhex(o["txid"]) + u32(o["vout"])


def op(label, vout):
    return {"txid": sha(label.encode()).hex(), "vout": vout}


def lock(n):
    return bytes((0x31 * n + 5 * i) % 256 for i in range(32)).hex()


ACTIONS = {"register": 0, "update": 1, "retire": 2}


def node_body(r):
    return (u8(ACTIONS[r["action"]]) + bytes.fromhex(r["node_key"]) + u32(r["seq"])
            + u32(r["expires"]) + bytes.fromhex(r["reward_lock"]) + u16(r["commission"])
            + u32(r["services"]) + byte_list(bytes.fromhex(r["address"])))


def node_msg(magic, anchor, r):
    return tagged("KSTD/sn-record/v1", magic + outpoint(anchor) + node_body(r))


def entry_msg(magic, anchor, e):
    return tagged("KSTD/delegate/v1", magic + outpoint(anchor) + outpoint(e["stake"])
                  + bytes.fromhex(e["target"]) + u32(e["seq"]) + u32(e["expires"]))


def entry_bytes(e):
    return (outpoint(e["stake"]) + bytes.fromhex(e["target"]) + u32(e["seq"])
            + u32(e["expires"]) + bytes.fromhex(e["sig"]))


def node_case(name, network, anchor, signer, **fields):
    r = {"action": "register", "node_key": pubkey(signer).hex(), "seq": 1, "expires": 1440,
         "reward_lock": lock(1), "commission": 500, "services": 1,
         "address": b"127.0.0.1:39333".hex()}
    r.update(fields)
    magic = MAGIC[network]
    digest = node_msg(magic, anchor, r)
    r["sig"] = sign(signer, digest).hex()
    data = node_body(r) + bytes.fromhex(r["sig"])
    return {"name": name, "network": network, "magic": magic.hex(), "anchor": anchor,
            "record": r, "msg": digest.hex(), "data": data.hex(), "len": len(data)}


def deleg_case(name, network, anchor, entries):
    magic = MAGIC[network]
    out = []
    for signer, e in entries:
        e = dict(e)
        e["vote_key"] = pubkey(signer).hex()
        digest = entry_msg(magic, anchor, e)
        e["msg"] = digest.hex()
        e["sig"] = sign(signer, digest).hex()
        out.append(e)
    data = lst([entry_bytes(e) for e in out])
    return {"name": name, "network": network, "magic": magic.hex(), "anchor": anchor,
            "entries": out, "data": data.hex(), "len": len(data)}


ZERO_KEY = bytes(33).hex()

node_cases = [
    node_case("register", "regtest", op("anchor 1", 0), "node A"),
    node_case("register with an empty address, commission 0, seq 1, expires 0", "regtest",
              op("anchor 2", 3), "node B", commission=0, services=0, address="", expires=0),
    node_case("update at the most: commission 1,000, a 64-byte address, u32 maxima",
              "testnet", op("anchor 3", 256), "node A", action="update", seq=2**32 - 1,
              expires=2**32 - 1, services=2**32 - 1, commission=1000, reward_lock=lock(2),
              address=bytes(range(0x40, 0x80)).hex()),
    node_case("retire: every optional field zero or empty", "mainnet",
              op("anchor 4", 1), "node C", action="retire", seq=7, expires=20160,
              reward_lock=ZERO_KEY[:64], commission=0, services=0, address=""),
]


def entry(stake, target, seq, expires):
    return {"stake": stake, "target": target, "seq": seq, "expires": expires}


NODE_A = pubkey("node A").hex()
NODE_B = pubkey("node B").hex()

deleg_cases = [
    deleg_case("one delegation", "regtest", op("anchor 5", 0),
               [("stake 1", entry(op("stake 1", 0), NODE_A, 1, 1440))]),
    deleg_case("one revocation (zero target)", "testnet", op("anchor 6", 2),
               [("stake 1", entry(op("stake 1", 0), ZERO_KEY, 2, 2**32 - 1))]),
    deleg_case("seven entries, the most; one txid at vouts 256 and 1", "regtest",
               op("anchor 7", 256),
               [("stake 2", entry(op("stake 2", 0), NODE_A, 1, 0)),
                ("stake 3", entry(op("stake 3", 256), NODE_B, 2**32 - 1, 100)),
                ("stake 3b", entry(op("stake 3", 1), ZERO_KEY, 9, 100)),
                ("stake 4", entry(op("stake 4", 0), NODE_B, 1, 2**32 - 1)),
                ("stake 5", entry(op("stake 5", 7), NODE_A, 3, 5000)),
                ("stake 6", entry(op("stake 6", 0), ZERO_KEY, 1, 5000)),
                ("stake 7", entry(op("stake 7", 2**32 - 1), NODE_A, 1, 5000))]),
]

# Every entry is 36 + 33 + 4 + 4 + 64 = 141 bytes; seven fit in 1,024.
assert all(int(c["len"]) == 4 + 141 * len(c["entries"]) for c in deleg_cases)
assert deleg_cases[2]["len"] <= 1024

# --- a transaction carrying both (consensus.md §3) --------------------------


def tx_case():
    # Its first input is the anchor the records signed.
    node = node_cases[0]
    deleg = deleg_case("in a transaction", "regtest", node["anchor"],
                       [("stake 8", entry(op("stake 8", 0), NODE_A, 1, 1440))])
    inputs = [node["anchor"], op("second input", 5)]
    out_lock = lock(9)
    amount = 12_345_678
    extensions = [(2, bytes.fromhex(node["data"])), (3, bytes.fromhex(deleg["data"]))]
    stripped = (u32(3) + lst([outpoint(i) for i in inputs])
                + lst([u64(amount) + bytes.fromhex(out_lock) + u8(0)])
                + u32(77) + lst([u32(t) + byte_list(d) for t, d in extensions]))
    # Version 3 direct witnesses: 0x00 | threshold | keys | sigs. The
    # signatures are placeholders; the context-free rules count them only.
    witnesses = b""
    for n, _ in enumerate(inputs):
        key = pubkey("spender %d" % n)
        witnesses += u8(0) + u8(1) + lst([key]) + lst([u8(0) + bytes([0x11 + n]) * 64])
    full = stripped + witnesses
    txid = tagged("KSTD/txid/v1", stripped)
    # Stake-change leaf v2 (delegation.md §5) of a block whose only
    # non-coinbase transaction is this one: no stakes spent or created.
    leaf = tagged("KSTD/stake-change/v2", lst([]) + lst([]) + lst([txid]))
    return {"description": "A version 3 transaction with a type 2 and a type 3 extension; "
                           "both records signed under its first input (regtest).",
            "inputs": inputs, "output": {"amount": amount, "lock": out_lock}, "lock_time": 77,
            "node_record": node["data"], "node_msg": node["msg"],
            "delegation_record": deleg["data"], "delegation_entries": deleg["entries"],
            "stripped": stripped.hex(), "full": full.hex(), "txid": txid.hex(),
            "wtxid": tagged("KSTD/wtxid/v1", full).hex(), "stake_change_leaf": leaf.hex()}


# --- refused ----------------------------------------------------------------


def node_bytes(**over):
    r = dict(node_cases[0]["record"])
    r.update(over)
    return node_body(r) + bytes.fromhex(r["sig"])


def retire(**over):
    r = dict(node_cases[3]["record"])
    r.update(over)
    return node_body(r) + bytes.fromhex(r["sig"])


good_entry = deleg_cases[0]["entries"][0]
second_entry = deleg_cases[2]["entries"][1]


def raw_entries(entries, count=None):
    body = b"".join(entry_bytes(e) for e in entries)
    return u32(len(entries) if count is None else count) + body


def with_target(e, target):
    e = dict(e)
    e["target"] = target
    return e


good_node = bytes.fromhex(node_cases[0]["data"])
good_deleg = bytes.fromhex(deleg_cases[0]["data"])
eight = [dict(good_entry, stake=op("stake e%d" % i, 0)) for i in range(8)]


def refused(name, kind, data, error="Malformed", coinbase=False):
    return {"name": name, "type": kind, "data": data.hex(), "coinbase": coinbase,
            "error": error}


refused_cases = [
    refused("node: action 3 (rule 1)", 2, b"\x03" + good_node[1:]),
    refused("node: action 255 (rule 1)", 2, b"\xff" + good_node[1:]),
    refused("node: node key not on the curve (rule 2)", 2,
            node_bytes(node_key=not_a_point().hex())),
    refused("node: node key with prefix 0x04 (rule 2)", 2,
            node_bytes(node_key="04" + NODE_A[2:])),
    refused("node: node key all zero (rule 2)", 2, node_bytes(node_key=ZERO_KEY)),
    refused("node: commission 1,001 (rule 3)", 2, node_bytes(commission=1001)),
    refused("node: commission 65,535 (rule 3)", 2, node_bytes(commission=65535)),
    refused("node: a 65-byte address (rule 4)", 2, node_bytes(address=(b"a" * 65).hex())),
    refused("retire with a reward lock (rule 6)", 2, retire(reward_lock=lock(3))),
    refused("retire with commission 1 (rule 6)", 2, retire(commission=1)),
    refused("retire with services 1 (rule 6)", 2, retire(services=1)),
    refused("retire with a 1-byte address (rule 6)", 2, retire(address="00")),
    refused("node: truncated (signature one byte short)", 2, good_node[:-1]),
    refused("node: a trailing byte", 2, good_node + b"\x00"),
    refused("node: empty", 2, b""),
    refused("delegation: no entries (rule 5)", 3, u32(0)),
    refused("delegation: eight entries (rule 5)", 3, raw_entries(eight)),
    refused("delegation: one stake twice (rule 5)", 3,
            raw_entries([good_entry, with_target(good_entry, NODE_B)])),
    refused("delegation: a target not on the curve (rule 2)", 3,
            raw_entries([second_entry, with_target(good_entry, not_a_point().hex())])),
    refused("delegation: a target with prefix 0x05 (rule 2)", 3,
            raw_entries([with_target(good_entry, "05" + NODE_A[2:])])),
    refused("delegation: count 2, one entry", 3, raw_entries([good_entry], count=2)),
    refused("delegation: count 2^32 - 1", 3, raw_entries([good_entry], count=2**32 - 1)),
    refused("delegation: a trailing byte", 3, good_deleg + b"\x00"),
    refused("delegation: an entry one byte short", 3, good_deleg[:-1]),
    refused("a node record in a coinbase", 2, good_node, "InCoinbase", True),
    refused("a delegation record in a coinbase", 3, good_deleg, "InCoinbase", True),
]

out = {
    "description": "Delegation record encodings (transaction extension types 2 and 3), their "
                   "signed messages and signatures, a transaction carrying both, and refused "
                   "encodings, computed by tests/vectors/delegation_records.py, a separate "
                   "implementation of delegation.md §2, §2.1 and §5 and consensus.md §2-§3. "
                   "Hex is raw bytes; 'msg' is the 32-byte digest the key signs; signatures "
                   "are compact low-S ECDSA (r || s, big-endian).",
    "node_records": node_cases,
    "delegation_records": deleg_cases,
    "transaction": tx_case(),
    "refused": refused_cases,
}

path = os.path.join(os.path.dirname(os.path.abspath(__file__)), "delegation_records.json")
with open(path, "w", encoding="utf-8", newline="\n") as f:
    f.write(json.dumps(out, indent=1) + "\n")
