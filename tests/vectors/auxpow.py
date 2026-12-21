#!/usr/bin/env python3
"""Vectors for AuxPoW (docs/spec/multi-algo.md revision 3, §5), computed
independently of the Rust code (crates/consensus/src/auxpow.rs). Standard
library only:

    python tests/vectors/auxpow.py > tests/vectors/auxpow.json

Two parts:

- `slots`: Namecoin's slot function for the chain IDs §5 lists, tree
  heights 0 to 6 (sizes 1 to 64) and several nonces (§5's full table).
- `real`: real merge-mined blocks, each checked here by a separate
  implementation of §5 and by the Rust checker set to that chain's ID:
  - Namecoin block 37,174 (Bitcoin parent, the marker form; chain ID 1);
  - Namecoin block 19,414 (the legacy marker-less form, which §5 refuses);
  - Dogecoin block 5,000,000 (Litecoin parent, scrypt; chain ID 98).
  Each also with KSTD's chain ID, where the slot no longer matches.

Sources, copied verbatim below:
- Namecoin headers with their AuxPoW: Electrum-NMC's test suite,
  https://github.com/namecoin/electrum-nmc (electrum_nmc/electrum/tests/
  test_auxpow.py, `namecoin_header_37174`, `namecoin_header_19414` and
  their targets).
- Dogecoin block 5,000,000: Blockchair's decoded block
  (https://api.blockchair.com/dogecoin/raw/block/5000000, fetched
  2026-10-22): the header fields and the `auxpow` object (`tx.hex`,
  `tx.blockhash`, `merklebranch`, `index`, `chainmerklebranch`,
  `chainindex`, `parentblock`). RPC hashes are shown byte-reversed and are
  reversed back here; the reconstructed header must hash to the block's
  hash, which is asserted.
"""

import hashlib
import json

MARKER = bytes.fromhex("fabe6d6d")
KSTD = 0x4B53
CHAINS = {
    "KSTD": KSTD, "NMC": 1, "DOGE": 98, "SYS": 16, "MYR": 90, "PEP": 63,
    "ELA": 1224, "BELLS": 16, "FB": 0x2024, "ESF": 1175, "SHA256Coin": 598,
}


def sha256d(b):
    return hashlib.sha256(hashlib.sha256(b).digest()).digest()


def slot(nonce, chain_id, height):
    r = (nonce * 1103515245 + 12345) & 0xFFFFFFFF
    r = (r + chain_id) & 0xFFFFFFFF
    r = (r * 1103515245 + 12345) & 0xFFFFFFFF
    return r % (1 << height)


class Bytes:
    def __init__(self, b):
        self.b, self.i = b, 0

    def take(self, n):
        if self.i + n > len(self.b):
            raise ValueError("truncated")
        out = self.b[self.i:self.i + n]
        self.i += n
        return out

    def u32(self):
        return int.from_bytes(self.take(4), "little")

    def compact(self):
        n = self.take(1)[0]
        if n < 0xFD:
            return n
        width, low = {0xFD: (2, 0xFD), 0xFE: (4, 0x10000), 0xFF: (8, 0x100000000)}[n]
        v = int.from_bytes(self.take(width), "little")
        if v < low:
            raise ValueError("non-canonical")
        return v


def parse_tx(r):
    """Returns (first input's script, the transaction's bytes)."""
    start = r.i
    r.take(4)
    n_in = r.compact()
    if n_in == 0:
        raise ValueError("no inputs or segwit")
    first = None
    for k in range(n_in):
        r.take(36)
        script = r.take(r.compact())
        if k == 0:
            first = script
        r.take(4)
    for _ in range(r.compact()):
        r.take(8)
        r.take(r.compact())
    r.take(4)
    return first, r.b[start:r.i]


def parse_auxpow(b):
    r = Bytes(b)
    script, tx = parse_tx(r)
    r.take(32)
    cb_branch = [r.take(32) for _ in range(r.compact())]
    cb_index = r.u32()
    ch_branch = [r.take(32) for _ in range(r.compact())]
    ch_index = r.u32()
    parent = r.take(80)
    if r.i != len(b):
        raise ValueError("trailing bytes")
    return script, tx, cb_branch, cb_index, ch_branch, ch_index, parent


