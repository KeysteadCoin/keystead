"""Ethereum key vectors (ADR 0098 #1): BIP-44 secp256k1 derivation.

A separate implementation of BIP-39 seed -> BIP-32 (secp256k1) ->
uncompressed public key -> Keccak-256 -> EIP-55 address, written from the
specifications rather than the Rust code. Test-only: it cross-checks
`crates/eth/src/keys.rs` and `address.rs`, and is not product cryptography.

Before writing anything it must reproduce:
- Keccak-256 of "" and of "abc" (the original Keccak, not NIST SHA3-256),
  and the same sponge with SHA3's padding against hashlib at 0 to 409 bytes;
- BIP-32's test vector 1 (seed 000102...0f), every node of m/0'/1/2'/2/1000000000;
- EIP-55's own examples, all-caps, all-lower and mixed;
- MetaMask's first account for the BIP-39 test phrase,
  0x9858EfFD232B4033E47d90003D41EC34EcaEda94 (the address every
  MetaMask-compatible wallet shows for it).

Then it writes the first five accounts m/44'/60'/0'/0/i for that phrase.
secp256k1 arithmetic is textbook affine formulas: slow, not constant-time,
and fine for a handful of test keys.

Run: python tests/vectors/eth_bip44.py > tests/vectors/eth_bip44.json
"""

import hashlib
import hmac
import json
import sys

MNEMONIC = (
    "abandon abandon abandon abandon abandon abandon "
    "abandon abandon abandon abandon abandon about"
)
H = 0x80000000


def require(ok, what):
    """A self-check that holds even under `python -O` (unlike assert)."""
    if not ok:
        sys.stderr.write(f"self-check failed: {what}\n")
        sys.exit(1)


# --- Keccak-256 (FIPS 202's permutation, Keccak's original 0x01 padding) ----

RC = [
    0x0000000000000001, 0x0000000000008082, 0x800000000000808A,
    0x8000000080008000, 0x000000000000808B, 0x0000000080000001,
    0x8000000080008081, 0x8000000000008009, 0x000000000000008A,
    0x0000000000000088, 0x0000000080008009, 0x000000008000000A,
    0x000000008000808B, 0x800000000000008B, 0x8000000000008089,
    0x8000000000008003, 0x8000000000008002, 0x8000000000000080,
    0x000000000000800A, 0x800000008000000A, 0x8000000080008081,
    0x8000000000008080, 0x0000000080000001, 0x8000000080008008,
]
ROT = [
    [0, 36, 3, 41, 18],
    [1, 44, 10, 45, 2],
    [62, 6, 43, 15, 61],
    [28, 55, 25, 21, 56],
    [27, 20, 39, 8, 14],
]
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
        a = [
            [b[x][y] ^ ((~b[(x + 1) % 5][y]) & b[(x + 2) % 5][y]) for y in range(5)]
            for x in range(5)
        ]
        a[0][0] ^= rc
    return a


