"""Ethereum transaction vectors (ADR 0098 #2): EIP-1559 payments, signed.

A separate implementation of RLP, EIP-1559's signing hash and signed
bytes, and secp256k1 ECDSA with RFC 6979 deterministic nonces and low-s
(as k256 signs), written from the specifications rather than the Rust
code. Test-only: it cross-checks `crates/eth/src/tx.rs` and
`transfer.rs`, and is not product cryptography. Keccak-256, secp256k1
arithmetic and the test key come from `eth_bip44.py` beside it, which
checks itself on import's use below.

Before writing anything it must reproduce:
- RLP's examples from the Ethereum wiki;
- RFC 6979 for secp256k1 and SHA-256 with key 1 and the message
  "Satoshi Nakamoto" (the k, r and s every library pins);
- EIP-155's example: its signing hash, and v, r and s.

Then it writes EIP-1559 payments signed by MetaMask's first account for
the BIP-39 test phrase: plain ETH, a USDC `transfer`, and edge values.

Run: python tests/vectors/eth_tx.py > tests/vectors/eth_tx.json
"""

import hashlib
import hmac
import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import eth_bip44 as base  # noqa: E402

N = base.N
G = base.G
require = base.require
keccak256 = base.keccak256


# --- RLP -----------------------------------------------------------------------


def rlp_bytes(b):
    if len(b) == 1 and b[0] < 0x80:
        return bytes(b)
    return rlp_len(len(b), 0x80) + bytes(b)


