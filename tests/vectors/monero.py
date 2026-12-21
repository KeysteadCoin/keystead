#!/usr/bin/env python3
"""Vectors for Monero's hashing chain as merged mining uses it
(docs/spec/multi-algo.md §8.3, rules 1 and 3), computed independently of
the Rust code (crates/consensus/src/monero.rs). Standard library only,
including Keccak-256 (Python's sha3_256 pads differently):

    python tests/vectors/monero.py > tests/vectors/monero.json

Input: `monero_blocks.json`, real Monero mainnet blocks (see its
`_source`). For each block this parses the block blob as Monero does,
rebuilds the miner transaction's hash, the transaction tree root, the
hashing blob and the block ID, and asserts they equal the real ones.
The output gives each block's parts as a merge-mining proof holds them
(the header, the coinbase, the transaction count and the coinbase's
branch) and the results the Rust code must reproduce. For RandomX-era
blocks it adds the seed hash and difficulty, so the Rust test can run
RandomX and apply Monero's `check_hash`.
"""

import hashlib
import json
import os

# --- Keccak-256 (Keccak-f[1600], rate 136, original 0x01 padding) ---------

RC = [
    0x0000000000000001, 0x0000000000008082, 0x800000000000808A, 0x8000000080008000,
    0x000000000000808B, 0x0000000080000001, 0x8000000080008081, 0x8000000000008009,
    0x000000000000008A, 0x0000000000000088, 0x0000000080008009, 0x000000008000000A,
    0x000000008000808B, 0x800000000000008B, 0x8000000000008089, 0x8000000000008003,
    0x8000000000008002, 0x8000000000000080, 0x000000000000800A, 0x800000008000000A,
    0x8000000080008081, 0x8000000000008080, 0x0000000080000001, 0x8000000080008008,
]
ROT = [[0, 36, 3, 41, 18], [1, 44, 10, 45, 2], [62, 6, 43, 15, 61],
       [28, 55, 25, 21, 56], [27, 20, 39, 8, 14]]
M64 = (1 << 64) - 1


def rol(v, n):
    return ((v << n) | (v >> (64 - n))) & M64 if n else v


def keccak_f(a):
    for rc in RC:
        c = [a[x][0] ^ a[x][1] ^ a[x][2] ^ a[x][3] ^ a[x][4] for x in range(5)]
        d = [c[(x - 1) % 5] ^ rol(c[(x + 1) % 5], 1) for x in range(5)]
        a = [[a[x][y] ^ d[x] for y in range(5)] for x in range(5)]
        b = [[0] * 5 for _ in range(5)]
        for x in range(5):
            for y in range(5):
                b[y][(2 * x + 3 * y) % 5] = rol(a[x][y], ROT[x][y])
        a = [[b[x][y] ^ ((~b[(x + 1) % 5][y]) & b[(x + 2) % 5][y]) for y in range(5)]
             for x in range(5)]
        a[0][0] ^= rc
    return a


