"""Swap recovery note vectors (ADR 0090 #4).

A separate implementation of the note's layout, its key derivation and its
encryption, written from the ADR rather than the Rust code. Test-only: it
cross-checks `crates/wallet-core/src/swap_note.rs`, and is not product
cryptography.

- Key: HKDF-SHA-256 (RFC 5869) over the 64-byte BIP-39 seed, no salt
  (so HashLen zero bytes), info "keystead/swap-note/v1/{network}/{n}",
  32 bytes out.
- Cipher: ChaCha20 (RFC 8439 section 2.4) with a zero 96-bit nonce and the
  block counter starting at 0. No tag.
- Plaintext, 80 bytes (the KSTD data output's and Bitcoin OP_RETURN's
  most): one byte with the version (1) in its high nibble, bit 3 clear, the
  other side's coin in bits 1-2 (0 Bitcoin, 1 Litecoin; 2 and 3 refused;
  always 0 in a Bitcoin or Litecoin lock's note) and the role (0 maker, 1
  taker) in bit 0 | the other side's compressed key (33) | the secret's
  hash (32) | our lock's timeout (u32 big-endian) | their lock's timeout
  (u32 big-endian) | the other side's lock amount in its chain's base units
  (u48 big-endian). Notes from before Litecoin swaps had bits 1-3 clear, so
  they read as Bitcoin, unchanged.

The `cryptography` package isn't needed: HKDF is a few lines over hmac, and
ChaCha20 is the RFC's reference block function below, checked against the
RFC's own test vectors before anything is written.

Run: python tests/vectors/swap_note.py > tests/vectors/swap_note.json
"""

import hashlib
import hmac
import json
import struct

# --- HKDF-SHA-256 (RFC 5869) ---------------------------------------------


def hkdf_sha256(ikm, info, length):
    prk = hmac.new(b"\x00" * 32, ikm, hashlib.sha256).digest()
    out, block, counter = b"", b"", 1
    while len(out) < length:
        block = hmac.new(prk, block + info + bytes([counter]), hashlib.sha256).digest()
        out += block
        counter += 1
    return out[:length]


# --- ChaCha20 (RFC 8439 section 2.3, 2.4) --------------------------------


def _rotl(v, c):
    return ((v << c) & 0xFFFFFFFF) | (v >> (32 - c))


def _quarter(s, a, b, c, d):
    s[a] = (s[a] + s[b]) & 0xFFFFFFFF
    s[d] = _rotl(s[d] ^ s[a], 16)
    s[c] = (s[c] + s[d]) & 0xFFFFFFFF
    s[b] = _rotl(s[b] ^ s[c], 12)
    s[a] = (s[a] + s[b]) & 0xFFFFFFFF
    s[d] = _rotl(s[d] ^ s[a], 8)
    s[c] = (s[c] + s[d]) & 0xFFFFFFFF
    s[b] = _rotl(s[b] ^ s[c], 7)


def chacha20_block(key, counter, nonce):
    state = (
        [0x61707865, 0x3320646E, 0x79622D32, 0x6B206574]
        + list(struct.unpack("<8I", key))
        + [counter]
        + list(struct.unpack("<3I", nonce))
    )
    w = list(state)
    for _ in range(10):
        _quarter(w, 0, 4, 8, 12)
        _quarter(w, 1, 5, 9, 13)
        _quarter(w, 2, 6, 10, 14)
        _quarter(w, 3, 7, 11, 15)
        _quarter(w, 0, 5, 10, 15)
        _quarter(w, 1, 6, 11, 12)
        _quarter(w, 2, 7, 8, 13)
        _quarter(w, 3, 4, 9, 14)
    return struct.pack("<16I", *[(x + y) & 0xFFFFFFFF for x, y in zip(w, state)])


