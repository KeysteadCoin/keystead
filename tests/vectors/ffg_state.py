# Separate implementation of finality.md §3's shuffle (Ethereum phase0's
# compute_shuffled_index, written from the phase0 spec text) and §14's
# finality-state commitment, written from the spec text, not from the Rust.
import hashlib, json, struct


def sha(b): return hashlib.sha256(b).digest()


def tagged(tag, data):
    t = sha(tag.encode()); return sha(t + t + data)


def chunked(name, items):
    # ADR 0082: a list commits its count and the hash of each run of
    # 1,024 items' encodings: Tagged(name, count:u32 | chunk ...), each
    # chunk Tagged(name with "-chunk" before its version, then "/v1",
    # items ...).
    base = name.rsplit("/", 1)[0]
    chunks = [tagged("%s-chunk/v1" % base, b"".join(items[i:i + 1024]))
              for i in range(0, len(items), 1024)]
    return tagged(name, u32(len(items)) + b"".join(chunks))


def u8(n): return struct.pack('<B', n)
def u32(n): return struct.pack('<I', n)
def u64(n): return struct.pack('<Q', n)


# phase0: SHUFFLE_ROUND_COUNT = 90; bytes_to_uint64 is little-endian.
def shuffled_index(index, count, seed):
    for r in range(90):
        pivot = int.from_bytes(sha(seed + u8(r))[:8], 'little') % count
        flip = (pivot + count - index) % count
        position = max(index, flip)
        source = sha(seed + u8(r) + u32(position // 256))
        byte = source[(position % 256) // 8]
        if (byte >> (position % 8)) % 2:
            index = flip
    return index


def h(n): return bytes([n]) * 32
def key(n): return bytes([n]) * 48
def outpoint(n, vout): return h(n) + u32(vout)
UNSET = 2**64 - 1


def checkpoint(epoch, hsh, frontier): return u64(epoch) + hsh + u32(frontier)


# §14, with one more validator flag (128, dormant during the previous
# epoch) that the Rust adds as a precision.
# key, score, flags, dormant_count, wait (ADR 0078: epochs waiting to go dormant or return)
validators = [(key(1), 0, 2 | 8 | 128, 0, 0), (key(2), 12, 1 | 4 | 16, 3, 2)]
stakes = [  # outpoint, key, amount, state, created, spent_at, spend_txid, activation, exit, withdrawable
    (outpoint(0xa1, 0), key(1), 10 * 10**8, 2, 7, 2**32 - 1, bytes(32), 9, UNSET, UNSET),
    (outpoint(0xa2, 1), key(2), 25 * 10**8, 5, 8, 60, h(0xc1), 9, 14, 18),
    # One txid, vouts 256 and 1: entries go in outpoint order, txid then the
    # vout as a number, so 1 comes first though its little-endian bytes sort
    # after 256's.
    (outpoint(0xa3, 256), key(1), 10 * 10**8, 0, 9, 2**32 - 1, bytes(32), UNSET, UNSET, UNSET),
    (outpoint(0xa3, 1), key(1), 10 * 10**8, 1, 9, 2**32 - 1, bytes(32), UNSET, UNSET, UNSET),
]
stakes.sort(key=lambda e: (e[0][:32], int.from_bytes(e[0][32:], 'little')))
unbonding = [(outpoint(0xc1, 0), key(2), h(0xc1), 25 * 10**8, 18)]  # outpoint, key, spend_txid, amount (a precision), withdrawable
proven = [(key(1), 1), (key(2), 2)]
banned = [key(9)]

v_items = [k + u64(s) + u8(f) + u8(d) + u8(w) for k, s, f, d, w in validators]
s_items = [o + k + u64(a) + u8(st) + u32(c) + u32(sp) + t + u64(ae) + u64(ee) + u64(we)
           for o, k, a, st, c, sp, t, ae, ee, we in stakes]
u_items = [o + k + t + u64(a) + u64(w) for o, k, t, a, w in unbonding]
p_items = [k + u32(n) for k, n in proven]
b_items = list(banned)

state = (u8(1) + u8(1) + u8(1) + u64(2)  # on, hysteresis, first_on: 1 | epoch (ADR 0109)
         + checkpoint(3, h(0x31), 15) + checkpoint(4, h(0x41), 20)
         + u8(0b0011) + checkpoint(3, h(0x31), 0) + u64(7)
         + u64(100) + u64(200) + u64(300) + u64(400)  # activation, exit, return, dormancy credits (ADR 0078)
         + u32(20) + u32(15) + u32(20)
         + chunked("KSTD/ffg-validators/v2", v_items)
         + chunked("KSTD/ffg-stakes/v2", s_items)
         + chunked("KSTD/ffg-unbonding/v2", u_items)
         + chunked("KSTD/ffg-proven/v2", p_items)
         + chunked("KSTD/ffg-banned/v2", b_items))

seed = tagged("KSTD/ffg/seed", h(0x77) + u64(5))
print(json.dumps({
    "comment": "finality.md §3 (phase0 shuffle) and §14 (the state commitment). Computed by tests/vectors/ffg_state.py, a separate Python implementation (not by the Rust code).",
    "seed": seed.hex(),
    "shuffles": [{"count": n, "order": [shuffled_index(i, n, seed) for i in range(n)]} for n in [1, 2, 5, 33, 300]],
    "empty_state": tagged("KSTD/ffg-state/v1",
                          u8(0) * 3 + checkpoint(0, bytes(32), 0) * 2 + u8(0) + checkpoint(0, bytes(32), 0)
                          + u64(0) * 5 + u32(0) * 3
                          + chunked("KSTD/ffg-validators/v2", []) + chunked("KSTD/ffg-stakes/v2", [])
                          + chunked("KSTD/ffg-unbonding/v2", []) + chunked("KSTD/ffg-proven/v2", [])
                          + chunked("KSTD/ffg-banned/v2", [])).hex(),
    "state": tagged("KSTD/ffg-state/v1", state).hex(),
}, indent=1))
