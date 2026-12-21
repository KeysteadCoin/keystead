"""Litecoin BIP84 vectors (phase 8, LTC).

A separate implementation of BIP-39 seed -> BIP-32 -> BIP84 -> bech32
(BIP-173), written from the BIPs rather than the Rust code, which uses
rust-bitcoin. Test-only: it cross-checks `crates/btc/src/litecoin.rs`, and
is not product cryptography.

It must first reproduce the official BIP84 Bitcoin vectors exactly (the
three addresses and the account zpub of BIP84's "abandon ... about"
mnemonic); only then does it write the Litecoin ones, which differ only in
the coin type (2 on Litecoin mainnet, 1 on test networks) and the address
prefix ("ltc", "tltc", "rltc").

secp256k1 point arithmetic is the textbook affine formulas below: slow,
not constant-time, and fine for a handful of test keys.

Cross-checked on 2026-10-28 with embit 0.8.0 (the Specter wallet's
library, a third implementation): its addresses for the same paths and
prefixes are the ones this script writes.

Run: python tests/vectors/ltc_bip84.py > tests/vectors/ltc_bip84.json
"""

import hashlib
import hmac
import json
import sys

MNEMONIC = (
    "abandon abandon abandon abandon abandon abandon "
    "abandon abandon abandon abandon abandon about"
)

# --- secp256k1 -------------------------------------------------------------

P = 2**256 - 2**32 - 977
N = 0xFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFEBAAEDCE6AF48A03BBFD25E8CD0364141
G = (
    0x79BE667EF9DCBBAC55A06295CE870B07029BFCDB2DCE28D959F2815B16F81798,
    0x483ADA7726A3C4655DA4FBFC0E1108A8FD17B448A68554199C47D08FFB10D4B8,
)


def point_add(a, b):
    if a is None:
        return b
    if b is None:
        return a
    if a[0] == b[0] and (a[1] + b[1]) % P == 0:
        return None
    if a == b:
        lam = 3 * a[0] * a[0] * pow(2 * a[1], P - 2, P) % P
    else:
        lam = (b[1] - a[1]) * pow(b[0] - a[0], P - 2, P) % P
    x = (lam * lam - a[0] - b[0]) % P
    return (x, (lam * (a[0] - x) - a[1]) % P)


def point_mul(k):
    result, addend = None, G
    while k:
        if k & 1:
            result = point_add(result, addend)
        addend = point_add(addend, addend)
        k >>= 1
    return result


def compressed(point):
    return bytes([2 + (point[1] & 1)]) + point[0].to_bytes(32, "big")


# --- BIP-39 seed, BIP-32 ---------------------------------------------------


def seed_from(mnemonic, passphrase=""):
    return hashlib.pbkdf2_hmac(
        "sha512", mnemonic.encode(), ("mnemonic" + passphrase).encode(), 2048
    )


def master(seed):
    i = hmac.new(b"Bitcoin seed", seed, hashlib.sha512).digest()
    return int.from_bytes(i[:32], "big"), i[32:]


def child(key, chain, index):
    if index >= 0x80000000:
        data = b"\x00" + key.to_bytes(32, "big") + index.to_bytes(4, "big")
    else:
        data = compressed(point_mul(key)) + index.to_bytes(4, "big")
    i = hmac.new(chain, data, hashlib.sha512).digest()
    tweak = int.from_bytes(i[:32], "big")
    assert tweak < N
    k = (tweak + key) % N
    assert k != 0
    return k, i[32:]


def derive(seed, path):
    key, chain = master(seed)
    parent = None
    for step in path:
        parent = key
        key, chain = child(key, chain, step)
    return key, chain, parent


def hash160(data):
    return hashlib.new("ripemd160", hashlib.sha256(data).digest()).digest()


def base58check(payload):
    alphabet = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz"
    data = payload + hashlib.sha256(hashlib.sha256(payload).digest()).digest()[:4]
    n = int.from_bytes(data, "big")
    out = ""
    while n:
        n, r = divmod(n, 58)
        out = alphabet[r] + out
    return "1" * (len(data) - len(data.lstrip(b"\x00"))) + out