def keccak256(data, pad=0x01):
    """Keccak-256; `pad=0x06` gives NIST SHA3-256 from the same sponge, which
    the self-checks compare with Python's own hashlib."""
    rate = 136
    msg = bytearray(data) + bytes([pad])
    while len(msg) % rate:
        msg.append(0)
    msg[-1] |= 0x80
    a = [[0] * 5 for _ in range(5)]
    for off in range(0, len(msg), rate):
        block = msg[off : off + rate]
        for i in range(rate // 8):
            x, y = i % 5, i // 5
            a[x][y] ^= int.from_bytes(block[8 * i : 8 * i + 8], "little")
        a = keccak_f(a)
    out = b""
    for i in range(4):
        out += a[i % 5][i // 5].to_bytes(8, "little")
    return out


# --- secp256k1 ---------------------------------------------------------------

P = 2**256 - 2**32 - 977
N = 0xFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFEBAAEDCE6AF48A03BBFD25E8CD0364141
G = (
    0x79BE667EF9DCBBAC55A06295CE870B07029BFCDB2DCE28D959F2815B16F81798,
    0x483ADA7726A3C4655DA4FBFC0E1108A8FD17B448A68554199C47D08FFB10D4B8,
)


def add(p, q):
    if p is None:
        return q
    if q is None:
        return p
    if p[0] == q[0] and (p[1] + q[1]) % P == 0:
        return None
    if p == q:
        lam = 3 * p[0] * p[0] * pow(2 * p[1], -1, P) % P
    else:
        lam = (q[1] - p[1]) * pow(q[0] - p[0], -1, P) % P
    x = (lam * lam - p[0] - q[0]) % P
    return (x, (lam * (p[0] - x) - p[1]) % P)


def mul(k, p=G):
    r = None
    while k:
        if k & 1:
            r = add(r, p)
        p = add(p, p)
        k >>= 1
    return r


def compressed(pt):
    return bytes([2 + (pt[1] & 1)]) + pt[0].to_bytes(32, "big")


# --- BIP-32 private derivation -------------------------------------------------


def master(seed):
    i = hmac.new(b"Bitcoin seed", seed, hashlib.sha512).digest()
    return int.from_bytes(i[:32], "big"), i[32:]


def child(k, chain, index):
    if index & H:
        data = b"\x00" + k.to_bytes(32, "big") + index.to_bytes(4, "big")
    else:
        data = compressed(mul(k)) + index.to_bytes(4, "big")
    i = hmac.new(chain, data, hashlib.sha512).digest()
    il = int.from_bytes(i[:32], "big")
    require(il < N, "IL in range")
    k2 = (il + k) % N
    require(k2 != 0, "child key non-zero")
    return k2, i[32:]


def derive(seed, path):
    k, c = master(seed)
    for idx in path:
        k, c = child(k, c, idx)
    return k, c


def b58check(payload):
    alphabet = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz"
    full = payload + hashlib.sha256(hashlib.sha256(payload).digest()).digest()[:4]
    n = int.from_bytes(full, "big")
    s = ""
    while n:
        n, r = divmod(n, 58)
        s = alphabet[r] + s
    return "1" * (len(full) - len(full.lstrip(b"\x00"))) + s


def xprv(k, chain, depth, parent_fp, index):
    return b58check(
        bytes.fromhex("0488ade4")
        + bytes([depth])
        + parent_fp
        + index.to_bytes(4, "big")
        + chain
        + b"\x00"
        + k.to_bytes(32, "big")
    )


def fingerprint(k):
    sha = hashlib.sha256(compressed(mul(k))).digest()
    return hashlib.new("ripemd160", sha).digest()[:4]


# --- Ethereum addresses ----------------------------------------------------------


def address_bytes(k):
    x, y = mul(k)
    return keccak256(x.to_bytes(32, "big") + y.to_bytes(32, "big"))[12:]


def eip55(addr20):
    hexaddr = addr20.hex()
    h = keccak256(hexaddr.encode()).hex()
    return "0x" + "".join(
        ch.upper() if ch.isalpha() and int(h[i], 16) >= 8 else ch
        for i, ch in enumerate(hexaddr)
    )


def self_checks():
    require(
        keccak256(b"").hex()
        == "c5d2460186f7233c927e7db2dcc703c0e500b653ca82273b7bfad8045d85a470",
        "keccak256('')",
    )
    require(
        keccak256(b"abc").hex()
        == "4e03657aea45a94fc7d47ba826c8d667c0d1e6e33a64a036ec44f58fa12d6c45",
        "keccak256('abc')",
    )
    # The same sponge with SHA3's padding must match hashlib's SHA3-256 at
    # every length up to three blocks: this covers absorbing several blocks
    # and the 135-byte edge, where both padding bits share one byte.
    for n in range(0, 3 * 136 + 2):
        data = bytes((7 * i + n) & 0xFF for i in range(n))
        require(
            keccak256(data, pad=0x06) == hashlib.sha3_256(data).digest(),
            f"sponge against hashlib.sha3_256, {n} bytes",
        )

    # BIP-32 test vector 1, chain m/0'/1/2'/2/1000000000.
    seed = bytes.fromhex("000102030405060708090a0b0c0d0e0f")
    expected = [
        "xprv9s21ZrQH143K3QTDL4LXw2F7HEK3wJUD2nW2nRk4stbPy6cq3jPPqjiChkVvvNKmPGJxWUtg6LnF5kejMRNNU3TGtRBeJgk33yuGBxrMPHi",
        "xprv9uHRZZhk6KAJC1avXpDAp4MDc3sQKNxDiPvvkX8Br5ngLNv1TxvUxt4cV1rGL5hj6KCesnDYUhd7oWgT11eZG7XnxHrnYeSvkzY7d2bhkJ7",
        "xprv9wTYmMFdV23N2TdNG573QoEsfRrWKQgWeibmLntzniatZvR9BmLnvSxqu53Kw1UmYPxLgboyZQaXwTCg8MSY3H2EU4pWcQDnRnrVA1xe8fs",
        "xprv9z4pot5VBttmtdRTWfWQmoH1taj2axGVzFqSb8C9xaxKymcFzXBDptWmT7FwuEzG3ryjH4ktypQSAewRiNMjANTtpgP4mLTj34bhnZX7UiM",
        "xprvA2JDeKCSNNZky6uBCviVfJSKyQ1mDYahRjijr5idH2WwLsEd4Hsb2Tyh8RfQMuPh7f7RtyzTtdrbdqqsunu5Mm3wDvUAKRHSC34sJ7in334",
        "xprvA41z7zogVVwxVSgdKUHDy1SKmdb533PjDz7J6N6mV6uS3ze1ai8FHa8kmHScGpWmj4WggLyQjgPie1rFSruoUihUZREPSL39UNdE3BBDu76",
    ]
    path = [0 | H, 1, 2 | H, 2, 1000000000]
    k, c = master(seed)
    require(xprv(k, c, 0, b"\x00" * 4, 0) == expected[0], "BIP-32 vector 1, m")
    for depth, idx in enumerate(path, start=1):
        fp = fingerprint(k)
        k, c = child(k, c, idx)
        require(
            xprv(k, c, depth, fp, idx) == expected[depth],
            f"BIP-32 vector 1, depth {depth}",
        )

    # EIP-55's examples.
    for a in [
        "0x52908400098527886E0F7030069857D2E4169EE7",
        "0x8617E340B3D01FA5F11F306F4090FD50E238070D",
        "0xde709f2102306220921060314715629080e2fb77",
        "0x27b1fdb04752bbc536007a920d24acb045561c26",
        "0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed",
        "0xfB6916095ca1df60bB79Ce92cE3Ea74c37c5d359",
        "0xdbF03B407c01E7cD3CBea99509d93f8DDDC8C6FB",
        "0xD1220A0cf47c7B9Be7A2E6BA89F429762e7b9aDb",
    ]:
        require(eip55(bytes.fromhex(a[2:])) == a, f"EIP-55 {a}")


def main():
    self_checks()
    seed = hashlib.pbkdf2_hmac("sha512", MNEMONIC.encode(), b"mnemonic", 2048)
    accounts = []
    for i in range(5):
        k, _ = derive(seed, [44 | H, 60 | H, 0 | H, 0, i])
        x, y = mul(k)
        accounts.append(
            {
                "path": f"m/44'/60'/0'/0/{i}",
                "private_key": k.to_bytes(32, "big").hex(),
                "public_key": (b"\x04" + x.to_bytes(32, "big") + y.to_bytes(32, "big")).hex(),
                "address": eip55(address_bytes(k)),
            }
        )
    require(
        accounts[0]["address"] == "0x9858EfFD232B4033E47d90003D41EC34EcaEda94",
        "MetaMask's first account for the test phrase",
    )
    json.dump(
        {
            "comment": "Ethereum vectors from tests/vectors/eth_bip44.py; the generator first reproduces Keccak-256 of '' and 'abc', BIP-32 vector 1, EIP-55's examples, and MetaMask's first account for the test phrase.",
            "mnemonic": MNEMONIC,
            "seed": seed.hex(),
            "accounts": accounts,
        },
        sys.stdout,
        indent=2,
    )
    sys.stdout.write("\n")


if __name__ == "__main__":
    main()
