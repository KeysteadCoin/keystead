# Separate implementation of spec §2 tagged hashes, §4.1 merkle root and
# §4.2 rule 7 extension encoding, written from the spec text (ADR 0053).
import hashlib, json, struct
def sha(b): return hashlib.sha256(b).digest()
def tagged(tag, data):
    t = sha(tag.encode()); return sha(t + t + data)
def u32(n): return struct.pack('<I', n)
def ext_list(items):
    out = u32(len(items))
    for kind, data in items:
        out += u32(kind) + u32(len(data)) + data
    return out
def merkle(leaves):
    level = [tagged("KSTD/merkle/leaf", h) for h in leaves]
    while len(level) > 1:
        nxt = []
        for i in range(0, len(level), 2):
            pair = level[i:i+2]
            nxt.append(tagged("KSTD/merkle/node", pair[0] + pair[1]) if len(pair) == 2 else pair[0])
        level = nxt
    return level[0]
# finality.md §3: the attestations and evidence leaves are in every block,
# after any extension leaf and before the votes leaf.
EMPTY_ATT = tagged("KSTD/ffg-attestations/v1", u32(0))
EMPTY_EV = tagged("KSTD/ffg-evidence/v1", u32(0))
wtxid = bytes([0x11]) * 32
items = [(1, bytes([0xab, 0xcd])), (7, b"")]
enc = ext_list(items)
ext_leaf = tagged("KSTD/block-ext/v1", enc)
votes_leaf = tagged("KSTD/votes/v1", u32(0))
# Header v4 (spec §4.1): every block has a stake-change leaf after its
# transactions; with no stake changes it is two empty lists.
changes_leaf = tagged("KSTD/stake-change/v2", u32(0) + u32(0) + u32(0))
# Spec §4 and §4.9: low 8 bits are the format; bits 8 to 28 are signal bits
# 0 to 20; bits 29 to 31 are reserved and never signals.
def case(v):
    return {"version": v, "format": v & 0xff, "signals": [b for b in range(21) if v >> (8 + b) & 1]}
print(json.dumps({
  "comment": "ADR 0053. Computed by tests/vectors/block_extensions.py, a separate Python implementation of spec §2, §4, §4.1 (header v4), §4.2 rule 7 and §4.9 (not by the Rust code).",
  "extensions": [{"kind": k, "data": d.hex()} for k, d in items],
  "extensions_encoding": enc.hex(),
  "extensions_leaf": ext_leaf.hex(),
  "wtxid": wtxid.hex(),
  "empty_votes_leaf": votes_leaf.hex(),
  "empty_stake_change_leaf": changes_leaf.hex(),
  "merkle_root_with_extensions": merkle([wtxid, changes_leaf, ext_leaf, EMPTY_ATT, EMPTY_EV, votes_leaf]).hex(),
  "merkle_root_without_extensions": merkle([wtxid, changes_leaf, EMPTY_ATT, EMPTY_EV, votes_leaf]).hex(),
  "header_versions": [case(v) for v in [4, 4 | 1 << 8, 4 | 1 << 13 | 1 << 28, 4 | 1 << 29 | 1 << 31, 5 | 1 << 8]]
}, indent=2))
