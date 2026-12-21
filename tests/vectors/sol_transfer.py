"""SOL transfer vectors (phase 8, step S3; ADR 0091).

A separate implementation of a Solana System Program transfer, written
from Solana's documentation of the legacy transaction format rather than
from the Rust code (`crates/sol/src/transfer.rs`), signed with RFC 8032
ed25519 in plain Python (the curve code is `sol_slip10.py`'s). Test-only.

It must first reproduce RFC 8032's test 1 signature (the empty message)
and then writes, for the BIP-39 test phrase's standard account paying its
second account (`m/44'/501'/1'/0'`), the message, its signature and the
whole transaction, byte for byte.

Run: python tests/vectors/sol_transfer.py > tests/vectors/sol_transfer.json
"""

import hashlib
import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import sol_slip10 as ed  # noqa: E402  (its curve, SLIP-0010 and base58)

MNEMONIC = (
    "abandon abandon abandon abandon abandon abandon "
    "abandon abandon abandon abandon abandon about"
)
H = 0x80000000


def sign(secret, message):
    """RFC 8032 Ed25519 signature."""
    h = hashlib.sha512(secret).digest()
    a = int.from_bytes(h[:32], "little")
    a &= (1 << 254) - 8
    a |= 1 << 254
    public = ed.public_key(secret)
    r = int.from_bytes(hashlib.sha512(h[32:] + message).digest(), "little") % ed.L

    def encode(p):
        x, y, z, _ = p
        zi = pow(z, ed.Q - 2, ed.Q)
        x, y = x * zi % ed.Q, y * zi % ed.Q
        return (y | ((x & 1) << 255)).to_bytes(32, "little")

    big_r = encode(ed.mul(r, ed.G))
    k = int.from_bytes(hashlib.sha512(big_r + public + message).digest(), "little") % ed.L
    s = (r + k * a) % ed.L
    return big_r + s.to_bytes(32, "little")


def shortvec(n):
    """Solana's compact-u16: 7 bits a byte, the high bit set while more follow."""
    out = bytearray()
    while True:
        b = n & 0x7F
        n >>= 7
        if n:
            out.append(b | 0x80)
        else:
            out.append(b)
            return bytes(out)


def transfer_message(sender, receiver, lamports, blockhash):
    system_program = bytes(32)  # "11111111111111111111111111111111"
    header = bytes([1, 0, 1])  # 1 signer; 0 read-only signers; 1 read-only (the program)
    keys = shortvec(3) + sender + receiver + system_program
    data = (2).to_bytes(4, "little") + lamports.to_bytes(8, "little")  # Transfer = 2
    instruction = bytes([2]) + shortvec(2) + bytes([0, 1]) + shortvec(len(data)) + data
    return header + keys + blockhash + shortvec(1) + instruction


def main():
    # RFC 8032, section 7.1, test 1.
    secret = bytes.fromhex("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
    want = (
        "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155"
        "5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b"
    )
    ed.require(sign(secret, b"").hex() == want, "RFC 8032 test 1 signature")
    ed.require(shortvec(0) == b"\x00" and shortvec(127) == b"\x7f", "shortvec small")
    ed.require(shortvec(128) == b"\x80\x01" and shortvec(16384) == b"\x80\x80\x01", "shortvec long")

    seed = hashlib.pbkdf2_hmac("sha512", MNEMONIC.encode(), b"mnemonic", 2048)
    # slip10 gives every node on the path; the last is the account's key.
    sender_secret = ed.slip10(seed, [44 | H, 501 | H, 0 | H, 0 | H])[-1][0]
    receiver_secret = ed.slip10(seed, [44 | H, 501 | H, 1 | H, 0 | H])[-1][0]
    sender = ed.public_key(sender_secret)
    receiver = ed.public_key(receiver_secret)
    ed.require(ed.base58(sender) == "HAgk14JpMQLgt6rVgv7cBQFJWFto5Dqxi472uT3DKpqk", "standard address")
    blockhash = hashlib.sha256(b"keystead sol transfer vector").digest()
    cases = []
    for lamports in [1, 1_234_567, 10**18, 2**64 - 1]:
        message = transfer_message(sender, receiver, lamports, blockhash)
        signature = sign(sender_secret, message)
        cases.append(
            dict(
                lamports=str(lamports),
                message=message.hex(),
                signature=signature.hex(),
                signature_base58=ed.base58(signature),
                transaction=(shortvec(1) + signature + message).hex(),
            )
        )
    json.dump(
        dict(
            sender=ed.base58(sender),
            receiver=ed.base58(receiver),
            blockhash=ed.base58(blockhash),
            cases=cases,
        ),
        sys.stdout,
        indent=1,
    )
    sys.stdout.write("\n")


main()
