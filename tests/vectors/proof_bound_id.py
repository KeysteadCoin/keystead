"""Test vectors for ADR 0114: block ids that cover their proof, and draw
seeds from proof-of-work output. An independent implementation from the
spec (consensus.md 4.2 and 4.6), not from the Rust code.

    python tests/vectors/proof_bound_id.py > tests/vectors/proof_bound_id.json

Hashes are given as their raw bytes in hex (not reversed).
"""

import hashlib
import json
import struct


def sha256(data: bytes) -> bytes:
    return hashlib.sha256(data).digest()


def tagged(tag: str, data: bytes) -> bytes:
    t = sha256(tag.encode())
    return sha256(t + t + data)


def header_bytes(h: dict) -> bytes:
    """The 217-byte header encoding (consensus.md 4)."""
    return (
        struct.pack("<I", h["version"])
        + bytes.fromhex(h["prev_hash"])
        + bytes.fromhex(h["merkle_root"])
        + bytes.fromhex(h["filter_root"])
        + bytes.fromhex(h["stake_root"])
        + bytes.fromhex(h["reserved"])
        + struct.pack("<Q", h["time"])
        + struct.pack("<I", h["bits"])
        + bytes([h["algo"]])
        + struct.pack("<Q", h["nonce"])
        + bytes.fromhex(h["extra"])
    )


def case(name, version, algo, nonce, proof_hex, work_hex):
    h = {
        "version": version,
        "prev_hash": "11" * 32,
        "merkle_root": "22" * 32,
        "filter_root": "33" * 32,
        "stake_root": "44" * 32,
        "reserved": "00" * 32,
        "time": 1_800_000_000,
        "bits": 0x1F00FFFF,
        "algo": algo,
        "nonce": nonce,
        "extra": "00" * 32,
    }
    raw = header_bytes(h)
    assert len(raw) == 217
    commitment = sha256(sha256(raw))
    proof = bytes.fromhex(proof_hex)
    work = bytes.fromhex(work_hex)
    proof_bound = (version & 0xFF) >= 5
    if proof_bound:
        block_id = tagged("KSTD/block-id/v1", commitment + sha256(proof))
        seed = tagged("KSTD/work/v1", commitment + bytes([algo]) + work)
    else:
        block_id = commitment
        seed = commitment
    return {
        "name": name,
        "header": h,
        "proof": proof_hex,
        "work": work_hex,
        "commitment": commitment.hex(),
        "proof_digest": sha256(proof).hex(),
        "id": block_id.hex(),
        "seed": seed.hex(),
    }


CASES = [
    # Format 4: id and seed are both the commitment, whatever the proof.
    case("format 4, native", 4, 0, 7, "00", "aa" * 32),
    case("format 4, signal bits set", 4 | (1 << 8), 1, 7, "00", "aa" * 32),
    # Format 5: the id covers the proof, the seed the work.
    case("format 5, native SHA-256d", 5, 0, 7, "00", "aa" * 32),
    case("format 5, native Scrypt", 5, 1, 7, "00", "bb" * 32),
    case("format 5, another proof", 5, 0, 0, "01" + "cd" * 40, "aa" * 32),
    case("format 5, same header, other work", 5, 0, 0, "01" + "cd" * 40, "ab" * 32),
    case("format 5, signal bits set", 5 | (1 << 9), 3, 9, "00", "cc" * 32),
]

if __name__ == "__main__":
    print(json.dumps({"cases": CASES}, indent=1))