def branch(leaf, hashes, index):
    h = leaf
    for o in hashes:
        h = sha256d(o + h) if index & 1 else sha256d(h + o)
        index >>= 1
    return h


def check(leaf, auxpow, chain_id, algo, target):
    """§5 on a proof in Namecoin's serialization."""
    _, tx, cb_branch, cb_index, ch_branch, ch_index, parent = parse_auxpow(auxpow)
    return check_fields(leaf, tx, cb_branch, cb_index, ch_branch, ch_index, parent,
                        chain_id, algo, target)


def check_fields(leaf, tx, cb_branch, cb_index, ch_branch, ch_index, parent,
                 chain_id, algo, target):
    """§5, independently of the Rust, on a proof's fields (as a block holds
    them: the coinbase as bytes). Returns "ok" or why it's refused, in words
    the Rust error contains."""
    if cb_index != 0:
        return "index 0"
    r = Bytes(tx)
    try:
        script, _ = parse_tx(r)
    except ValueError as e:
        return {"truncated": "truncated", "non-canonical": "non-canonical",
                "no inputs or segwit": "no inputs"}[str(e)]
    if r.i != len(tx):
        return "after the parent coinbase"
    if branch(sha256d(tx), cb_branch, 0) != parent[36:68]:
        return "Merkle tree"
    if len(ch_branch) > 30:
        return "too long"
    if ch_index >= 1 << len(ch_branch):
        return "outside"
    root = branch(leaf, ch_branch, ch_index)[::-1]
    at = script.find(root)
    if at < 0:
        return "chain root isn't in"
    markers = sum(1 for k in range(len(script) - 3) if script[k:k + 4] == MARKER)
    if markers == 0:
        return "no merged-mining marker"
    if markers > 1:
        return "more than once"
    if at < 4 or script[at - 4:at] != MARKER:
        return "immediately before"
    tail = script[at + 32:]
    if len(tail) < 8:
        return "missing after"
    size, nonce = int.from_bytes(tail[:4], "little"), int.from_bytes(tail[4:8], "little")
    if size != 1 << len(ch_branch):
        return "tree size"
    if ch_index != slot(nonce, chain_id, len(ch_branch)):
        return "slot"
    work = sha256d(parent) if algo == 0 else hashlib.scrypt(parent, salt=parent, n=1024, r=1, p=1, dklen=32)
    if int.from_bytes(work, "little") > target:
        return "InsufficientWork"
    return "ok"


def compact_target(bits):
    size, word = bits >> 24, bits & 0x007FFFFF
    return word >> (8 * (3 - size)) if size <= 3 else word << (8 * (size - 3))


def write_compact(n):
    if n < 0xFD:
        return bytes([n])
    return b"\xfd" + n.to_bytes(2, "little")


