"""Solana key vectors (ADR 0091): SLIP-0010 ed25519 derivation.

A separate implementation of BIP-39 seed -> SLIP-0010 (ed25519, hardened
steps only) -> ed25519 public key (RFC 8032) -> base58 address, written
from the specifications rather than the Rust code. Test-only: it
cross-checks `crates/sol/src/keys.rs`, and is not product cryptography.

It must first reproduce SLIP-0010's own ed25519 test vector 1 (every node
of chain m/0'/1'/2'/2'/1000000000' from seed 000102...0f) and RFC 8032's
first test key; only then does it write Solana's vectors for the BIP-39
test phrase: the standard path m/44'/501'/0'/0' (Phantom and Solflare),
and the restore scan's candidates (ADR 0091 #2).

ed25519 arithmetic is the textbook extended-coordinate formulas below:
slow, not constant-time, and fine for a handful of test keys.

Run: python tests/vectors/sol_slip10.py > tests/vectors/sol_slip10.json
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


# --- ed25519 public keys (RFC 8032 section 5.1.5) ---------------------------

Q = 2**255 - 19
L = 2**252 + 27742317777372353535851937790883648493
D = -121665 * pow(121666, Q - 2, Q) % Q
GY = 4 * pow(5, Q - 2, Q) % Q


def recover_x(y, sign):
    x2 = (y * y - 1) * pow(D * y * y + 1, Q - 2, Q) % Q
    x = pow(x2, (Q + 3) // 8, Q)
    if (x * x - x2) % Q != 0:
        x = x * pow(2, (Q - 1) // 4, Q) % Q
    if x % 2 != sign:
        x = Q - x
    return x


G = (recover_x(GY, 0), GY, 1, recover_x(GY, 0) * GY % Q)


def add(p, r):
    a = (p[1] - p[0]) * (r[1] - r[0]) % Q
    b = (p[1] + p[0]) * (r[1] + r[0]) % Q
    c = 2 * p[3] * r[3] * D % Q
    d = 2 * p[2] * r[2] % Q
    e, f, g, h = b - a, d - c, d + c, b + a
    return (e * f % Q, g * h % Q, f * g % Q, e * h % Q)


def mul(s, p):
    out = (0, 1, 1, 0)
    while s:
        if s & 1:
            out = add(out, p)
        p = add(p, p)
        s >>= 1
    return out


def public_key(secret):
    h = hashlib.sha512(secret).digest()
    a = int.from_bytes(h[:32], "little")
    a &= (1 << 254) - 8
    a |= 1 << 254
    x, y, z, _ = mul(a, G)
    zi = pow(z, Q - 2, Q)
    x, y = x * zi % Q, y * zi % Q
    return (y | ((x & 1) << 255)).to_bytes(32, "little")


# --- SLIP-0010 ed25519 -------------------------------------------------------


def slip10(seed, path):
    i = hmac.new(b"ed25519 seed", seed, hashlib.sha512).digest()
    key, chain = i[:32], i[32:]
    nodes = [(key, chain)]
    for index in path:
        if index < H:
            raise ValueError("ed25519 has hardened steps only")
        i = hmac.new(chain, b"\x00" + key + index.to_bytes(4, "big"), hashlib.sha512).digest()
        key, chain = i[:32], i[32:]
        nodes.append((key, chain))
    return nodes


def base58(data):
    alphabet = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz"
    n = int.from_bytes(data, "big")
    out = ""
    while n:
        n, r = divmod(n, 58)
        out = alphabet[r] + out
    return "1" * (len(data) - len(data.lstrip(b"\x00"))) + out


def path_text(path):
    return "m" + "".join(f"/{i - H}'" for i in path)


def main():
    # RFC 8032 section 7.1, TEST 1.
    require(
        public_key(bytes.fromhex("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")).hex()
        == "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
        "RFC 8032 test 1 public key",
    )
    # SLIP-0010 test vector 1 for ed25519: every node of the chain.
    expected = [
        ("2b4be7f19ee27bbf30c667b642d5f4aa69fd169872f8fc3059c08ebae2eb19e7", "90046a93de5380a72b5e45010748567d5ea02bbf6522f979e05c0d8d8ca9fffb", "a4b2856bfec510abab89753fac1ac0e1112364e7d250545963f135f2a33188ed"),
        ("68e0fe46dfb67e368c75379acec591dad19df3cde26e63b93a8e704f1dade7a3", "8b59aa11380b624e81507a27fedda59fea6d0b779a778918a2fd3590e16e9c69", "8c8a13df77a28f3445213a0f432fde644acaa215fc72dcdf300d5efaa85d350c"),
        ("b1d0bad404bf35da785a64ca1ac54b2617211d2777696fbffaf208f746ae84f2", "a320425f77d1b5c2505a6b1b27382b37368ee640e3557c315416801243552f14", "1932a5270f335bed617d5b935c80aedb1a35bd9fc1e31acafd5372c30f5c1187"),
        ("92a5b23c0b8a99e37d07df3fb9966917f5d06e02ddbd909c7e184371463e9fc9", "2e69929e00b5ab250f49c3fb1c12f252de4fed2c1db88387094a0f8c4c9ccd6c", "ae98736566d30ed0e9d2f4486a64bc95740d89c7db33f52121f8ea8f76ff0fc1"),
        ("30d1dc7e5fc04c31219ab25a27ae00b50f6fd66622f6e9c913253d6511d1e662", "8f6d87f93d750e0efccda017d662a1b31a266e4a6f5993b15f5c1f07f74dd5cc", "8abae2d66361c879b900d204ad2cc4984fa2aa344dd7ddc46007329ac76c429c"),
        ("8f94d394a8e8fd6b1bc2f3f49f5c47e385281d5c17e65324b0f62483e37e8793", "68789923a0cac2cd5a29172a475fe9e0fb14cd6adb5ad98a3fa70333e7afa230", "3c24da049451555d51a7014a37337aa4e12d41e485abccfa46b47dfb2af54b7a"),
    ]
    nodes = slip10(bytes.fromhex("000102030405060708090a0b0c0d0e0f"), [H, 1 + H, 2 + H, 2 + H, 1_000_000_000 + H])
    for depth, ((key, chain), (k, c, p)) in enumerate(zip(nodes, expected)):
        require(key.hex() == k and chain.hex() == c, f"SLIP-0010 vector 1 depth {depth}")
        require(public_key(key).hex() == p, f"SLIP-0010 vector 1 public key depth {depth}")

    seed = hashlib.pbkdf2_hmac("sha512", MNEMONIC.encode(), b"mnemonic", 2048)

    def entry(label, path):
        key = slip10(seed, path)[-1][0]
        pub = public_key(key)
        return {"label": label, "path": path_text(path), "public_key": pub.hex(), "address": base58(pub)}

    candidates = [entry("standard (Phantom, Solflare)", [44 + H, 501 + H, H, H])]
    candidates.append(entry("Solana CLI --derivation-path", [44 + H, 501 + H]))
    for n in range(3):
        candidates.append(entry(f"Ledger-style account {n}", [44 + H, 501 + H, n + H]))
    for n in range(1, 3):
        candidates.append(entry(f"Phantom account {n + 1}", [44 + H, 501 + H, n + H, H]))
    # The Solana CLI without a derivation path: the seed's first 32 bytes
    # are the key itself (no SLIP-0010).
    raw = public_key(seed[:32])
    candidates.append({"label": "Solana CLI without a derivation path", "path": "seed[0..32]", "public_key": raw.hex(), "address": base58(raw)})

    json.dump(
        {
            "comment": "Solana vectors from tests/vectors/sol_slip10.py; the generator first "
            "reproduces SLIP-0010 ed25519 vector 1 and RFC 8032 test 1. Still to check: the "
            "standard address against a real Phantom or Solflare wallet.",
            "mnemonic": MNEMONIC,
            "candidates": candidates,
        },
        sys.stdout,
        indent=2,
    )
    sys.stdout.write("\n")


if __name__ == "__main__":
    main()
