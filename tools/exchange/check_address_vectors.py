"""Re-derives every vector in vectors.json from scratch, sharing no code with
Keystead: BIP-39 seed (PBKDF2), BIP-32 (own secp256k1), the spend condition,
the tagged lock hash and Bech32m. Standard library only."""
import hashlib, hmac, json, sys, unicodedata

P = 2**256 - 2**32 - 977
N = 0xFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFEBAAEDCE6AF48A03BBFD25E8CD0364141
G = (0x79BE667EF9DCBBAC55A06295CE870B07029BFCDB2DCE28D959F2815B16F81798,
     0x483ADA7726A3C4655DA4FBFC0E1108A8FD17B448A68554199C47D08FFB10D4B8)

def add(a, b):
    if a is None: return b
    if b is None: return a
    if a[0] == b[0] and (a[1] + b[1]) % P == 0: return None
    if a == b:
        l = 3 * a[0] * a[0] * pow(2 * a[1], -1, P) % P
    else:
        l = (b[1] - a[1]) * pow(b[0] - a[0], -1, P) % P
    x = (l * l - a[0] - b[0]) % P
    return (x, (l * (a[0] - x) - a[1]) % P)

def mul(k, pt=G):
    r = None
    while k:
        if k & 1: r = add(r, pt)
        pt = add(pt, pt); k >>= 1
    return r

def ser(pt):
    return bytes([2 + (pt[1] & 1)]) + pt[0].to_bytes(32, "big")

def bip39_seed(words):
    m = unicodedata.normalize("NFKD", words).encode()
    return hashlib.pbkdf2_hmac("sha512", m, b"mnemonic", 2048)

def derive(seed, path):
    I = hmac.new(b"Bitcoin seed", seed, hashlib.sha512).digest()
    k, c = int.from_bytes(I[:32], "big"), I[32:]
    for part in path.split("/")[1:]:
        hard = part.endswith("'")
        i = int(part.rstrip("'")) + (2**31 if hard else 0)
        data = (b"\0" + k.to_bytes(32, "big") if hard else ser(mul(k))) + i.to_bytes(4, "big")
        I = hmac.new(c, data, hashlib.sha512).digest()
        k, c = (int.from_bytes(I[:32], "big") + k) % N, I[32:]
    return ser(mul(k))

def tagged(tag, data):
    t = hashlib.sha256(tag.encode()).digest()
    return hashlib.sha256(t + t + data).digest()

CHARSET = "qpzry9x8gf2tvdw0s3jn54khce6mua7l"
def polymod(values):
    g = [0x3b6a57b2, 0x26508e6d, 0x1ea119fa, 0x3d4233dd, 0x2a1462b3]
    chk = 1
    for v in values:
        b = chk >> 25
        chk = (chk & 0x1ffffff) << 5 ^ v
        for i in range(5):
            chk ^= g[i] if ((b >> i) & 1) else 0
    return chk

def bech32m(hrp, data8):
    acc, bits, data5 = 0, 0, []
    for b in data8:
        acc = (acc << 8) | b; bits += 8
        while bits >= 5:
            bits -= 5; data5.append((acc >> bits) & 31)
    if bits: data5.append((acc << (5 - bits)) & 31)
    hrpx = [ord(x) >> 5 for x in hrp] + [0] + [ord(x) & 31 for x in hrp]
    pm = polymod(hrpx + data5 + [0] * 6) ^ 0x2bc830a3
    return hrp + "1" + "".join(CHARSET[d] for d in data5 + [(pm >> 5 * (5 - i)) & 31 for i in range(6)])

HRP = {"mainnet": "kstd", "testnet": "tkstd", "regtest": "rkstd"}
vectors = json.load(open(sys.argv[1]))
bad = 0
for v in vectors:
    pub = derive(bip39_seed(v["phrase"]), v["path"])
    cond = b"\x01" + (1).to_bytes(4, "little") + pub
    lock = tagged("KSTD/lock/v0", cond)
    addr = bech32m(HRP[v["network"]], b"\x00" + lock)
    ok = (pub.hex(), cond.hex(), lock.hex(), addr) == (v["pubkey"], v["condition"], v["lock_hash"], v["address"])
    bad += not ok
    print(("OK  " if ok else "BAD ") + v["network"] + " " + v["path"] + " " + addr)
print(f"{len(vectors) - bad} of {len(vectors)} match")
sys.exit(1 if bad else 0)