# --- Namecoin, from Electrum-NMC's test suite (verbatim) -------------------
NMC_37174 = '01010100d681bfa4acb5e0dc772a0099ce069ae4841ee2292ba731a63ac746bde66ddc8a79ad23ebbe11a144734b56d5bba0d0fb9ee68928112eb695a342e74899b3f78138950a4f4a2a241a0000000001000000010000000000000000000000000000000000000000000000000000000000000000ffffffff3907456c696769757303f8a7022cfabe6d6d2d27ea3a0cbe9d4edcecb32f6ed254b2bd017cb1f13258c9fd040b20519cbae41000000000000000ffffffff20abdd2a000000000043410400ffc6890975ea785b450af3d4d0908303969581b3bc9f2b32172312fdd0c2e0e92285856abfc6f5abf6f79572a9084cdaf1678905dc7c00b2aa24368d90454cac283ee709000000001976a9148eafb1970e427d4d6ebb213b737b7dcdc96791e988acf974b706000000001976a91432e9b63db5ade6c81433fc1f3386d2a9d61c5ca388ac31e8c406000000001976a914b8c835af5f431a5b29f02f27f34617fab43f869d88ac5c5c1905000000001976a91438eb0cfbf241ce393845eaab98b03509b1a4f4c988ac12a99406000000001976a914a9e01ae5f2e882d018ca6c9c0b62805f419f678488ac2eafeb0e000000001976a914e5673d0aaa04d7ef76cac33443c4d65f1f9d3abd88acab8c3b06000000001976a914890ee1d550411d3a56f90785f0b50d32422685e588ac2b83040e000000001976a914d6309a28ad26747380adee68c78a82afc2e380b088ac37d85708000000001976a914cac51e198e50f78b352b7543450d4adb19a1ecb588ac7024b209000000001976a9141ba5c1c3c0916014ee18f35b2c8972d974e0c2c688ac042c9e0f000000001976a9149bc7fd00183f8007edb836e54aaa43fa7093564b88ac11a3270d000000001976a914c784d5639cba9cac3ee83b8419d0df127f814dac88ac9e1a0904000000001976a914ad9d837dd996b6f09408c48fb021f47113893e1288acb2d8b804000000001976a914773e6c68a0a90c3fa8d724a8d956d391cb2e780588acfadfa30a000000001976a91465d2028ef9a711679dd0475ee8c063e03f283b9988ac2cc7de04000000001976a914634a731a7cac60d4009e02de89adeba55b9e7c6988acf4f83704000000001976a914432c607e716ce918f4025ecd34e22149a52d66ac88acd0b63904000000001976a91467cec2520fd4a12f815f6b69601a30ba95e4e1d888aceada260b000000001976a91476ea1118754fe1c7bd7e6e5a3bbf0a58bb50793e88acebc87810000000001976a9146284a45230cf59afc7014972809b33fcd697feae88ac4bd1800e000000001976a9141c0320b4b7d9f4462176b099412804a75ce1b0c288acf71ba505000000001976a914220b8d06c0954da6d4434aac55b6478b116f0d6b88ac795db109000000001976a914c3dd52845bfba22107c21501138a0c8b04a0347588ac84e7560e000000001976a9147ac2b007faf68d60460f26884f41630a0c84bb1f88acbb4ec312000000001976a91471556a3df90c4bfe9e3b0dc1d17b96bef721c15088ac5ed1c909000000001976a9142de17c20ad4acd2eb0a6113b16a296e91dbed2e088ac585e1b04000000001976a9145e141e1a4346cfdcf9059a8d53e12fe73d9fc96188ac1400ed09000000001976a9149465fdac29b5c47b99c8d17379d0fc6d99c1e4a688ac93f00f0b000000001976a914cc48bc094901e59d9f696b4d8b5c6045006bd33188ac76bbb70c000000001976a9149eb551c3924ed46408b3616242db21b7fcc7f9a288ac39186f0a000000001976a914959ccd483cd07cb7ab9c63ae088d36833e52a29388ac0000000084db572a0c547f2d33793a50525ff96d90d46ab361f57311112400000000000005e0dd9751b7164f0bd8da996fd31d1944dd28bbba422612ae65512a021473f2f8b0edec19fc4bd2b5e0df0feaf0c35b9eed377a4c17c04bb0e7de170e42dca9c82036c3370630069cc8b763dcc4dff4e8c45d4398927baae42725218eb9c5e90c3641e824664bb1f0c6011f45bdf646049f836104449a87cb47b0a522410c6d3bcb36e428be422a5de15c00b24f0352dd8fc0d9525edf1251218ba638be00854500000000040a0000000000000000000000000000000000000000000000000000000000000002837963a2278915e751bb7f197f196b39e559867e97076564a3e3c7b28ebd65e9720db28e9dc39e9b719e7bf8955c5397701fa07683b2ab05d78932b11b965f50eb6b2eb0dc8cd70c2e6d93a25b679b0cdcbd53670aa435610d1241ccfdb57c0b0000000100000055a7bc918827dbe7d8027781d803f4b418589b7b9fc03e718a03000000000000625a3d6dc4dfb0ab25f450cd202ff3bdb074f2edde1ddb4af5217e10c9dbafb9639a0a4fd7690d1a25aeaa97'
NMC_37174_TARGET = 0x242a4a0000000000000000000000000000000000000000000000
NMC_19414 = '010101006100f86b5cc8089123e8c3eed1d5408661b97a9acc4da490aba5fa343b9e978b5831f525a853513807f9fd2e2704cb22960e626f29ade2399adc91e4d49af0cefe2d934e69b2001b0000000001000000010000000000000000000000000000000000000000000000000000000000000000ffffffff3907456c6967697573032f65012c4d4d3d3d5fb89c3b18c27bc38d351d516177cbd3504c95ca0494cbbbbd52f2fb5f2ff1ec0100000000000000ffffffff340100000000000000434104f3726baa8091a14d31dcd3749c7f0a63d0b61270072f69aec2a107ba4b68f2b034eae71aa6f3a365f5861b83c1f489fef67197df452a970d3c2faca2cb099a83acdc65d900000000001976a914672fa694c71dbc51487015cf2053b21ac5f371a288ac79bd4604000000001976a91445147ab00338133839291502266fe389be5b4b4888ac0c439404000000001976a9142fcf7d1c9670945ea5cc614219b67f823181403488acd9f5f10a000000001976a914cd907cd4eec2aa1a10896cc9e49d52eb343a4bd988acdd5a2f04000000001976a914e8ff106e7bc09d6a230e6c59438d601814e1062f88acdd11bb09000000001976a9147735208ec688d8c8cd30ae198097a21bf3e55a9c88ac22400b04000000001976a914313f5646306492ad76409c4e686ba17f6f7307a188ac29053507000000001976a914b9c34a731b497d78f878a29eff050c14426f1bcb88ac8c983804000000001976a914cd1c308cb400b4da883c694365db23d3cc94c9ca88acb3690d00000000001976a91445079084023041ac0642fd3cc5d31b8fe848981588acc5e41e04000000001976a914af652c623045da48c22e117616d8305d05982b0088ac30e6470a000000001976a91480d9db836764688c1317808e5c62fbbcaec662e788ace48ad20a000000001976a9146a50b12a735ba630509308d88b28061153b834c988acb30cbb04000000001976a9146f67318de52ca1d2082b9bf094d08b06492c435f88ac79791d05000000001976a91470d54ff105025d9b22c7a96b7d325d17631fd99788acbc73250a000000001976a914146a63cc1e6b63e33358aeae88fb3afaf4b9783e88acd88cc70b000000001976a914977038d30db5d45910c504978b2cae32c452cc0f88ac894aac06000000001976a9140e08d60695953dcc4446bebf04c8e86a6fba044b88ac10361604000000001976a9140ae2653f585cd8c4f9175b9e2385f0139535763e88acdaa10000000000001976a914ef588d372c1bf7ede570a1e38514b959902035f988ac1478ba04000000001976a9142fdc70416f2ecb42dfa9d03e46c0c3e5309866a088acfae0b30a000000001976a9141139dad1a13049a46f8fe561dc4b6ee3693785cb88ac2fae3904000000001976a914cf4870debb2bb91753a48d6474bb3568e779d90188ac68682304000000001976a91424874579edf133c19d44154aff5f5b26989dcd5588acae983604000000001976a914286c7d6a5cbdd61784d14f2283c2115411b0b0b388acfa102c04000000001976a9140de91da760129641f3dc0747a270007ec2d2e06688ac29c39704000000001976a914476e2f81fe2a2cf473bd357ad326e5ca7539cf2188ac0c878507000000001976a914bb097d8d5f6f5f8650d91ceb6a5ff0995c068c7a88acd1137104000000001976a914dada56f3d1eacb8ef36d00d4eb5bd06449759ac988ac4f237204000000001976a914dad596aa198f76150caf3c43ae0c922bf76e011788acb5e8ed09000000001976a9145ffb72262cfd9e5e11076246c4fe51655658946188ac08753a04000000001976a9141db2707b825dc79d3081e75ff53445d18a2df6ad88ac8f0b0000000000001976a9145ff6931e4f1bce9bfd37a3f0c976d5195a8e973a88ac7c22760a000000001976a9142777969c44603d882a064e693276be0b2a552b9088ac7c5d5104000000001976a91408d0de24e73fd813151ec02344d41ac0e9660e7d88ace8e0a70b000000001976a914fc31f9e640ff5aa7334fdc181bc0fb342f2fce2388acec314b06000000001976a914ec2b24ac3b6025fca946b79a16b317c575266e2588ac34d4280d000000001976a914b44ff1af7c613f6d2af30b5e31114345c783e3c388ac141d870a000000001976a9144e34245f793c687a2aa197ecd07cd35c82098c0488ac1f2b430c000000001976a914a346c220341b7f34aae308e4e38429b21f976dcc88ac31704104000000001976a914a10aeb0d9c1cb25413e65e14175f50dde148847e88ac0fe9bb04000000001976a91467cec2520fd4a12f815f6b69601a30ba95e4e1d888acf6cf9d04000000001976a91439eb449e3cdf858e054533de91c543fff76d2ae088acde3abb04000000001976a9142e62c5bdc366b30e74896527d772846fed7f463b88ac63081504000000001976a9141d71a68b2bfc1af6842744794a460a532e9112ed88ac2d7e3504000000001976a9142753bd08abbe9991dab8632d5645798aae203fcb88ac3a2de504000000001976a914ef443310486a974a02e11631590d64785a5e42e088ac12b35604000000001976a914d225030e127be48532677cb075a21584e421a40188acb39d0700000000001976a914a954a14818bcfd39358dc48999cf6a973fbed1a988ac3a762f04000000001976a9148301704b2598306633b2dccb22495e4560261ec488acc4f65504000000001976a91421d2189694170472479470e6c9b4d22cfedba22488ac00000000fab0ef6519ac3ede4ab81a892b81f622d6d7a39fe5b0a954ce30000000000000047f52d1ef8653d3f85a94566cef62624e9df0e26282da207d3cafcaf42ebdaae60db5421958e852c8317995bfafe823e71550ff4dee1cd623a4e28d37d23857abee534922e7c44c26aaa76ec0842283d0005296bc2f39f5f861fbb2a4848f089be095e6fa7cc786d6379e97ac40eb1bbbbb5b9b537c3162ccdae4b90334e6a46100000000000000000001000000c782884057fab9d47c4279e0dd45b48831b67eed216771c606070000000000006bfb72b3f23c72356557bdea5580a1a3b6378775a35c5708d620265f7bc8b212ca2e934e5dee091ae3215b05'
NMC_19414_TARGET = 0xb269000000000000000000000000000000000000000000000000

