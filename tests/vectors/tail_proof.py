#!/usr/bin/env python3
"""Tail-proof vectors (header-v4 §5) from a separate implementation of the
spec text, not from Keystead's code.

    python -I tests/vectors/tail_proof.py > tests/vectors/tail_proof.json

A tail proof shows a block's last 2 or 3 merkle leaves (stake-change,
extension when present, votes) against its merkle root. Each case gives
the leaf count (leaf i is SHA256("leaf" || i as u32 LE)), how many of them
form the tail, the proof and the root.
"""

import hashlib
import json


def sha(b):
    return hashlib.sha256(b).digest()


def tagged(tag, data):
    t = sha(tag.encode())
    return sha(t + t + data)


def pair_up(level):
    # Spec §4.1: adjacent pairs; an unpaired last node moves up unchanged.
    out = []
    for i in range(0, len(level), 2):
        if i + 1 < len(level):
            out.append(tagged("KSTD/merkle/node", level[i] + level[i + 1]))
        else:
            out.append(level[i])
    return out


def root(leaves):
    level = [tagged("KSTD/merkle/leaf", h) for h in leaves]
    while len(level) > 1:
        level = pair_up(level)
    return level[0]


def proof(leaves, k):
    # Level by level, for each known node in ascending position whose
    # sibling exists and isn't known, that sibling's hash, in that order.
    level = [tagged("KSTD/merkle/leaf", h) for h in leaves]
    known = set(range(len(leaves) - k, len(leaves)))
    out = []
    while len(level) > 1:
        for p in sorted(known):
            s = p ^ 1
            if s < len(level) and s not in known:
                out.append(level[s])
        level = pair_up(level)
        known = {p // 2 for p in known}
    return out


def leaf(i):
    return sha(b"leaf" + i.to_bytes(4, "little"))


cases = []
for count in [3, 4, 5, 6, 7, 8, 9, 16, 17, 33, 100, 255, 1000]:
    for k in (2, 3):
        if k >= count:
            continue
        leaves = [leaf(i) for i in range(count)]
        cases.append({
            "count": count,
            "tail": k,
            "proof": [h.hex() for h in proof(leaves, k)],
            "root": root(leaves).hex(),
        })

print(json.dumps({
    "description": "Tail proofs (header-v4 §5) computed by tests/vectors/tail_proof.py, a separate "
                   "implementation of the spec text. Each case: the leaf count (leaf i is SHA256('leaf' || "
                   "i as u32 LE)), the tail length, the proof, and the merkle root (spec §4.1).",
    "cases": cases,
}, indent=1))
