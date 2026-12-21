"""Hash-locked coin vectors (spec section 3.7, ADR 0088).

A separate implementation of the program, lock, witness and signature
message layouts, written from the spec rather than the Rust code.
Run: python tests/vectors/hashlock.py > tests/vectors/hashlock.json
"""

import hashlib
import json
import struct


def sha256(b):
    return hashlib.sha256(b).digest()


def tagged(tag, data):
    t = sha256(tag.encode())
    return sha256(t + t + data)


def u32(n):
    return struct.pack("<I", n)


def u64(n):
    return struct.pack("<Q", n)


def blist(b):
    """list<u8>: a u32 length, then the bytes."""
    return u32(len(b)) + b


def condition(threshold, keys):
    """SpendCondition = threshold:u8 | list<33 bytes>."""
    return bytes([threshold]) + u32(len(keys)) + b"".join(keys)


def sig_list(sigs):
    """list<IndexedSig>, IndexedSig = key_index:u8 | sig:64."""
    return u32(len(sigs)) + b"".join(bytes([i]) + s for i, s in sigs)


def program(h, claim, refund_after, refund):
    """hash:32 | claim: SpendCondition | refund_after:u32 | refund: SpendCondition."""
    return h + claim + u32(refund_after) + refund


def witness(prog, data):
    """A version 3 witness of version 2: 02 | program: list<u8> | data: list<list<u8>>."""
    return bytes([2]) + blist(prog) + u32(len(data)) + b"".join(blist(d) for d in data)


def sighash(magic, txid, index, txout, way):
    return tagged("KSTD/sighash/v3", magic + txid + u32(index) + txout + bytes([way]))


secret = bytes(range(32))
h = sha256(secret)
# Placeholder keys: encodings only, so they needn't be curve points here.
claim = condition(1, [bytes([2]) + bytes([0x11] * 32)])
refund = condition(2, [bytes([2]) + bytes([0x21] * 32), bytes([3]) + bytes([0x22] * 32)])
refund_after = 288
prog = program(h, claim, refund_after, refund)
lock = tagged("KSTD/lock/v2", prog)

claim_sig = [(0, bytes([0x5A] * 64))]
refund_sigs = [(0, bytes([0x6A] * 64)), (1, bytes([0x6B] * 64))]
claim_witness = witness(prog, [bytes([0]), secret, sig_list(claim_sig)])
refund_witness = witness(prog, [bytes([1]), sig_list(refund_sigs)])

magic = b"KSTR"
txid = bytes([0xC3] * 32)
amount = 1_234_567_890
txout = u64(amount) + lock + bytes([0])  # a Pay coin locked to the program

print(
    json.dumps(
        {
            "comment": (
                "Hash-locked coins (ADR 0088), from tests/vectors/hashlock.py, a separate "
                "implementation of spec section 3.7: the program, its lock "
                "Tagged(KSTD/lock/v2, program), claim and refund witnesses as a version 3 "
                "transaction carries them, and the claim and refund signature messages "
                "Tagged(KSTD/sighash/v3, magic | txid | index:u32 | spent TxOut | way:u8) on "
                "regtest. Keys and signatures are placeholders: only encodings are pinned."
            ),
            "secret": secret.hex(),
            "hash": h.hex(),
            "claim_condition": claim.hex(),
            "refund_condition": refund.hex(),
            "refund_after": refund_after,
            "program": prog.hex(),
            "lock": lock.hex(),
            "claim_sig": claim_sig[0][1].hex(),
            "refund_sigs": [s.hex() for _, s in refund_sigs],
            "claim_witness": claim_witness.hex(),
            "refund_witness": refund_witness.hex(),
            "txid": txid.hex(),
            "amount": amount,
            "index": 1,
            "claim_sighash": sighash(magic, txid, 1, txout, 0).hex(),
            "refund_sighash": sighash(magic, txid, 1, txout, 1).hex(),
        },
        indent=4,
    )
)