def rlp_len(n, offset):
    if n <= 55:
        return bytes([offset + n])
    nb = n.to_bytes((n.bit_length() + 7) // 8, "big")
    return bytes([offset + 55 + len(nb)]) + nb


def rlp_int(n):
    return rlp_bytes(n.to_bytes((n.bit_length() + 7) // 8, "big") if n else b"")


def rlp_list(items):
    payload = b"".join(items)
    return rlp_len(len(payload), 0xC0) + payload


# --- ECDSA with RFC 6979 ----------------------------------------------------------


def rfc6979_k(x, h1):
    xb = x.to_bytes(32, "big")
    hb = (int.from_bytes(h1, "big") % N).to_bytes(32, "big")
    v = b"\x01" * 32
    k = b"\x00" * 32
    k = hmac.new(k, v + b"\x00" + xb + hb, hashlib.sha256).digest()
    v = hmac.new(k, v, hashlib.sha256).digest()
    k = hmac.new(k, v + b"\x01" + xb + hb, hashlib.sha256).digest()
    v = hmac.new(k, v, hashlib.sha256).digest()
    while True:
        v = hmac.new(k, v, hashlib.sha256).digest()
        candidate = int.from_bytes(v, "big")
        if 1 <= candidate < N:
            return candidate
        k = hmac.new(k, v + b"\x00", hashlib.sha256).digest()
        v = hmac.new(k, v, hashlib.sha256).digest()


def sign(x, h):
    """(r, s, y_parity), low-s; the parity flips with s."""
    k = rfc6979_k(x, h)
    rx, ry = base.mul(k)
    r = rx % N
    s = pow(k, -1, N) * (int.from_bytes(h, "big") + r * x) % N
    require(r != 0 and s != 0 and rx < N, "a usable signature")
    parity = ry & 1
    if s > N // 2:
        s = N - s
        parity ^= 1
    return r, s, parity


# --- EIP-1559 ---------------------------------------------------------------------


def fields(tx):
    return [
        rlp_int(tx["chain_id"]),
        rlp_int(tx["nonce"]),
        rlp_int(tx["max_priority_fee_per_gas"]),
        rlp_int(tx["max_fee_per_gas"]),
        rlp_int(tx["gas_limit"]),
        rlp_bytes(bytes.fromhex(tx["to"][2:])),
        rlp_int(tx["value"]),
        rlp_bytes(bytes.fromhex(tx["data"])),
        rlp_list([]),
    ]


def signing_hash(tx):
    return keccak256(b"\x02" + rlp_list(fields(tx)))


def signed(tx, x):
    r, s, parity = sign(x, signing_hash(tx))
    raw = b"\x02" + rlp_list(fields(tx) + [rlp_int(parity), rlp_int(r), rlp_int(s)])
    return raw


def usdc_transfer(to, amount):
    selector = keccak256(b"transfer(address,uint256)")[:4]
    require(selector.hex() == "a9059cbb", "transfer's selector")
    return (selector + bytes(12) + bytes.fromhex(to[2:]) + amount.to_bytes(32, "big")).hex()


def self_checks():
    require(rlp_bytes(b"dog") == bytes([0x83]) + b"dog", "rlp dog")
    require(
        rlp_list([rlp_bytes(b"cat"), rlp_bytes(b"dog")])
        == bytes([0xC8, 0x83]) + b"cat" + bytes([0x83]) + b"dog",
        "rlp [cat, dog]",
    )
    require(rlp_int(0) == b"\x80" and rlp_int(15) == b"\x0f", "rlp 0, 15")
    require(rlp_int(1024) == bytes([0x82, 0x04, 0x00]), "rlp 1024")
    lorem = b"Lorem ipsum dolor sit amet, consectetur adipisicing elit"
    require(rlp_bytes(lorem) == bytes([0xB8, 0x38]) + lorem, "rlp lorem")

    # RFC 6979, secp256k1 + SHA-256, key 1, "Satoshi Nakamoto".
    h = hashlib.sha256(b"Satoshi Nakamoto").digest()
    require(
        rfc6979_k(1, h)
        == 0x8F8A276C19F4149656B280621E358CCE24F5F52542772691EE69063B74F15D15,
        "RFC 6979 k",
    )
    r, s, _ = sign(1, h)
    require(
        r == 0x934B1EA10A4B3C1757E2B0C017D0B6143CE3C9A7E6A4A49860D7A6AB210EE3D8
        and s == 0x2442CE9D2B916064108014783E923EC36B49743E2FFA1C4496F01A512AAFD9E5,
        "RFC 6979 r, s",
    )

    # EIP-155's example (a legacy transaction): nonce 9, 20 gwei, 21000
    # gas, to 0x3535...35, 1 ETH, chain id 1, key 0x4646...46.
    legacy = rlp_list(
        [
            rlp_int(9),
            rlp_int(20 * 10**9),
            rlp_int(21000),
            rlp_bytes(bytes.fromhex("35" * 20)),
            rlp_int(10**18),
            rlp_bytes(b""),
            rlp_int(1),
            rlp_int(0),
            rlp_int(0),
        ]
    )
    h = keccak256(legacy)
    require(
        h.hex() == "daf5a779ae972f972197303d7b574746c7ef83eadac0f2791ad23db92e4c8e53",
        "EIP-155 signing hash",
    )
    r, s, parity = sign(int("46" * 32, 16), h)
    require(parity + 35 + 2 * 1 == 37, "EIP-155 v")
    require(
        r == 18515461264373351373200002665853028612451056578545711640558177340181847433846
        and s == 46948507304638947509940763649030358759909902576025900602547168820602576006531,
        "EIP-155 r, s",
    )


def main():
    self_checks()
    seed = hashlib.pbkdf2_hmac("sha512", base.MNEMONIC.encode(), b"mnemonic", 2048)
    x, _ = base.derive(seed, [44 | base.H, 60 | base.H, 0 | base.H, 0, 0])
    me = base.eip55(base.address_bytes(x))
    require(me == "0x9858EfFD232B4033E47d90003D41EC34EcaEda94", "the test key")
    usdc = "0x1c7D4B196Cb0C7B01d743Fbc6116a902379C7238"
    friend = "0x6Fac4D18c912343BF86fa7049364Dd4E424Ab9C0"
    cases = [
        {
            "name": "ETH on Sepolia, nonce 0",
            "chain_id": 11155111,
            "nonce": 0,
            "max_priority_fee_per_gas": 1_000_000_000,
            "max_fee_per_gas": 30_000_000_000,
            "gas_limit": 21000,
            "to": friend,
            "value": 10**16,
            "data": "",
        },
        {
            "name": "USDC transfer of 2.5 on Sepolia",
            "chain_id": 11155111,
            "nonce": 7,
            "max_priority_fee_per_gas": 51,
            "max_fee_per_gas": 85,
            "gas_limit": 100000,
            "to": usdc,
            "value": 0,
            "data": usdc_transfer(friend, 2_500_000),
        },
        {
            "name": "edge values",
            "chain_id": 1,
            "nonce": 2**64 - 2,
            "max_priority_fee_per_gas": 0,
            "max_fee_per_gas": 2**128 - 1,
            "gas_limit": 2**64 - 1,
            "to": me,
            "value": 2**128 - 1,
            "data": "",
        },
        {
            "name": "one-byte values below 0x80",
            "chain_id": 5,
            "nonce": 127,
            "max_priority_fee_per_gas": 1,
            "max_fee_per_gas": 128,
            "gas_limit": 21000,
            "to": friend,
            "value": 1,
            "data": "",
        },
    ]
    # A payment whose r or s starts with a zero byte (about 1 in 128), so
    # the stripped form is pinned too: the first such nonce.
    short = {
        "name": "a signature with a short r or s",
        "chain_id": 11155111,
        "nonce": 0,
        "max_priority_fee_per_gas": 2,
        "max_fee_per_gas": 40,
        "gas_limit": 21000,
        "to": friend,
        "value": 12345,
        "data": "",
    }
    while True:
        r, s, _ = sign(x, signing_hash(short))
        if r < 2**248 or s < 2**248:
            break
        short["nonce"] += 1
        require(short["nonce"] < 100_000, "a short signature within reach")
    cases.append(short)
    out = []
    for tx in cases:
        raw = signed(tx, x)
        out.append(
            dict(
                tx,
                max_priority_fee_per_gas=str(tx["max_priority_fee_per_gas"]),
                max_fee_per_gas=str(tx["max_fee_per_gas"]),
                value=str(tx["value"]),
                signing_hash=signing_hash(tx).hex(),
                signed=raw.hex(),
                hash=keccak256(raw).hex(),
            )
        )
    json.dump(
        {
            "comment": "EIP-1559 vectors from tests/vectors/eth_tx.py; the generator first reproduces RLP's examples, RFC 6979 (key 1, 'Satoshi Nakamoto') and EIP-155's example signature. Signed by m/44'/60'/0'/0/0 of the BIP-39 test phrase.",
            "cases": out,
        },
        sys.stdout,
        indent=2,
    )
    sys.stdout.write("\n")


if __name__ == "__main__":
    main()
