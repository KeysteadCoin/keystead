"""Dogecoin key vectors (ADR 0098 #10): BIP-44 secp256k1 derivation.

A separate implementation of BIP-39 seed -> BIP-32 (secp256k1) ->
compressed public key -> HASH160 -> base58check P2PKH address with
Dogecoin's version bytes, written from the specifications rather than the
Rust code. Test-only: it cross-checks `crates/btc/src/dogecoin.rs`, and is
not product cryptography. BIP-32 and the curve come from `eth_bip44.py`
beside it, which checks itself against BIP-32 vector 1 when imported here.

Before writing anything it must reproduce:
- BIP-32 test vector 1 (via eth_bip44's self-checks);
- Bitcoin's BIP-44 first address for the BIP-39 test phrase,
  1LqBGSKuX5yYUonjxT5qGfpUsXKYYWeabA (m/44'/0'/0'/0/0, as every BIP-44
  wallet shows it), which pins HASH160 and base58check;
- Dogecoin's first address for the same phrase as Trust Wallet's and
  other BIP-44 Dogecoin wallets show it,
  DBus3bamQjgJULBJtYXpEzDWQRwF5iwxgC (m/44'/3'/0'/0/0).

Then it writes the first five receive and two change addresses of
m/44'/3'/0'/{0,1}/i, written for Dogecoin's mainnet, testnet and regtest
(the same keys on every network: ADR 0098, "Keys on every network").

Run: python tests/vectors/doge_bip44.py > tests/vectors/doge_bip44.json
"""

import hashlib
import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import eth_bip44 as base  # noqa: E402

H = base.H
require = base.require

# Base58 version bytes of pay-to-pubkey-hash addresses (Dogecoin Core's
# chainparams.cpp): mainnet 30 ("D"), testnet 113 ("n"), regtest 111.
VERSIONS = {"mainnet": 0x1E, "testnet": 0x71, "regtest": 0x6F}


def hash160(data):
    return hashlib.new("ripemd160", hashlib.sha256(data).digest()).digest()


def p2pkh(k, version):
    return base.b58check(bytes([version]) + hash160(base.compressed(base.mul(k))))


def main():
    base.self_checks()
    seed = hashlib.pbkdf2_hmac("sha512", base.MNEMONIC.encode(), b"mnemonic", 2048)
    k, _ = base.derive(seed, [44 | H, 0 | H, 0 | H, 0, 0])
    require(p2pkh(k, 0x00) == "1LqBGSKuX5yYUonjxT5qGfpUsXKYYWeabA", "Bitcoin's BIP-44 first address")
    k, _ = base.derive(seed, [44 | H, 3 | H, 0 | H, 0, 0])
    require(
        p2pkh(k, VERSIONS["mainnet"]) == "DBus3bamQjgJULBJtYXpEzDWQRwF5iwxgC",
        "Dogecoin's BIP-44 first address",
    )
    accounts = []
    for chain, count in [(0, 5), (1, 2)]:
        for i in range(count):
            k, _ = base.derive(seed, [44 | H, 3 | H, 0 | H, chain, i])
            accounts.append(
                {
                    "path": f"m/44'/3'/0'/{chain}/{i}",
                    "public_key": base.compressed(base.mul(k)).hex(),
                    "addresses": {net: p2pkh(k, v) for net, v in VERSIONS.items()},
                }
            )
    json.dump(
        {
            "comment": "Dogecoin vectors from tests/vectors/doge_bip44.py; the generator first reproduces BIP-32 vector 1, Bitcoin's BIP-44 first address and Dogecoin's (DBus3bam...) for the test phrase.",
            "mnemonic": base.MNEMONIC,
            "accounts": accounts,
        },
        sys.stdout,
        indent=2,
    )
    sys.stdout.write("\n")


if __name__ == "__main__":
    main()
