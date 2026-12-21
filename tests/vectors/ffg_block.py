# Separate implementation of finality.md §3 and §8's block data (attestations,
# evidence, their leaves and their place in the merkle tree), written from the spec text, not from the Rust code.
import hashlib, json, struct
def sha(b): return hashlib.sha256(b).digest()
def tagged(tag, data):
    t = sha(tag.encode()); return sha(t + t + data)
def u32(n): return struct.pack('<I', n)
def u64(n): return struct.pack('<Q', n)
def lst(items): return u32(len(items)) + b"".join(items)
def merkle(leaves):
    level = [tagged("KSTD/merkle/leaf", h) for h in leaves]
    while len(level) > 1:
        nxt = []
        for i in range(0, len(level), 2):
            pair = level[i:i+2]
            nxt.append(tagged("KSTD/merkle/node", pair[0] + pair[1]) if len(pair) == 2 else pair[0])
        level = nxt
    return level[0]
# VoteData = slot_height:u64 | source_epoch:u64 | source_hash:32 |
#            target_epoch:u64 | target_hash:32
def vote_data(slot, se, sh, te, th): return u64(slot) + u64(se) + sh + u64(te) + th
d1 = vote_data(62, 2, bytes([0x21]) * 32, 3, bytes([0x31]) * 32)
d2 = vote_data(63, 2, bytes([0x21]) * 32, 3, bytes([0x32]) * 32)
# Attestation = committee:u32 | data | bits: list<u8> | sig:96
bits = bytes([0b00000101])
att = u32(7) + d1 + u32(len(bits)) + bits + bytes([0x41]) * 96
# IndexedVote = keys: list<48 bytes> | data | sig:96
k1, k2 = bytes([0x51]) * 48, bytes([0x52]) * 48
iv1 = lst([k1, k2]) + d1 + bytes([0x61]) * 96
iv2 = lst([k2]) + d2 + bytes([0x62]) * 96
# Evidence = IndexedVote | IndexedVote | pops: list<(key:48 | pop:96)>
ev = iv1 + iv2 + lst([k1 + bytes([0x71]) * 96])
att_leaf = tagged("KSTD/ffg-attestations/v1", lst([att]))
ev_leaf = tagged("KSTD/ffg-evidence/v1", lst([ev]))
wtxid = bytes([0x11]) * 32
changes_leaf = tagged("KSTD/stake-change/v2", u32(0) + u32(0) + u32(0))
votes_leaf = tagged("KSTD/votes/v1", u32(0))
# finality.md §1: signing_root(kind, data) = Tagged("KSTD/ffg/" + kind,
# magic | genesis_hash | fork_version:u32 | data), integers little-endian.
genesis = bytes([0x81]) * 32
def signing_root(kind, data): return tagged("KSTD/ffg/" + kind, b"KSTR" + genesis + u32(1) + data)
# §2: deposit_sig signs ffg_key | lock | reward_lock | amount:u64.
deposit = k1 + bytes([0x91]) * 32 + bytes([0x92]) * 32 + u64(10 * 100_000_000)
print(json.dumps({
  "comment": "finality.md §1, §2, §3, §8. Computed by tests/vectors/ffg_block.py, a separate Python implementation (not by the Rust code).",
  "attestation": att.hex(),
  "evidence": ev.hex(),
  "attestations_leaf": att_leaf.hex(),
  "evidence_leaf": ev_leaf.hex(),
  "wtxid": wtxid.hex(),
  # Leaves: transactions, stake changes, (extensions), attestations,
  # evidence, votes last.
  "merkle_root_with_both": merkle([wtxid, changes_leaf, att_leaf, ev_leaf, votes_leaf]).hex(),
  "deposit_data": deposit.hex(),
  "deposit_root": signing_root("deposit", deposit).hex(),
  "vote_root": signing_root("vote", d1).hex(),
  # With an extension leaf too: it comes before both.
  "merkle_root_with_extension_and_both": merkle([wtxid, changes_leaf, tagged("KSTD/block-ext/v1", u32(0)), att_leaf, ev_leaf, votes_leaf]).hex(),
  # Present even when empty (owner, 2026-10-23).
  "merkle_root_with_evidence_only": merkle([wtxid, changes_leaf, tagged("KSTD/ffg-attestations/v1", u32(0)), ev_leaf, votes_leaf]).hex(),
}, indent=2))