# --- Dogecoin 5,000,000, from Blockchair's decoded block (verbatim) --------
DOGE = {
    "hash": "5ae6eadfe5fd98fa7f388b671c4863db4b62e46eecc054465a276d419500e469",
    "version": 6422788,
    "previousblockhash": "9539e9e02de22121e90fdb067fd975e06ff73f3200d6d0aa7e37d17f2151c69c",
    "merkleroot": "917dc6a9ef164e30a33c71bead0b64db1f55b9f8591fed8111f5d709389bf80b",
    "time": 1702188235,
    "bits": 0x1A010BE6,
    "nonce": 0,
    "tx": "01000000010000000000000000000000000000000000000000000000000000000000000000ffffffff44037c972704657554cc2cfabe6d6d4c1f71474784c58c3cfaa6bd5ee373cf9367ae2c018fdc6d2af6848dfb3f1fde4000000000000000042f4c502f0822ef79d7c5f90100ffffffff02793e8d25000000001976a91457757edb1eb11d4421090ef539cd4952a249dfee88ac0000000000000000266a24aa21a9ed2d82841cf60d0f5bd0af260c12fbe6286cdf583ce762a019c01f7fd328b908dc00000000",
    "blockhash": "c1bcdc2fe2ad6aa3fae2d6dcdd063b571b11d2eda2e3cf66773b05f843f4e3ae",
    "index": 0,
    "chainindex": 56,
    "merklebranch": ["735f53fa627a18264a42374cf9e5feb28f2fefba6c6de38cc40fe9ea4c9d7c2b", "5f9762a3a9d8610b9c3a3877205f5c84ad55eeaad805c5a1c55551a4547cda20", "c25fe635b085dc0fe385ee1e668c35206f11103e9cb72288c73e9d8f620eebe5", "4999ba8d94cc89c7ced99adbe2a3656ff9ec9a74fec4212a7cfc18016f926cf3", "c602e3c1a8a379ebe5832ed6a4c47ff1d867f54ed2b59390a5da9fa5bf668976", "d967d291a7dc79c45cd14551ea9725128a741596f3f8ac5681662d90dac73b4a", "e7342a0427b4dfc05e7c0845ebf64924a33c8ef45a794a2bae8d8d5c69d8f110", "178e0cea6dee9ef27ee5b8aa67b473648a67529b9ef458e76efef07953fc551d", "218fd95addd253bcbf0d73920ea4f0235b8629dffdacb873cb3ca1c5036ffb48"],
    "chainmerklebranch": ["0000000000000000000000000000000000000000000000000000000000000000", "f98c4e9736d8eb8bb46299798906695c755369a3df99a93ffdded1713f1cf6e2", "48e55233b9707330def98c80a2105eaa5fac8f687d872ffb4b4741fa2bdb247d", "c77d206e2f3cc38e18b85aaa89a8f142a9bf0f4106925d39708f91083e7d8594", "6d3c9a3825beb83cca9c135e1f0c7eb098ee2a84c38816abb35034a087715f2e", "f818926d996189fd6e2417caee768ef684c4097dba07f55245f130b600b38e28"],
    "parentblock": "00000020bfe9ea9267ca035645d478c0873acd7c7eb739441fc0dc29612698880c3f315f7646e8126d5c42c5447987a441ffa3ac2548bbd3077af749cf8e65a22b880b58c75475651696001a56d90b1e",
}


