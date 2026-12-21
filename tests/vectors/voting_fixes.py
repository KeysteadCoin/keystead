#!/usr/bin/env python3
"""Vectors for ADR 0054 (the voting fixes) and the vote format of ADR 0053,
from a separate implementation.

Written from the spec (consensus.md §2, §4.4 and §4.6, ADR 0053 and 0054),
not from Keystead's code: the capped absence walk, the admissible-rank cap,
and the signed digest of a vote with its signal field. Stake `n` has
outpoint (SHA256([n]), vout 0); amounts are in KSTD.

    python tests/vectors/voting_fixes.py > tests/vectors/voting_fixes.json
"""

import hashlib
import json
import struct

KSTD = 100_000_000
VOTE_STEP_SECS = 30
VOTE_TIMEOUT_SECS = 3_600
COMMITTEE = 5


def txid(n):
    return hashlib.sha256(bytes([n])).digest()


def capped_absence(absent, amounts, min_voting_stakes):
    """absent: {n: (timed_out_seats, seats)}; amounts: {n: KSTD} (eligible)."""
    total = sum(amounts.values()) * KSTD
    count = len(amounts)
    # Most timed-out seats, then most seats, then outpoint (txid bytes,
    # then vout; every vout here is 0).
    walk = sorted(absent, key=lambda n: (-absent[n][0], -absent[n][1], txid(n)))
    out, left = [], 0
    for n in walk:
        if count - len(out) <= min_voting_stakes:
            break
        after = left + amounts[n] * KSTD
        if after * 3 > total:
            continue
        left = after
        out.append(n)
    return sorted(out)


def admissible(gap, snapshot_len):
    return min(snapshot_len, COMMITTEE + min(gap, VOTE_TIMEOUT_SECS) // VOTE_STEP_SECS)


def case(name, amounts, absent, min_voting_stakes):
    return {
        "name": name,
        "min_voting_stakes": min_voting_stakes,
        "stakes": [{"n": n, "kstd": amounts[n]} for n in sorted(amounts)],
        "absent": [
            {"n": n, "timed_out_seats": absent[n][0], "seats": absent[n][1]}
            for n in sorted(absent)
        ],
        "left_out": capped_absence(absent, amounts, min_voting_stakes),
    }


# The stake among 1..=10 that comes last in outpoint order: giving it the
# most seats shows the order isn't just outpoints.
LAST = max(range(1, 11), key=txid)
# Of stakes 1 and 2, the later in outpoint order: given the more timed-out
# seats (but fewer seats), it must still go first.
LATER, EARLIER = sorted((1, 2), key=txid, reverse=True)

cases = [
    case(
        "a stake too heavy to leave out stays, and the walk goes on",
        {1: 400, **{n: 10 for n in range(2, 21)}},
        {1: (5, 5), **{n: (1, 1) for n in range(2, 7)}},
        3,
    ),
    case(
        "at most a third of the weight, by outpoint among equals",
        {n: 10 for n in range(1, 11)},
        {n: (1, 1) for n in range(1, 11)},
        3,
    ),
    case(
        "more timed-out seats go first",
        {n: 10 for n in range(1, 11)},
        {**{n: (1, 1) for n in range(1, 11)}, LAST: (2, 2)},
        3,
    ),
    case(
        "enough stakes always stay (regtest's 3)",
        {1: 1_000, 2: 10, 3: 10, 4: 10},
        {2: (1, 1), 3: (1, 1), 4: (1, 1)},
        3,
    ),
    case(
        "enough stakes always stay (mainnet's 16)",
        {n: 10 for n in range(1, 21)},
        {n: (1, 1) for n in range(1, 21)},
        16,
    ),
    case(
        "leaving out exactly a third is allowed",
        {1: 20, 2: 10, 3: 10, 4: 10, 5: 10},
        {1: (1, 1)},
        3,
    ),
    case(
        "timed-out seats outrank seats",
        {LATER: 20, EARLIER: 20, 3: 5, 4: 5, 5: 5, 6: 5},
        {LATER: (1, 1), EARLIER: (0, 6)},
        3,
    ),
    case(
        "more seats break a tie in timed-out seats",
        {n: 10 for n in range(1, 11)},
        {**{n: (0, 4) for n in range(1, 11)}, LAST: (0, 6)},
        3,
    ),
]

def tagged(tag, data):
    t = hashlib.sha256(tag.encode()).digest()
    return hashlib.sha256(t + t + data).digest()


def vote_digest(magic, txid_bytes, vout, block, approve, signals):
    """Tagged("KSTD/vote/v2", magic | stake | block | approve:u8 | signals:u32)."""
    data = magic + txid_bytes + struct.pack("<I", vout) + block
    data += bytes([1 if approve else 0]) + struct.pack("<I", signals)
    return tagged("KSTD/vote/v2", data).hex()


# voting.json's stake 1: outpoint (SHA256([1]), vout 1), on its block.
VOTING_BLOCK = bytes.fromhex("8d678e5046f5729e7cbc809a25d6cf8e22338c570adcc8475c43099066f2dbec")
digests = [
    {
        "magic": magic.decode(),
        "approve": approve,
        "signals": signals,
        "digest": vote_digest(magic, txid(1), 1, VOTING_BLOCK, approve, signals),
    }
    for magic, approve, signals in [
        (b"KSTM", True, 0),
        (b"KSTM", False, 0),
        (b"KSTM", True, 1 << 3),
        (b"KSTT", True, 0),
    ]
]

ranks = [
    {"gap": gap, "snapshot_len": length, "admissible": admissible(gap, length)}
    for gap, length in [
        (0, 10_000),
        (59, 10_000),
        (3_599, 10_000),
        (3_600, 10_000),
        (36_000, 10_000),
        (2**63, 10_000),
        (36_000, 40),
    ]
]

print(
    json.dumps(
        {
            "description": "ADR 0054 voting fixes, computed by tests/vectors/voting_fixes.py "
            "from the spec: the capped absence walk and the admissible-rank cap. "
            "Stake n has outpoint (SHA256([n]), vout 0); amounts in KSTD; "
            "vote_step_secs 30, vote_timeout_secs 3,600 (every network). Vote digests: "
            "stake (SHA256([1]), vout 1) on voting.json's block.",
            "absence": cases,
            "admissible_ranks": ranks,
            "vote_digests": digests,
        },
        indent=2,
    )
)