def account_pub(seed, path, version):
    key, chain, parent = derive(seed, path)
    fingerprint = hash160(compressed(point_mul(parent)))[:4]
    payload = (
        version
        + bytes([len(path)])
        + fingerprint
        + path[-1].to_bytes(4, "big")
        + chain
        + compressed(point_mul(key))
    )
    return base58check(payload)


# --- bech32 (BIP-173) -------------------------------------------------------

CHARSET = "qpzry9x8gf2tvdw0s3jn54khce6mua7l"


def polymod(values):
    gen = [0x3B6A57B2, 0x26508E6D, 0x1EA119FA, 0x3D4233DD, 0x2A1462B3]
    chk = 1
    for v in values:
        top = chk >> 25
        chk = (chk & 0x1FFFFFF) << 5 ^ v
        for i in range(5):
            chk ^= gen[i] if (top >> i) & 1 else 0
    return chk


def bech32_encode(hrp, data):
    expanded = [ord(c) >> 5 for c in hrp] + [0] + [ord(c) & 31 for c in hrp]
    check = polymod(expanded + data + [0] * 6) ^ 1
    checksum = [(check >> 5 * (5 - i)) & 31 for i in range(6)]
    return hrp + "1" + "".join(CHARSET[d] for d in data + checksum)


def to_5bit(data):
    acc, bits, out = 0, 0, []
    for byte in data:
        acc = acc << 8 | byte
        bits += 8
        while bits >= 5:
            bits -= 5
            out.append(acc >> bits & 31)
    if bits:
        out.append(acc << (5 - bits) & 31)
    return out


def p2wpkh(hrp, pubkey):
    return bech32_encode(hrp, [0] + to_5bit(hash160(pubkey)))


# --- vectors ----------------------------------------------------------------

H = 0x80000000


def addresses(seed, coin, hrp):
    out = []
    for chain, index in [(0, 0), (0, 1), (1, 0)]:
        key, _, _ = derive(seed, [84 + H, coin + H, H, chain, index])
        pub = compressed(point_mul(key))
        out.append(
            {
                "path": f"m/84'/{coin}'/0'/{chain}/{index}",
                "pubkey": pub.hex(),
                "address": p2wpkh(hrp, pub),
            }
        )
    return out


def require(ok, what):
    """A self-check that holds even under `python -O` (unlike assert)."""
    if not ok:
        sys.stderr.write(f"self-check failed: {what}\n")
        sys.exit(1)


def main():
    seed = seed_from(MNEMONIC)

    # Self-check against BIP84's own published vectors first: nothing is
    # written unless they all match.
    zpub = account_pub(seed, [84 + H, H, H], bytes.fromhex("04b24746"))
    require(
        zpub
        == "zpub6rFR7y4Q2AijBEqTUquhVz398htDFrtymD9xYYfG1m4wAcvPhXNfE3EfH1r1ADqtfSdVCToUG868RvUUkgDKf31mGDtKsAYz2oz2AGutZYs",
        f"BIP84 account zpub {zpub}",
    )
    btc = addresses(seed, 0, "bc")
    require(
        [a["address"] for a in btc]
        == [
            "bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu",
            "bc1qnjg0jd8228aq7egyzacy8cys3knf9xvrerkf9g",
            "bc1q8c6fshw2dlwun7ekn9qwf37cu2rn755upcp6el",
        ],
        f"BIP84 addresses {btc}",
    )
    require(
        btc[0]["pubkey"]
        == "0330d54fd0dd420a6e5f8d3624f5f3482cae350f79d5f0753bf5beef9c2d91af3c",
        "BIP84 first public key",
    )

    vectors = {
        "comment": "Litecoin BIP84 vectors from tests/vectors/ltc_bip84.py; "
        "the generator first reproduces BIP84's Bitcoin vectors.",
        "mnemonic": MNEMONIC,
        "mainnet": {
            "hrp": "ltc",
            "coin_type": 2,
            "addresses": addresses(seed, 2, "ltc"),
        },
        "testnet": {
            "hrp": "tltc",
            "coin_type": 1,
            "addresses": addresses(seed, 1, "tltc"),
        },
        "regtest": {
            "hrp": "rltc",
            "coin_type": 1,
            "addresses": addresses(seed, 1, "rltc"),
        },
    }
    json.dump(vectors, sys.stdout, indent=2)
    sys.stdout.write("\n")


if __name__ == "__main__":
    main()