def rev(h):
    return bytes.fromhex(h)[::-1]


def doge_block():
    d = DOGE
    header = (d["version"].to_bytes(4, "little") + rev(d["previousblockhash"]) + rev(d["merkleroot"])
              + d["time"].to_bytes(4, "little") + d["bits"].to_bytes(4, "little") + d["nonce"].to_bytes(4, "little"))
    assert sha256d(header) == rev(d["hash"]), "the reconstructed Dogecoin header doesn't hash to the block"
    aux = (bytes.fromhex(d["tx"]) + rev(d["blockhash"])
           + write_compact(len(d["merklebranch"])) + b"".join(rev(h) for h in d["merklebranch"])
           + d["index"].to_bytes(4, "little")
           + write_compact(len(d["chainmerklebranch"])) + b"".join(rev(h) for h in d["chainmerklebranch"])
           + d["chainindex"].to_bytes(4, "little") + bytes.fromhex(d["parentblock"]))
    return header, aux, compact_target(d["bits"])


def crafted():
    """Proofs made to break one rule each, from a valid one-chain base."""
    leaf = sha256d(b"a crafted KSTD block")
    top = (1 << 256) - 1

    def commit(root, size, nonce):
        return MARKER + root[::-1] + size.to_bytes(4, "little") + nonce.to_bytes(4, "little")

    def coinbase(script, inputs=1):
        tx = (1).to_bytes(4, "little") + write_compact(inputs)
        for _ in range(inputs):
            tx += b"\0" * 32 + b"\xff" * 4 + write_compact(len(script)) + script + b"\xff" * 4
        return tx + b"\x00" + b"\0" * 4

    def case(name, tx, ch_branch=(), ch_index=0, cb_index=0, algo=0, target=top, flip=False):
        parent = bytearray(80)
        parent[36:68] = sha256d(tx)
        if flip:
            parent[36] ^= 1
        parent = bytes(parent)
        ch_branch = list(ch_branch)
        return {
            "name": name,
            "leaf": leaf.hex(),
            "coinbase": tx.hex(),
            "coinbase_branch": [],
            "coinbase_index": cb_index,
            "chain_branch": [h.hex() for h in ch_branch],
            "chain_index": ch_index,
            "parent_header": parent.hex(),
            "chain_id": KSTD,
            "algo": algo,
            "target": hex(target),
            "expect": check_fields(leaf, tx, [], cb_index, ch_branch, ch_index, parent,
                                   KSTD, algo, target),
        }

    base = b"\x03\x01\x00\x00" + commit(leaf, 1, 0) + b"pool"
    other = sha256d(b"another chain")
    two = branch(leaf, [other], 1)
    two0 = branch(leaf, [other], 0)
    plain = coinbase(base)
    out = [
        case("valid, SHA-256d", plain),
        case("valid, Scrypt", plain, algo=1),
        case("valid, a tree of two in KSTD's slot", coinbase(commit(two, 2, 0)), [other], 1),
        case("parent work over the target", plain, target=1),
        case("the marker twice", coinbase(base + MARKER)),
        case("the root not first", coinbase(b"abcd" + leaf[::-1] + b"x" + commit(leaf, 1, 0))),
        case("fewer than 8 bytes after the root", coinbase(commit(leaf, 1, 0)[:-1])),
        case("the legacy form, no marker", coinbase(b"\x03\x01\x00\x00" + leaf[::-1] + b"\0" * 8)),
        case("the wrong slot", coinbase(commit(two0, 2, 0)), [other], 0),
        case("the index outside the tree", coinbase(commit(branch(leaf, [other], 3), 2, 0)), [other], 3),
        case("the tree size not the branch's", coinbase(commit(two, 4, 0)), [other], 1),
        case("a chain branch too long", coinbase(commit(two, 2, 0)), [other] * 31, 1),
        case("the coinbase not at index 0", plain, cb_index=1),
        case("the coinbase not in the parent's tree", plain, flip=True),
        case("a segwit serialization", plain[:4] + b"\x00\x01" + plain[4:]),
        case("no inputs", (1).to_bytes(4, "little") + b"\x00\x00" + b"\0" * 4),
        case("a non-canonical length", plain[:4] + b"\xfd\x01\x00" + plain[5:]),
        case("bytes after the coinbase", plain + b"\0"),
        case("a truncated coinbase", plain[:-1]),
        case("two inputs, the commitment in the first", coinbase(base, inputs=2)),
    ]
    return out