def keccak256(data):
    rate = 136
    msg = bytearray(data) + b"\x01"
    while len(msg) % rate:
        msg.append(0)
    msg[-1] |= 0x80
    a = [[0] * 5 for _ in range(5)]
    for off in range(0, len(msg), rate):
        block = msg[off:off + rate]
        for i in range(rate // 8):
            x, y = i % 5, i // 5
            a[x][y] ^= int.from_bytes(block[8 * i:8 * i + 8], "little")
        a = keccak_f(a)
    out = b""
    for i in range(4):
        x, y = i % 5, i // 5
        out += a[x][y].to_bytes(8, "little")
    return out


assert keccak256(b"").hex() == "c5d2460186f7233c927e7db2dcc703c0e500b653ca82273b7bfad8045d85a470"

# --- Monero's formats ------------------------------------------------------


class Bytes:
    def __init__(self, b):
        self.b, self.i = b, 0

    def take(self, n):
        if self.i + n > len(self.b):
            raise ValueError("truncated")
        out = self.b[self.i:self.i + n]
        self.i += n
        return out

    def varint(self):
        v, shift = 0, 0
        while True:
            byte = self.take(1)[0]
            if byte == 0 and shift > 0:
                raise ValueError("non-minimal varint")
            v |= (byte & 0x7F) << shift
            shift += 7
            if byte < 0x80:
                return v
            if shift > 63:
                raise ValueError("varint too long")


def varint(n):
    out = b""
    while n >= 0x80:
        out += bytes([(n & 0x7F) | 0x80])
        n >>= 7
    return out + bytes([n])


def parse_miner_tx(r):
    """Returns (prefix bytes, whole tx bytes). Version 2, one gen input,
    outputs to_key (2) or tagged_key (3), RCT type 0."""
    start = r.i
    if r.varint() != 2:
        raise ValueError("version")
    r.varint()  # unlock time
    if r.varint() != 1:
        raise ValueError("inputs")
    if r.take(1) != b"\xff":
        raise ValueError("not a gen input")
    r.varint()  # height
    for _ in range(r.varint()):
        r.varint()  # amount
        tag = r.take(1)[0]
        if tag == 2:
            r.take(32)
        elif tag == 3:
            r.take(33)
        else:
            raise ValueError("output type")
    r.take(r.varint())  # extra
    prefix = r.b[start:r.i]
    if r.take(1) != b"\x00":
        raise ValueError("RCT type")
    return prefix, r.b[start:r.i]


def miner_tx_hash(prefix):
    # Version 2: H(H(prefix) || H(RCT base = type byte 0) || 32 zero bytes).
    return keccak256(keccak256(prefix) + keccak256(b"\x00") + b"\x00" * 32)


def tree_cnt(count):
    p = 2
    while p < count:
        p <<= 1
    return p >> 1


def tree_hash(hashes):
    n = len(hashes)
    if n == 1:
        return hashes[0]
    if n == 2:
        return keccak256(hashes[0] + hashes[1])
    cnt = tree_cnt(n)
    ints = list(hashes[:2 * cnt - n])
    i = 2 * cnt - n
    while len(ints) < cnt:
        ints.append(keccak256(hashes[i] + hashes[i + 1]))
        i += 2
    while cnt > 2:
        cnt >>= 1
        ints = [keccak256(ints[2 * j] + ints[2 * j + 1]) for j in range(cnt)]
    return keccak256(ints[0] + ints[1])


def coinbase_branch(hashes):
    """The siblings on the path from leaf 0 to the root, bottom up."""
    n = len(hashes)
    if n == 1:
        return []
    if n == 2:
        return [hashes[1]]
    cnt = tree_cnt(n)
    copied = 2 * cnt - n
    branch = []
    if copied == 0:  # leaf 0 is paired with leaf 1 first
        branch.append(hashes[1])
    ints = list(hashes[:copied])
    i = copied
    while len(ints) < cnt:
        ints.append(keccak256(hashes[i] + hashes[i + 1]))
        i += 2
    while cnt >= 2:
        branch.append(ints[1])
        cnt >>= 1
        ints = [keccak256(ints[2 * j] + ints[2 * j + 1]) for j in range(cnt)] if cnt >= 1 else ints
        if cnt == 1:
            break
    return branch


def root_from_branch(leaf, branch):
    h = leaf
    for s in branch:
        h = keccak256(h + s)
    return h


# --- Merge mining (§8.3 rules 1 and 2) ------------------------------------

def parse_extra_fields(extra):
    """tx_extra as Monero's fields. Returns (tags, error): the merge-mining
    tag bodies, or why the extra is refused."""
    r = Bytes(extra)
    tags = []
    try:
        while r.i < len(extra):
            f = r.take(1)[0]
            if f == 0x00:
                rest = extra[r.i:]
                if len(rest) + 1 > 255 or any(rest):
                    return None, "padding"
                r.i = len(extra)
            elif f == 0x01:
                r.take(32)
            elif f in (0x02, 0xDE):
                n = r.varint()
                if f == 0x02 and n > 255:
                    return None, "nonce over 255"
                r.take(n)
            elif f == 0x04:
                r.take(32 * r.varint())
            elif f == 0x03:
                body = r.take(r.varint())
                if tags:
                    return None, "two merge-mining tags"
                # Decoded where it's found, as the Rust does.
                tag, err = decode_tag(body)
                if err:
                    return None, err
                tags.append(body)
            else:
                return None, "format table"
    except ValueError as e:
        return None, str(e)
    return tags, None


def decode_tag(body):
    r = Bytes(body)
    data = r.varint()
    root = r.take(32)
    if r.i != len(body):
        return None, "size doesn't match"
    n = 1 + (data & 7)
    chains_minus_one = (data >> 3) & ((1 << n) - 1)
    if n != max(1, chains_minus_one.bit_length()):
        return None, "minimally"
    return (chains_minus_one + 1, (data >> (3 + n)) & 0xFFFFFFFF, root), None


def encode_tag_data(n_aux, nonce, n_bits=None):
    if n_bits is None:
        n_bits = max(1, (n_aux - 1).bit_length())
    return (n_bits - 1) | ((n_aux - 1) << 3) | (nonce << (3 + n_bits))


def unique_id(magic):
    t = hashlib.sha256(b"KSTD/monero-chain/v1").digest()
    return hashlib.sha256(t + t + magic).digest()


def aux_slot(uid, nonce, n):
    if n <= 1:
        return 0
    h = hashlib.sha256(uid + nonce.to_bytes(4, "little") + b"m").digest()
    return int.from_bytes(h[:4], "little") % n


def tree_with_proof(leaves, index):
    """Monero's tree (tree_hash) over `leaves`, and the branch for
    `index`, built level by level (not P2Pool's loop): first combine pairs
    from the end until a power of two remain, then pairwise."""
    nodes = [(h, {i}) for i, h in enumerate(leaves)]
    branch = []
    if len(nodes) == 1:
        return nodes[0][0], branch
    p = 1
    while p * 2 <= len(nodes):
        p *= 2
    excess = len(nodes) - p
    keep = len(nodes) - 2 * excess
    level = nodes[:keep]
    for k in range(keep, len(nodes), 2):
        a, b = nodes[k], nodes[k + 1]
        if index in a[1]:
            branch.append(b[0])
        elif index in b[1]:
            branch.append(a[0])
        level.append((keccak256(a[0] + b[0]), a[1] | b[1]))
    while len(level) > 1:
        nxt = []
        for k in range(0, len(level), 2):
            a, b = level[k], level[k + 1]
            if index in a[1]:
                branch.append(b[0])
            elif index in b[1]:
                branch.append(a[0])
            nxt.append((keccak256(a[0] + b[0]), a[1] | b[1]))
        level = nxt
    return level[0][0], branch


def miner_tx(extra, outputs=1):
    tx = varint(2) + varint(60) + varint(1) + b"\xff" + varint(1234)
    tx += varint(outputs)
    for i in range(outputs):
        tx += varint(1000 + i) + b"\x03" + bytes([i]) * 32 + b"\x7f"
    return tx + varint(len(extra)) + extra + b"\x00"


def mm_field(data, root, size=None):
    body = varint(data) + root
    return b"\x03" + varint(len(body) if size is None else size) + body


def check_proof(leaf, uid, header, coinbase, tx_count, tx_branch, aux_index, aux_count, aux_branch):
    """§8.3 rules 1-3, independently of the Rust: "ok" and the hashing blob,
    or why the proof is refused."""
    if not 1 <= tx_count <= 1 << 20:
        return "count out of range", None
    try:
        prefix, whole = parse_miner_tx(Bytes(coinbase))
    except ValueError as e:
        return str(e), None
    if whole != coinbase:
        return "after the miner transaction", None
    r = Bytes(prefix)
    r.varint(); r.varint(); r.varint(); r.take(1); r.varint()
    for _ in range(r.varint()):
        r.varint(); t = r.take(1)[0]; r.take(32 if t == 2 else 33)
    extra = r.take(r.varint())
    tags, err = parse_extra_fields(extra)
    if err:
        return err, None
    if len(tags) == 0:
        return "no merge-mining tag", None
    if len(tags) > 1:
        return "two merge-mining tags", None
    tag, err = decode_tag(tags[0])
    if err:
        return err, None
    n_aux, nonce, root = tag
    if aux_count != n_aux:
        return "aux count", None
    if aux_index != aux_slot(uid, nonce, n_aux):
        return "slot", None
    # The branch's shape from (index, count): rebuild the expected length.
    expect_len = len(tree_with_proof([b"\0" * 32] * n_aux, aux_index)[1])
    if len(aux_branch) != expect_len:
        return "wrong length for its slot", None
    h, idx, cnt = leaf, aux_index, n_aux
    # Walk up with the leaf's position in Monero's tree shape.
    got = recompute_root(leaf, aux_branch, aux_index, n_aux)
    if got != root:
        return "doesn't commit", None
    tx_leaf = miner_tx_hash(prefix)
    expect_tx = len(tree_with_proof([b"\0" * 32] * tx_count, 0)[1]) if tx_count <= 4096 else None
    if expect_tx is not None and len(tx_branch) != expect_tx:
        return "wrong length for the count", None
    tx_root = recompute_root(tx_leaf, tx_branch, 0, tx_count)
    return "ok", header + tx_root + varint(tx_count)


def recompute_root(leaf, branch, index, count):
    """The root from a leaf and its branch, by tracking which subtree the
    leaf is in, level by level (independent of P2Pool's index arithmetic)."""
    if count == 1:
        return leaf
    p = 1
    while p * 2 <= count:
        p *= 2
    excess = count - p
    keep = count - 2 * excess
    h, b = leaf, list(branch)
    if index >= keep:
        pos = index - keep
        sib = b.pop(0)
        h = keccak256(sib + h) if pos & 1 else keccak256(h + sib)
        index = keep + pos // 2
    while b:
        sib = b.pop(0)
        h = keccak256(sib + h) if index & 1 else keccak256(h + sib)
        index //= 2
    return h


def merge_mining_cases(blocks):
    """Real tags, synthetic valid proofs and crafted refusals."""
    real_tags = []
    for c in blocks:
        tx = bytes.fromhex(c["coinbase"])
        prefix, _ = parse_miner_tx(Bytes(tx))
        r = Bytes(prefix)
        r.varint(); r.varint(); r.varint(); r.take(1); r.varint()
        for _ in range(r.varint()):
            r.varint(); t = r.take(1)[0]; r.take(32 if t == 2 else 33)
        extra = r.take(r.varint())
        tags, err = parse_extra_fields(extra)
        if tags:
            (n, nonce, root), _ = decode_tag(tags[0])
            real_tags.append({"height": c["height"], "extra": extra.hex(), "n_aux_chains": n,
                              "aux_nonce": nonce, "root": root.hex()})
        else:
            real_tags.append({"height": c["height"], "extra": extra.hex(), "refused": "no merge-mining tag"})

    magic = b"KSTR"  # regtest
    uid = unique_id(magic)
    leaf = hashlib.sha256(b"a KSTD block for Monero merged mining").digest()
    base = next(c for c in blocks if c["height"] == 3789867)
    header = bytes.fromhex(base["header"])
    real_hashes = [bytes.fromhex(base["coinbase_hash"])]  # stand-ins for other txs
    other_txs = [keccak256(bytes([i]) * 32) for i in range(40)]

    def build(n_aux, nonce=0, tx_count=15, extra_before=b"\x01" + b"\x11" * 32,
              extra_after=b"\x02\x04abcd", slot_override=None, n_bits=None, size=None,
              tag_count=1, leaf_at=None, outputs=1):
        slot = aux_slot(uid, nonce, n_aux)
        leaves = [keccak256(b"other chain %d" % i) for i in range(n_aux)]
        leaves[slot if leaf_at is None else leaf_at] = leaf
        root, branch = tree_with_proof(leaves, slot if slot_override is None else slot_override)
        field = mm_field(encode_tag_data(n_aux, nonce, n_bits), root, size)
        extra = extra_before + field * tag_count + extra_after
        cb = miner_tx(extra, outputs)
        txs = [miner_tx_hash(parse_miner_tx(Bytes(cb))[0])] + other_txs[:tx_count - 1]
        _, tx_branch = tree_with_proof(txs, 0)
        return {
            "header": header, "coinbase": cb, "tx_count": tx_count, "tx_branch": tx_branch,
            "aux_index": slot if slot_override is None else slot_override, "aux_count": n_aux,
            "aux_branch": branch,
        }

    def case(name, **kw):
        mods = kw.pop("mods", None)
        pr = build(**kw)
        if mods:
            mods(pr)
        expect, blob = check_proof(leaf, uid, pr["header"], pr["coinbase"], pr["tx_count"],
                                   pr["tx_branch"], pr["aux_index"], pr["aux_count"], pr["aux_branch"])
        return {
            "name": name, "leaf": leaf.hex(), "magic": magic.hex(),
            "monero_header": pr["header"].hex(), "coinbase": pr["coinbase"].hex(),
            "tx_count": pr["tx_count"], "tx_branch": [h.hex() for h in pr["tx_branch"]],
            "aux_index": pr["aux_index"], "aux_count": pr["aux_count"],
            "aux_branch": [h.hex() for h in pr["aux_branch"]],
            "expect": expect, "hashing_blob": blob.hex() if blob else None,
        }

    def set_(key, value):
        return lambda pr: pr.__setitem__(key, value)

    hidden = b"\x02\x30" + bytes(mm_field(encode_tag_data(1, 0), leaf))[:0] + b"\x03\x21" + b"\x00" + leaf + b"\x00" * 13
    cases = [
        case("one chain", n_aux=1),
        case("two chains", n_aux=2, nonce=7),
        case("five chains (combined from the end)", n_aux=5, nonce=3),
        case("sixteen chains", n_aux=16, nonce=11),
        case("one transaction in the Monero block", n_aux=2, tx_count=1),
        case("two transactions", n_aux=2, tx_count=2),
        case("eight transactions", n_aux=2, tx_count=8),
        case("40 outputs (a P2Pool coinbase)", n_aux=3, outputs=40),
        case("the tag found only by scanning bytes (inside a nonce)", n_aux=1, tag_count=0,
             extra_after=hidden),
        case("two tags", n_aux=1, tag_count=2),
        case("a non-minimal tree size", n_aux=2, n_bits=3),
        case("the tag's size byte too long", n_aux=1, size=34),
        case("an unknown tx_extra field", n_aux=1, extra_after=b"\x09\x00"),
        case("KSTD's hash in another slot", n_aux=4, nonce=1,
             leaf_at=(aux_slot(uid, 1, 4) + 1) % 4, slot_override=(aux_slot(uid, 1, 4) + 1) % 4),
        case("a prover-supplied index", n_aux=4, nonce=1, slot_override=(aux_slot(uid, 1, 4) + 2) % 4),
        case("the tag committing to another block", n_aux=2, leaf_at=1 - aux_slot(uid, 0, 2)),
        case("the aux count not the tag's", n_aux=2, mods=set_("aux_count", 3)),
        case("an aux branch too short", n_aux=4, mods=lambda pr: pr["aux_branch"].pop()),
        case("an aux branch too long", n_aux=2, mods=lambda pr: pr["aux_branch"].append(b"\0" * 32)),
        case("a transaction branch too short", n_aux=1, mods=lambda pr: pr["tx_branch"].pop()),
        case("tx_count over 2^20", n_aux=1, mods=set_("tx_count", (1 << 20) + 1)),
        case("tx_count zero", n_aux=1, mods=set_("tx_count", 0)),
        case("a coinbase with a byte after it", n_aux=1,
             mods=lambda pr: pr.__setitem__("coinbase", pr["coinbase"] + b"\x00")),
    ]
    # A broken transaction branch: the proof parses, but the blob isn't the
    # honest one, so the work done on the real blob doesn't count.
    broken = case("a broken transaction branch", n_aux=1,
                  mods=lambda pr: pr["tx_branch"].__setitem__(0, b"\x01" * 32))
    honest = case("its honest version", n_aux=1)
    assert broken["expect"] == "ok" and broken["hashing_blob"] != honest["hashing_blob"]
    cases += [broken, honest]
    return real_tags, cases


def main():
    here = os.path.dirname(os.path.abspath(__file__))
    data = json.load(open(os.path.join(here, "monero_blocks.json")))
    cases = []
    for height, b in sorted(data["blocks"].items(), key=lambda kv: int(kv[0])):
        blob = bytes.fromhex(b["blob"])
        r = Bytes(blob)
        r.varint(); r.varint(); r.varint()  # major, minor, timestamp
        r.take(32 + 4)  # prev id, nonce
        header = blob[:r.i]
        prefix, coinbase = parse_miner_tx(r)
        n = r.varint()
        tx_hashes = [r.take(32) for _ in range(n)]
        assert r.i == len(blob), height
        cb_hash = miner_tx_hash(prefix)
        assert cb_hash.hex() == b["miner_tx_hash"], height
        assert [h.hex() for h in tx_hashes] == b["tx_hashes"], height
        leaves = [cb_hash] + tx_hashes
        root = tree_hash(leaves)
        branch = coinbase_branch(leaves)
        assert root_from_branch(cb_hash, branch) == root, height
        hashing_blob = header + root + varint(len(leaves))
        block_id = keccak256(varint(len(hashing_blob)) + hashing_blob)
        assert block_id.hex() == b["hash"], height
        case = {
            "height": int(height),
            "header": header.hex(),
            "coinbase": coinbase.hex(),
            "tx_count": len(leaves),
            "tx_branch": [h.hex() for h in branch],
            "coinbase_hash": cb_hash.hex(),
            "tx_root": root.hex(),
            "hashing_blob": hashing_blob.hex(),
            "block_id": block_id.hex(),
        }
        if "seed_hash" in b:
            case["seed_hash"] = b["seed_hash"]
            case["difficulty"] = b["difficulty"]
        cases.append(case)
    real_tags, mm = merge_mining_cases(cases)
    print(json.dumps({
        "_note": "Generated by tests/vectors/monero.py from monero_blocks.json (real Monero mainnet blocks)",
        "keccak": [[m.hex(), keccak256(m).hex()] for m in (b"", b"abc", bytes(range(200)), b"\x00")],
        "blocks": cases,
        "real_tags": real_tags,
        "merge_mining": mm,
        "unique_ids": {m.decode(): unique_id(m).hex() for m in (b"KSTM", b"KSTT", b"KSTR")},
        "slots": [[m.decode(), nonce, n, aux_slot(unique_id(m), nonce, n)]
                  for m in (b"KSTM", b"KSTR") for nonce in (0, 1, 7, 0xFFFFFFFF)
                  for n in (1, 2, 3, 5, 16, 256)],
    }, indent=0))


if __name__ == "__main__":
    main()