def chacha20(key, counter, nonce, data):
    out = bytearray()
    for i in range(0, len(data), 64):
        stream = chacha20_block(key, counter + i // 64, nonce)
        out += bytes(a ^ b for a, b in zip(data[i : i + 64], stream))
    return bytes(out)


def _self_test():
    # RFC 8439 section 2.3.2: the block function.
    key = bytes(range(32))
    nonce = bytes.fromhex("000000090000004a00000000")
    assert chacha20_block(key, 1, nonce).hex() == (
        "10f1e7e4d13b5915500fdd1fa32071c4c7d1f4c733c068030422aa9ac3d46c4e"
        "d2826446079faa0914c2d705d98b02a2b5129cd1de164eb9cbd083e8a2503c4e"
    )
    # RFC 8439 section 2.4.2: encryption.
    plain = (
        b"Ladies and Gentlemen of the class of '99: If I could offer you only "
        b"one tip for the future, sunscreen would be it."
    )
    nonce = bytes.fromhex("000000000000004a00000000")
    assert chacha20(key, 1, nonce, plain).hex() == (
        "6e2e359a2568f98041ba0728dd0d6981e97e7aec1d4360c20a27afccfd9fae0b"
        "f91b65c5524733ab8f593dabcd62b3571639d624e65152ab8f530c359f0861d8"
        "07ca0dbf500d6a6156a38e088a22b65e52bc514d16ccf806818ce91ab7793736"
        "5af90bbf74a35be6b40b8eedf2785e42874d"
    )
    # RFC 8439 appendix A.1, test vector 1: all-zero key and nonce,
    # counter 0, the case the note uses.
    assert chacha20_block(bytes(32), 0, bytes(12)).hex() == (
        "76b8e0ada0f13d90405d6ae55386bd28bdd219b8a08ded1aa836efcc8b770dc7"
        "da41597c5157488d7724e03fb8d84a376a43b8f41518a11cc387b669b2ee6586"
    )
    # RFC 5869 test case 1 (with its own salt), to check the HMAC steps.
    prk = hmac.new(
        bytes.fromhex("000102030405060708090a0b0c"),
        bytes.fromhex("0b" * 22),
        hashlib.sha256,
    ).digest()
    assert prk.hex() == "077709362c2e32df0ddc3f0dc47bba6390b6c73bb50f9c3122ec844ad7c2b3e5"


# --- The note ------------------------------------------------------------

P = 2**256 - 2**32 - 977


def on_curve(key):
    """A compressed secp256k1 point: prefix 2 or 3, x below p, x^3 + 7 a square."""
    if len(key) != 33 or key[0] not in (2, 3):
        return False
    x = int.from_bytes(key[1:], "big")
    if x >= P:
        return False
    y2 = (pow(x, 3, P) + 7) % P
    return pow(y2, (P - 1) // 2, P) in (0, 1)


def plaintext(version, low, their_key, hash_, our_timeout, their_timeout, amount):
    """`low` is byte 0's low nibble: (coin << 1) | role for a valid note."""
    assert 0 <= version < 16 and 0 <= low < 16 and 0 <= amount < 2**48
    out = (
        bytes([(version << 4) | low])
        + their_key
        + hash_
        + struct.pack(">II", our_timeout, their_timeout)
        + amount.to_bytes(6, "big")
    )
    assert len(out) == 80
    return out


def note_key(seed, network, n):
    return hkdf_sha256(seed, f"keystead/swap-note/v1/{network}/{n}".encode(), 32)


def seal(seed, network, n, plain):
    return chacha20(note_key(seed, network, n), 0, bytes(12), plain)


G = bytes.fromhex("0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798")
G2 = bytes.fromhex("02c6047f9441ed7d6d3045406e95c07cd85c778e4b8cef3ca7abac09b95c709ee5")
G3 = bytes.fromhex("03f9308a019258c31049344f85f89d5229b531c845836f99b08601f113bce036f9")


def main():
    _self_test()
    assert on_curve(G) and on_curve(G2) and on_curve(G3)
    seed_a = bytes(range(64))
    seed_b = hashlib.sha512(b"keystead swap note vectors").digest()
    valid = []
    cases = [
        (seed_a, "regtest", 0, 0, G, sha256_of(b"secret 0"), 1440, 72, 1_234_567),
        (seed_a, "regtest", 1, 1, G2, sha256_of(b"secret 1"), 720, 144, 500_000_000),
        (seed_a, "testnet", 0, 0, G, sha256_of(b"secret 0"), 1440, 72, 1_234_567),
        (seed_a, "mainnet", 7, 1, G3, bytes(32), 0, 0xFFFFFFFF, 0),
        (seed_b, "regtest", 0x7FFFFFFF, 0, G3, bytes([0xAB] * 32), 0x01020304, 0xA0B0C0D0, 2**48 - 1),
        (seed_b, "testnet", 100, 1, G2, sha256_of(b"x"), 2016, 1, 0x0102030405),
    ]
    # Every case above is a Bitcoin swap (coin 0), as before Litecoin swaps;
    # these two are KSTD locks whose other side is Litecoin (coin 1).
    cases = [c + (0,) for c in cases] + [
        (seed_a, "regtest", 2, 0, G2, sha256_of(b"secret 2"), 1440, 288, 75_000_000, 1),
        (seed_b, "testnet", 5, 1, G3, sha256_of(b"y"), 720, 576, 2**40 + 3, 1),
    ]
    for seed, network, n, role, key, hash_, ours, theirs, amount, coin in cases:
        plain = plaintext(1, (coin << 1) | role, key, hash_, ours, theirs, amount)
        valid.append(
            {
                "seed": seed.hex(),
                "network": network,
                "counter": n,
                "key": note_key(seed, network, n).hex(),
                "role": role,
                "coin": coin,
                "their_key": key.hex(),
                "hash": hash_.hex(),
                "our_timeout": ours,
                "their_timeout": theirs,
                "their_amount": amount,
                "plaintext": plain.hex(),
                "ciphertext": seal(seed, network, n, plain).hex(),
            }
        )
    # Notes that decrypt but must be refused on parsing.
    invalid = []
    bad_x = bytes([2]) + (5).to_bytes(32, "big")
    assert not on_curve(bad_x)
    for why, plain in [
        ("version 2", plaintext(2, 0, G, bytes(32), 1, 2, 3)),
        ("version 0", plaintext(0, 0, G, bytes(32), 1, 2, 3)),
        ("coin 2", plaintext(1, 4, G, bytes(32), 1, 2, 3)),
        ("coin 3, taker", plaintext(1, 7, G, bytes(32), 1, 2, 3)),
        ("bit 3 set", plaintext(1, 8, G, bytes(32), 1, 2, 3)),
        ("role 15", plaintext(1, 15, G, bytes(32), 1, 2, 3)),
        ("uncompressed prefix 04", plaintext(1, 0, bytes([4]) + G[1:], bytes(32), 1, 2, 3)),
        ("x not on the curve", plaintext(1, 0, bad_x, bytes(32), 1, 2, 3)),
        ("x not below p", plaintext(1, 1, bytes([3]) + bytes([0xFF] * 32), bytes(32), 1, 2, 3)),
    ]:
        invalid.append(
            {
                "why": why,
                "seed": seed_a.hex(),
                "network": "regtest",
                "counter": 3,
                "ciphertext": seal(seed_a, "regtest", 3, plain).hex(),
            }
        )
    print(json.dumps({"valid": valid, "invalid": invalid}, indent=2))


def sha256_of(b):
    return hashlib.sha256(b).digest()


if __name__ == "__main__":
    main()