def main():
    slots = [[cid, nonce, h, slot(nonce, cid, h)]
             for cid in sorted(set(CHAINS.values()))
             for nonce in (0, 1, 7, 12345, 0xFFFFFFFF)
             for h in range(7)]
    real = []
    sources = [
        ("Namecoin 37,174 (Bitcoin parent)", bytes.fromhex(NMC_37174), NMC_37174_TARGET, 1, 0),
        ("Namecoin 19,414 (legacy, no marker)", bytes.fromhex(NMC_19414), NMC_19414_TARGET, 1, 0),
    ]
    header, aux, target = doge_block()
    sources.append(("Dogecoin 5,000,000 (Litecoin parent)", header + aux, target, 98, 1))
    for name, raw, tgt, cid, algo in sources:
        header, aux = raw[:80], raw[80:]
        leaf = sha256d(header)
        for chain_id in (cid, KSTD):
            real.append({
                "name": name if chain_id == cid else name + ", checked as KSTD",
                "chain_id": chain_id,
                "algo": algo,
                "header": header.hex(),
                "auxpow": aux.hex(),
                "target": hex(tgt),
                "expect": check(leaf, aux, chain_id, algo, tgt),
            })
    print(json.dumps({
        "_note": "Generated by tests/vectors/auxpow.py from multi-algo.md revision 3, §5",
        "slots": slots,
        "real": real,
        "crafted": crafted(),
    }, indent=0))


if __name__ == "__main__":
    main()
