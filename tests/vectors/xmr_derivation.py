# Test vectors for ADR 0059: Monero (XMR) keys from the Keystead recovery phrase.
#
# A separate implementation, for checking the Rust code against. It is NOT
# production code and must never be used for real keys: the curve arithmetic
# below is textbook and not constant time.
#
# Standard library only (Python 3.8+). Monero hashes with the ORIGINAL
# Keccak-256 (padding byte 0x01), not NIST SHA3-256 (0x06), so hashlib.sha3_256
# gives wrong answers; Keccak-f[1600] is written out below. If pycryptodome is
# installed (pin a current release; 3.20.0 has no wheel for current Python),
# every Keccak call is also checked
# against Crypto.Hash.keccak.
#
#   python -I tests/vectors/xmr_derivation.py > tests/vectors/xmr_derivation.json
#
# Before writing anything the script checks itself against published vectors
# and stops on any mismatch:
#   - Ledger app-monero tests (mnemonic "abandon ... about", account 0):
#     https://github.com/LedgerHQ/app-monero/blob/develop/tests/test_crypto.py
#     https://github.com/LedgerHQ/app-monero/blob/develop/tests/conftest.py
#   - Trezor firmware device tests (MNEMONIC12, m/44h/128h/{0,1,2}h):
#     https://github.com/trezor/trezor-firmware/blob/main/tests/device_tests/monero/test_getaddress.py
#     https://github.com/trezor/trezor-firmware/blob/main/tests/device_tests/monero/test_getwatchkey.py
#   - Cake Wallet "Exodus style" BIP-39 tests (25-word seeds):
#     https://github.com/cake-tech/cake_wallet/blob/main/cw_monero/test/bip39_seed_test.dart
#   - Monero's own wallet tests (spend key -> view key, 25 words, address, subaddresses):
#     https://github.com/monero-project/monero/blob/master/tests/functional_tests/wallet.py
#
# Monero English word list: monero-project/monero src/mnemonics/english.h,
# commit 341771ac3e65f88a6e78ca805f8dde2ae6ba7924 (1626 words, checked by hash).

import hashlib
import hmac
import json
import sys
import unicodedata
import zlib

# ---------------------------------------------------------------- Keccak-256

_RC = [
    0x0000000000000001, 0x0000000000008082, 0x800000000000808A, 0x8000000080008000,
    0x000000000000808B, 0x0000000080000001, 0x8000000080008081, 0x8000000000008009,
    0x000000000000008A, 0x0000000000000088, 0x0000000080008009, 0x000000008000000A,
    0x000000008000808B, 0x800000000000008B, 0x8000000000008089, 0x8000000000008003,
    0x8000000000008002, 0x8000000000000080, 0x000000000000800A, 0x800000008000000A,
    0x8000000080008081, 0x8000000000008080, 0x0000000080000001, 0x8000000080008008,
]
_ROT = [
    [0, 36, 3, 41, 18], [1, 44, 10, 45, 2], [62, 6, 43, 15, 61],
    [28, 55, 25, 21, 56], [27, 20, 39, 8, 14],
]
_M64 = (1 << 64) - 1


def _rol(v, n):
    return ((v << n) | (v >> (64 - n))) & _M64 if n else v


def _keccak_f(a):
    # a[x][y], lanes as ints.
    for rc in _RC:
        c = [a[x][0] ^ a[x][1] ^ a[x][2] ^ a[x][3] ^ a[x][4] for x in range(5)]
        d = [c[(x - 1) % 5] ^ _rol(c[(x + 1) % 5], 1) for x in range(5)]
        a = [[a[x][y] ^ d[x] for y in range(5)] for x in range(5)]
        b = [[0] * 5 for _ in range(5)]
        for x in range(5):
            for y in range(5):
                b[y][(2 * x + 3 * y) % 5] = _rol(a[x][y], _ROT[x][y])
        a = [[b[x][y] ^ ((~b[(x + 1) % 5][y]) & b[(x + 2) % 5][y]) for y in range(5)]
             for x in range(5)]
        a[0][0] ^= rc
    return a


def _keccak256_pure(data):
    rate = 136
    msg = bytearray(data)
    msg.append(0x01)  # original Keccak padding (SHA3 would be 0x06)
    while len(msg) % rate:
        msg.append(0)
    msg[-1] |= 0x80
    a = [[0] * 5 for _ in range(5)]
    for off in range(0, len(msg), rate):
        block = msg[off:off + rate]
        for i in range(rate // 8):
            x, y = i % 5, i // 5
            a[x][y] ^= int.from_bytes(block[8 * i:8 * i + 8], "little")
        a = _keccak_f(a)
    out = b""
    for i in range(4):
        out += a[i % 5][i // 5].to_bytes(8, "little")
    return out


try:
    from Crypto.Hash import keccak as _pcd_keccak  # optional cross-check
except ImportError:
    _pcd_keccak = None
KECCAK_CROSS_CHECKED = _pcd_keccak is not None


def keccak256(data):
    h = _keccak256_pure(bytes(data))
    if _pcd_keccak is not None:
        assert h == _pcd_keccak.new(digest_bits=256, data=bytes(data)).digest()
    return h


# Known answers: Keccak-256("") and Keccak-256("abc"), not the SHA3 values.
assert keccak256(b"").hex() == "c5d2460186f7233c927e7db2dcc703c0e500b653ca82273b7bfad8045d85a470"
assert keccak256(b"abc").hex() == "4e03657aea45a94fc7d47ba826c8d667c0d1e6e33a64a036ec44f58fa12d6c45"
assert hashlib.sha3_256(b"").hexdigest() != keccak256(b"").hex()

# ---------------------------------------------------------------- BIP-39 seed


def bip39_seed(mnemonic, passphrase=""):
    m = unicodedata.normalize("NFKD", mnemonic).encode()
    s = unicodedata.normalize("NFKD", "mnemonic" + passphrase).encode()
    return hashlib.pbkdf2_hmac("sha512", m, s, 2048)


# ---------------------------------------------------------------- secp256k1 BIP-32

_P = 2**256 - 2**32 - 977
_N = 0xFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFEBAAEDCE6AF48A03BBFD25E8CD0364141
_G = (0x79BE667EF9DCBBAC55A06295CE870B07029BFCDB2DCE28D959F2815B16F81798,
      0x483ADA7726A3C4655DA4FBFC0E1108A8FD17B448A68554199C47D08FFB10D4B8)


def _k1_add(p, q):
    if p is None:
        return q
    if q is None:
        return p
    if p[0] == q[0] and (p[1] + q[1]) % _P == 0:
        return None
    if p == q:
        lam = 3 * p[0] * p[0] * pow(2 * p[1], _P - 2, _P) % _P
    else:
        lam = (q[1] - p[1]) * pow(q[0] - p[0], _P - 2, _P) % _P
    x = (lam * lam - p[0] - q[0]) % _P
    return (x, (lam * (p[0] - x) - p[1]) % _P)


def _k1_mul(k):
    r, p = None, _G
    while k:
        if k & 1:
            r = _k1_add(r, p)
        p = _k1_add(p, p)
        k >>= 1
    return r


def _k1_pub(k):
    x, y = _k1_mul(k)
    return bytes([2 + (y & 1)]) + x.to_bytes(32, "big")


def _parse_path(path):
    out = []
    for part in path.split("/")[1:]:
        hard = part.endswith("'")
        i = int(part.rstrip("'"))
        out.append(i + (0x80000000 if hard else 0))
    return out


def bip32_secp256k1(seed, path):
    i = hmac.new(b"Bitcoin seed", seed, hashlib.sha512).digest()
    k, c = int.from_bytes(i[:32], "big"), i[32:]
    assert 0 < k < _N
    for idx in _parse_path(path):
        if idx & 0x80000000:
            data = b"\x00" + k.to_bytes(32, "big") + idx.to_bytes(4, "big")
        else:
            data = _k1_pub(k) + idx.to_bytes(4, "big")
        i = hmac.new(c, data, hashlib.sha512).digest()
        il = int.from_bytes(i[:32], "big")
        assert il < _N  # probability ~2^-127; BIP-32 says skip the index
        k = (il + k) % _N
        assert k != 0
        c = i[32:]
    return k.to_bytes(32, "big")  # 32 bytes, big-endian, as BIP-32 serialises it


# BIP-32 test vector 1, m/0'/1 (non-hardened step included).
assert bip32_secp256k1(bytes.fromhex("000102030405060708090a0b0c0d0e0f"), "m/0'/1").hex() == \
    "3c6cb8d0f6a264c91ea8b5030fadaa8e538b020f0a387421a12de9319dc93368"

# ---------------------------------------------------------------- SLIP-10 ed25519 (Trezor only)


def slip10_ed25519(seed, path):
    i = hmac.new(b"ed25519 seed", seed, hashlib.sha512).digest()
    k, c = i[:32], i[32:]
    for idx in _parse_path(path):
        assert idx & 0x80000000, "SLIP-10 ed25519 has hardened steps only"
        i = hmac.new(c, b"\x00" + k + idx.to_bytes(4, "big"), hashlib.sha512).digest()
        k, c = i[:32], i[32:]
    return k


# SLIP-10 ed25519 test vector 1, m/0'.
assert slip10_ed25519(bytes.fromhex("000102030405060708090a0b0c0d0e0f"), "m/0'").hex() == \
    "68e0fe46dfb67e368c75379acec591dad19df3cde26e63b93a8e704f1dade7a3"

# ---------------------------------------------------------------- ed25519 group (Monero's)

_Q = 2**255 - 19
L = 2**252 + 27742317777372353535851937790883648493
_D = -121665 * pow(121666, _Q - 2, _Q) % _Q
_I = pow(2, (_Q - 1) // 4, _Q)


def _xrecover(y):
    xx = (y * y - 1) * pow(_D * y * y + 1, _Q - 2, _Q)
    x = pow(xx, (_Q + 3) // 8, _Q)
    if (x * x - xx) % _Q:
        x = x * _I % _Q
    if x % 2:
        x = _Q - x
    return x


_BY = 4 * pow(5, _Q - 2, _Q) % _Q
_B = (_xrecover(_BY), _BY, 1, _xrecover(_BY) * _BY % _Q)  # extended coords


def _ed_add(p, q):
    x1, y1, z1, t1 = p
    x2, y2, z2, t2 = q
    a = (y1 - x1) * (y2 - x2) % _Q
    b = (y1 + x1) * (y2 + x2) % _Q
    c = t1 * 2 * _D * t2 % _Q
    d = z1 * 2 * z2 % _Q
    e, f, g, h = b - a, d - c, d + c, b + a
    return (e * f % _Q, g * h % _Q, f * g % _Q, e * h % _Q)


def _ed_mul(s, p):
    r = (0, 1, 1, 0)
    while s:
        if s & 1:
            r = _ed_add(r, p)
        p = _ed_add(p, p)
        s >>= 1
    return r


def _ed_encode(p):
    x, y, z, _ = p
    zi = pow(z, _Q - 2, _Q)
    x, y = x * zi % _Q, y * zi % _Q
    return (y | ((x & 1) << 255)).to_bytes(32, "little")


def sc_reduce32(b32):
    """Monero's sc_reduce32: the 32 bytes as a little-endian integer, mod l."""
    assert len(b32) == 32
    return (int.from_bytes(b32, "little") % L).to_bytes(32, "little")


def sc_int(b32):
    return int.from_bytes(b32, "little")


def pub(sec):
    return _ed_encode(_ed_mul(sc_int(sec), _B))


# RFC 8032 test 1 sanity check of the base point: not a key check (ed25519
# signing keys are hashed and clamped; Monero scalars are not).
assert _ed_encode(_B).hex() == "5866666666666666666666666666666666666666666666666666666666666666"

# ---------------------------------------------------------------- Monero encoding

_B58 = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz"
_B58_SIZES = [0, 2, 3, 5, 6, 7, 9, 10, 11]


def monero_b58(data):
    out = ""
    for off in range(0, len(data), 8):
        block = data[off:off + 8]
        n = int.from_bytes(block, "big")
        s = ""
        for _ in range(_B58_SIZES[len(block)]):
            n, r = divmod(n, 58)
            s = _B58[r] + s
        out += s
    return out


def varint(n):
    out = b""
    while n >= 0x80:
        out += bytes([(n & 0x7F) | 0x80])
        n >>= 7
    return out + bytes([n])


PREFIX = {  # cryptonote_config.h
    "mainnet": {"standard": 18, "subaddress": 42},
    "testnet": {"standard": 53, "subaddress": 63},
    "stagenet": {"standard": 24, "subaddress": 36},
}


def address(net, kind, spend_pub, view_pub):
    raw = varint(PREFIX[net][kind]) + spend_pub + view_pub
    return monero_b58(raw + keccak256(raw)[:4])


def subaddress(net, view_sec, spend_pub_bytes, major, minor):
    """Monero subaddress (major, minor): D = B + Hs("SubAddr\\0" || a || major || minor)G, C = aD."""
    assert (major, minor) != (0, 0), "(0, 0) is the primary address"
    m = sc_reduce32(keccak256(b"SubAddr\x00" + view_sec + major.to_bytes(4, "little")
                              + minor.to_bytes(4, "little")))
    # Decode the spend public key to add to it.
    y = sc_int(spend_pub_bytes) & ((1 << 255) - 1)
    x = _xrecover(y)
    if (x & 1) != (spend_pub_bytes[31] >> 7):
        x = _Q - x
    bpt = (x, y, 1, x * y % _Q)
    d = _ed_add(bpt, _ed_mul(sc_int(m), _B))
    c = _ed_mul(sc_int(view_sec), d)
    return address(net, "subaddress", _ed_encode(d), _ed_encode(c))


WORDS = (
    "abbey abducts ability ablaze abnormal abort abrasive absorb abyss academy aces aching "
    "acidic acoustic acquire across actress acumen adapt addicted adept adhesive adjust adopt "
    "adrenalin adult adventure aerial afar affair afield afloat afoot afraid after against "
    "agenda aggravate agile aglow agnostic agony agreed ahead aided ailments aimless airport "
    "aisle ajar akin alarms album alchemy alerts algebra alkaline alley almost aloof alpine "
    "already also altitude alumni always amaze ambush amended amidst ammo amnesty among amply "
    "amused anchor android anecdote angled ankle annoyed answers antics anvil anxiety anybody "
    "apart apex aphid aplomb apology apply apricot aptitude aquarium arbitrary archer ardent "
    "arena argue arises army around arrow arsenic artistic ascend ashtray aside asked asleep "
    "aspire assorted asylum athlete atlas atom atrium attire auburn auctions audio august aunt "
    "austere autumn avatar avidly avoid awakened awesome awful awkward awning awoken axes axis "
    "axle aztec azure baby bacon badge baffles bagpipe bailed bakery balding bamboo banjo "
    "baptism basin batch bawled bays because beer befit begun behind being below bemused "
    "benches berries bested betting bevel beware beyond bias bicycle bids bifocals biggest "
    "bikini bimonthly binocular biology biplane birth biscuit bite biweekly blender blip "
    "bluntly boat bobsled bodies bogeys boil boldly bomb border boss both bounced bovine "
    "bowling boxes boyfriend broken brunt bubble buckets budget buffet bugs building bulb "
    "bumper bunch business butter buying buzzer bygones byline bypass cabin cactus cadets cafe "
    "cage cajun cake calamity camp candy casket catch cause cavernous cease cedar ceiling cell "
    "cement cent certain chlorine chrome cider cigar cinema circle cistern citadel civilian "
    "claim click clue coal cobra cocoa code coexist coffee cogs cohesive coils colony comb cool "
    "copy corrode costume cottage cousin cowl criminal cube cucumber cuddled cuffs cuisine "
    "cunning cupcake custom cycling cylinder cynical dabbing dads daft dagger daily damp "
    "dangerous dapper darted dash dating dauntless dawn daytime dazed debut decay dedicated "
    "deepest deftly degrees dehydrate deity dejected delayed demonstrate dented deodorant depth "
    "desk devoid dewdrop dexterity dialect dice diet different digit dilute dime dinner diode "
    "diplomat directed distance ditch divers dizzy doctor dodge does dogs doing dolphin "
    "domestic donuts doorway dormant dosage dotted double dove down dozen dreams drinks "
    "drowning drunk drying dual dubbed duckling dude duets duke dullness dummy dunes duplex "
    "duration dusted duties dwarf dwelt dwindling dying dynamite dyslexic each eagle earth easy "
    "eating eavesdrop eccentric echo eclipse economics ecstatic eden edgy edited educated eels "
    "efficient eggs egotistic eight either eject elapse elbow eldest eleven elite elope else "
    "eluded emails ember emerge emit emotion empty emulate energy enforce enhanced enigma enjoy "
    "enlist enmity enough enraged ensign entrance envy epoxy equip erase erected erosion error "
    "eskimos espionage essential estate etched eternal ethics etiquette evaluate evenings "
    "evicted evolved examine excess exhale exit exotic exquisite extra exult fabrics factual "
    "fading fainted faked fall family fancy farming fatal faulty fawns faxed fazed feast "
    "february federal feel feline females fences ferry festival fetches fever fewest fiat "
    "fibula fictional fidget fierce fifteen fight films firm fishing fitting five fixate fizzle "
    "fleet flippant flying foamy focus foes foggy foiled folding fonts foolish fossil fountain "
    "fowls foxes foyer framed friendly frown fruit frying fudge fuel fugitive fully fuming "
    "fungal furnished fuselage future fuzzy gables gadget gags gained galaxy gambit gang gasp "
    "gather gauze gave gawk gaze gearbox gecko geek gels gemstone general geometry germs "
    "gesture getting geyser ghetto ghost giant giddy gifts gigantic gills gimmick ginger girth "
    "giving glass gleeful glide gnaw gnome goat goblet godfather goes goggles going goldfish "
    "gone goodbye gopher gorilla gossip gotten gourmet governing gown greater grunt guarded "
    "guest guide gulp gumball guru gusts gutter guys gymnast gypsy gyrate habitat hacksaw "
    "haggled hairy hamburger happens hashing hatchet haunted having hawk haystack hazard "
    "hectare hedgehog heels hefty height hemlock hence heron hesitate hexagon hickory hiding "
    "highway hijack hiker hills himself hinder hippo hire history hitched hive hoax hobby "
    "hockey hoisting hold honked hookup hope hornet hospital hotel hounded hover howls hubcaps "
    "huddle huge hull humid hunter hurried husband huts hybrid hydrogen hyper iceberg icing "
    "icon identity idiom idled idols igloo ignore iguana illness imagine imbalance imitate "
    "impel inactive inbound incur industrial inexact inflamed ingested initiate injury inkling "
    "inline inmate innocent inorganic input inquest inroads insult intended inundate invoke "
    "inwardly ionic irate iris irony irritate island isolated issued italics itches items "
    "itinerary itself ivory jabbed jackets jaded jagged jailed jamming january jargon jaunt "
    "javelin jaws jazz jeans jeers jellyfish jeopardy jerseys jester jetting jewels jigsaw "
    "jingle jittery jive jobs jockey jogger joining joking jolted jostle journal joyous jubilee "
    "judge juggled juicy jukebox july jump junk jury justice juvenile kangaroo karate keep "
    "kennel kept kernels kettle keyboard kickoff kidneys king kiosk kisses kitchens kiwi "
    "knapsack knee knife knowledge knuckle koala laboratory ladder lagoon lair lakes lamb "
    "language laptop large last later launching lava lawsuit layout lazy lectures ledge leech "
    "left legion leisure lemon lending leopard lesson lettuce lexicon liar library licks lids "
    "lied lifestyle light likewise lilac limits linen lion lipstick liquid listen lively loaded "
    "lobster locker lodge lofty logic loincloth long looking lopped lordship losing lottery "
    "loudly love lower loyal lucky luggage lukewarm lullaby lumber lunar lurk lush luxury lymph "
    "lynx lyrics macro madness magically mailed major makeup malady mammal maps masterful match "
    "maul maverick maximum mayor maze meant mechanic medicate meeting megabyte melting memoir "
    "menu merger mesh metro mews mice midst mighty mime mirror misery mittens mixture moat "
    "mobile mocked mohawk moisture molten moment money moon mops morsel mostly motherly mouth "
    "movement mowing much muddy muffin mugged mullet mumble mundane muppet mural musical muzzle "
    "myriad mystery myth nabbing nagged nail names nanny napkin narrate nasty natural nautical "
    "navy nearby necklace needed negative neither neon nephew nerves nestle network neutral "
    "never newt nexus nibs niche niece nifty nightly nimbly nineteen nirvana nitrogen nobody "
    "nocturnal nodes noises nomad noodles northern nostril noted nouns novelty nowhere nozzle "
    "nuance nucleus nudged nugget nuisance null number nuns nurse nutshell nylon oaks oars "
    "oasis oatmeal obedient object obliged obnoxious observant obtains obvious occur ocean "
    "october odds odometer offend often oilfield ointment okay older olive olympics omega "
    "omission omnibus onboard oncoming oneself ongoing onion online onslaught onto onward oozed "
    "opacity opened opposite optical opus orange orbit orchid orders organs origin ornament "
    "orphans oscar ostrich otherwise otter ouch ought ounce ourselves oust outbreak oval oven "
    "owed owls owner oxidant oxygen oyster ozone pact paddles pager pairing palace pamphlet "
    "pancakes paper paradise pastry patio pause pavements pawnshop payment peaches pebbles "
    "peculiar pedantic peeled pegs pelican pencil people pepper perfect pests petals phase "
    "pheasants phone phrases physics piano picked pierce pigment piloted pimple pinched pioneer "
    "pipeline pirate pistons pitched pivot pixels pizza playful pledge pliers plotting plus "
    "plywood poaching pockets podcast poetry point poker polar ponies pool popular portents "
    "possible potato pouch poverty powder pram present pride problems pruned prying psychic "
    "public puck puddle puffin pulp pumpkins punch puppy purged push putty puzzled pylons "
    "pyramid python queen quick quote rabbits racetrack radar rafts rage railway raking rally "
    "ramped randomly rapid rarest rash rated ravine rays razor react rebel recipe reduce reef "
    "refer regular reheat reinvest rejoices rekindle relic remedy renting reorder repent "
    "request reruns rest return reunion revamp rewind rhino rhythm ribbon richly ridges rift "
    "rigid rims ringing riots ripped rising ritual river roared robot rockets rodent rogue "
    "roles romance roomy roped roster rotate rounded rover rowboat royal ruby rudely ruffled "
    "rugged ruined ruling rumble runway rural rustled ruthless sabotage sack sadness safety "
    "saga sailor sake salads sample sanity sapling sarcasm sash satin saucepan saved sawmill "
    "saxophone sayings scamper scenic school science scoop scrub scuba seasons second sedan "
    "seeded segments seismic selfish semifinal sensible september sequence serving session "
    "setup seventh sewage shackles shelter shipped shocking shrugged shuffled shyness siblings "
    "sickness sidekick sieve sifting sighting silk simplest sincerely sipped siren situated "
    "sixteen sizes skater skew skirting skulls skydive slackens sleepless slid slower slug "
    "smash smelting smidgen smog smuggled snake sneeze sniff snout snug soapy sober soccer soda "
    "software soggy soil solved somewhere sonic soothe soprano sorry southern sovereign sowed "
    "soya space speedy sphere spiders splendid spout sprig spud spying square stacking stellar "
    "stick stockpile strained stunning stylishly subtly succeed suddenly suede suffice sugar "
    "suitcase sulking summon sunken superior surfer sushi suture swagger swept swiftly sword "
    "swung syllabus symptoms syndrome syringe system taboo tacit tadpoles tagged tail taken "
    "talent tamper tanks tapestry tarnished tasked tattoo taunts tavern tawny taxi teardrop "
    "technical tedious teeming tell template tender tepid tequila terminal testing tether "
    "textbook thaw theatrics thirsty thorn threaten thumbs thwart ticket tidy tiers tiger tilt "
    "timber tinted tipsy tirade tissue titans toaster tobacco today toenail toffee together "
    "toilet token tolerant tomorrow tonic toolbox topic torch tossed total touchy towel toxic "
    "toyed trash trendy tribal trolling truth trying tsunami tubes tucks tudor tuesday tufts "
    "tugs tuition tulips tumbling tunnel turnip tusks tutor tuxedo twang tweezers twice twofold "
    "tycoon typist tyrant ugly ulcers ultimate umbrella umpire unafraid unbending uncle under "
    "uneven unfit ungainly unhappy union unjustly unknown unlikely unmask unnoticed unopened "
    "unplugs unquoted unrest unsafe until unusual unveil unwind unzip upbeat upcoming update "
    "upgrade uphill upkeep upload upon upper upright upstairs uptight upwards urban urchins "
    "urgent usage useful usher using usual utensils utility utmost utopia uttered vacation "
    "vague vain value vampire vane vapidly vary vastness vats vaults vector veered vegan "
    "vehicle vein velvet venomous verification vessel veteran vexed vials vibrate victim video "
    "viewpoint vigilant viking village vinegar violin vipers virtual visited vitals vivid vixen "
    "vocal vogue voice volcano vortex voted voucher vowels voyage vulture wade waffle wagtail "
    "waist waking wallets wanted warped washing water waveform waxing wayside weavers website "
    "wedge weekday weird welders went wept were western wetsuit whale when whipped whole "
    "wickets width wield wife wiggle wildly winter wipeout wiring wise withdrawn wives wizard "
    "wobbly woes woken wolf womanly wonders woozy worry wounded woven wrap wrist wrong yacht "
    "yahoo yanks yard yawning yearbook yellow yesterday yeti yields yodel yoga younger yoyo "
    "zapped zeal zebra zero zesty zigzags zinger zippers zodiac zombie zones zoom "
).split()
assert len(WORDS) == 1626
assert hashlib.sha256("\n".join(WORDS).encode()).hexdigest() == \
    "998df55cb16d2318130c5cf7e9d4408247c8c4674935ee6e07d53f2f00ccf19b"


def monero_mnemonic(spend_sec):
    """Monero's 25-word (English) seed of a private spend key (electrum-words.cpp)."""
    n = len(WORDS)
    words = []
    for i in range(0, 32, 4):
        x = int.from_bytes(spend_sec[i:i + 4], "little")
        w1 = x % n
        w2 = (x // n + w1) % n
        w3 = (x // n // n + w2) % n
        words += [WORDS[w1], WORDS[w2], WORDS[w3]]
    crc = zlib.crc32("".join(w[:3] for w in words).encode()) & 0xFFFFFFFF
    words.append(words[crc % 24])
    return " ".join(words)


# ---------------------------------------------------------------- the schemes


def node_key(scheme, seed, account):
    if scheme == "ledger":
        path = "m/44'/128'/%d'/0/0" % account
        return path, bip32_secp256k1(seed, path)
    if scheme == "cake_bip39":
        path = "m/44'/128'/%d'/0/0" % account
        return path, bip32_secp256k1(seed, path)
    if scheme == "trezor":
        path = "m/44'/128'/%d'" % account
        return path, slip10_ed25519(seed, path)
    raise ValueError(scheme)


def keys(scheme, mnemonic, account=0, passphrase=""):
    seed = bip39_seed(mnemonic, passphrase)
    path, k = node_key(scheme, seed, account)
    if scheme == "ledger":
        # Ledger app-monero monero_init_private_key: b = sc_reduce32(keccak256(k)).
        spend = sc_reduce32(keccak256(k))
    else:
        # Cake BIP-39 and Trezor: b = sc_reduce32(k), k read little-endian.
        spend = sc_reduce32(k)
    view = sc_reduce32(keccak256(spend))  # Monero's account_base::generate
    sp, vp = pub(spend), pub(view)
    return {
        "path": path,
        "bip39_seed": seed.hex(),
        "node_private_key": k.hex(),
        "private_spend_key": spend.hex(),
        "private_view_key": view.hex(),
        "public_spend_key": sp.hex(),
        "public_view_key": vp.hex(),
        "address_mainnet": address("mainnet", "standard", sp, vp),
        "address_stagenet": address("stagenet", "standard", sp, vp),
        "address_testnet": address("testnet", "standard", sp, vp),
        "monero_mnemonic_25": monero_mnemonic(spend),
    }


# ---------------------------------------------------------------- published cross-checks

ABANDON_12 = " ".join(["abandon"] * 11 + ["about"])
ABANDON_24 = " ".join(["abandon"] * 23 + ["art"])

# Ledger app-monero tests/test_crypto.py, device seeded with ABANDON_12.
_l = keys("ledger", ABANDON_12)
assert _l["private_spend_key"] == "3b094ca7218f175e91fa2402b4ae239a2fe8262792a3e718533a1a357a1e4109"
assert _l["private_view_key"] == "0f3fe25d0c6d4c94dde0c0bcc214b233e9c72927f813728b0f01f28f9d5e1201"
assert _l["public_spend_key"] == "dae41d6b13568fdd71ec3d20c2f614c65fe819f36ca5da8d24df3bd89b2bad9d"
assert _l["public_view_key"] == "865cbfab852a1d1ccdfc7328e4dac90f78fc2154257d07522e9b79e637326dfa"
assert _l["address_stagenet"] == \
    "5A8FgbMkmG2e3J41sBdjvjaBUyz8qHohsQcGtRf63qEUTMBvmA45fpp5pSacMdSg7A3b71RejLzB8EkGbfjp5PELVHCRUaE"

# Trezor tests: MNEMONIC12 in tests/common.py, mainnet addresses and watch keys.
_TREZOR12 = "alcohol woman abuse must during monitor noble actual mixed trade anger aisle"
for _acct, _addr, _wk in [
    (0, "4Ahp23WfMrMFK3wYL2hLWQFGt87ZTeRkufS6JoQZu6MEFDokAQeGWmu9MA3GFq1yVLSJQbKJqVAn9F9DLYGpRzRAEXqAXKM",
     "8722520a581e2a50cc1adab4a1692401effd37b0d63b9d9b60fd7f34ea2b950e"),
    (1, "44iAazhoAkv5a5RqLNVyh82a1n3ceNggmN4Ho7bUBJ14WkEVR8uFTe9f7v5rNnJ2kEbVXxfXiRzsD5Jtc6NvBi4D6WNHPie",
     "1f70b7d9e86c11b7a5bee883b75c43d6be189c8f812726ea1ecd94b06bb7db04"),
    (2, "47ejhmbZ4wHUhXaqA4b7PN667oPMkokf4ZkNdWrMSPy9TNaLVr7vLqVUQHh2MnmaAEiyrvLsX8xUf99q3j1iAeMV8YvSFcH",
     "e0671fbed2c9231fe4f286962862813a4a4d153c793bf5d0e3742119723f3000"),
]:
    _t = keys("trezor", _TREZOR12, _acct)
    assert _t["address_mainnet"] == _addr, (_acct, _t["address_mainnet"])
    assert _t["private_view_key"] == _wk, (_acct, _t["private_view_key"])

# Cake Wallet cw_monero/test/bip39_seed_test.dart ("Exodus style").
for _m, _acct, _seed25 in [
    ("meadow tip best belt boss eyebrow control affair eternal piece very shiver", 0,
     "tasked eight afraid laboratory tail feline rift reinvest vane cafe bailed foggy dormant paper "
     "jigsaw king hazard suture king dapper dummy jolted dating dwindling king"),
    ("meadow tip best belt boss eyebrow control affair eternal piece very shiver", 1,
     "palace pairing axes mohawk rekindle excess awful juvenile shipped talent nibs efficient dapper "
     "biggest swung fight pact innocent emerge issued titans affair nearby noises emerge"),
    ("color ranch color remove subway public water embrace before begin liberty fault", 0,
     "somewhere problems gauze gigantic intended foxes upcoming saved waffle pipeline lurk bogeys "
     "empty wipeout abbey italics novelty tucks rafts elite lunar obnoxious awful bugs elite"),
    ("color ranch color remove subway public water embrace before begin liberty fault", 1,
     "playful toxic wildly eluded mesh fainted february mugged maps repent vigilant hitched seventh "
     "threaten clue fetches sample diet number alkaline future cottage tuition vegan alkaline"),
]:
    assert keys("cake_bip39", _m, _acct)["monero_mnemonic_25"] == _seed25, (_m, _acct)

# Monero's own functional tests, tests/functional_tests/wallet.py (check_keys and
# create_subaddresses), which pin the Monero half of the chain from a spend key:
# view key, public keys, 25-word mnemonic, mainnet address and subaddresses.
# https://github.com/monero-project/monero/blob/8340be5e920d881edc006e0896d6074cd06dfb2e/tests/functional_tests/wallet.py
_ms = bytes.fromhex("148d78d2aba7dbca5cd8f6abcfb0b3c009ffbdbea1ff373d50ed94d78286640e")
_mv = sc_reduce32(keccak256(_ms))
assert _mv.hex() == "49774391fa5e8d249fc2c5b45dadef13534bf2483dede880dac88f061e809100"
assert pub(_mv).hex() == "231c9bf8341c6a870d92e3fb98063a90a355fb8dbf74a8561b9d7f9273247e99"
assert pub(_ms).hex() == "1b3bd040020d3712ab84992b773d0a965134eb2df0392fb84af95de8a17be2ab"
assert monero_mnemonic(_ms) == (
    "velvet lymph giddy number token physics poetry unquoted nibs useful sabotage limits benches "
    "lifestyle eden nitrogen anvil fewest avoid batch vials washing fences goat unquoted")
assert address("mainnet", "standard", pub(_ms), pub(_mv)) == \
    "42ey1afDFnn4886T7196doS9GPMzexD9gXpsZJDwVjeRVdFCSoHnv7KPbBeGpzJBzHRCAs9UxqeoyFQMYbqSWYTfJJQAWDm"
for _mm, _sa in [
    ((1, 0), "82pP87g1Vkd3LUMssBCumk3MfyEsFqLAaGDf6oxddu61EgSFzt8gCwUD4tr3kp9TUfdPs2CnpD7xLZzyC1Ei9UsW3oyCWDf"),
    ((2, 0), "8Bdb75y2MhvbkvaBnG7vYP6DCNneLWcXqNmfPmyyDkavAUUgrHQEAhTNK3jEq69kGPDrd3i5inPivCwTvvA12eQ4SJk9iyy"),
    ((0, 1), "84QRUYawRNrU3NN1VpFRndSukeyEb3Xpv8qZjjsoJZnTYpDYceuUTpog13D7qPxpviS7J29bSgSkR11hFFoXWk2yNdsR9WF"),
    ((1, 1), "87qyoPVaEcWikVBmG1TaP1KumZ3hB3Q5f4wZRjuppNdwYjWzs2RgbLYQgtpdu2YdoTT3EZhiUGaPJQt2FsykeFZbCtaGXU4"),
    ((1, 2), "87KfgTZ8ER5D3Frefqnrqif11TjVsTPaTcp37kqqKMrdDRUhpJRczeR7KiBmSHF32UJLP3HHhKUDmEQyJrv2mV8yFDCq8eB"),
]:
    assert subaddress("mainnet", _mv, pub(_ms), *_mm) == _sa, _mm

# ---------------------------------------------------------------- output


def main():
    vectors = []
    for name, mnemonic in [("abandon_12", ABANDON_12), ("abandon_24", ABANDON_24)]:
        k = keys("cake_bip39", mnemonic, 0)
        k["subaddresses_stagenet"] = {
            "%d,%d" % mm: subaddress("stagenet", bytes.fromhex(k["private_view_key"]),
                                     bytes.fromhex(k["public_spend_key"]), *mm)
            for mm in [(0, 1), (0, 2), (1, 0)]
        }
        k["subaddresses_mainnet"] = {
            "%d,%d" % mm: subaddress("mainnet", bytes.fromhex(k["private_view_key"]),
                                     bytes.fromhex(k["public_spend_key"]), *mm)
            for mm in [(0, 1), (0, 2), (1, 0)]
        }
        vectors.append({"name": name, "mnemonic": mnemonic, "passphrase": "", "account": 0,
                        "scheme": "cake_bip39", **k})
    # The same phrases under the two rejected schemes, so a reviewer can see they differ
    # and so a wrong implementation is caught by name, not just by "mismatch".
    others = []
    for name, mnemonic in [("abandon_12", ABANDON_12), ("abandon_24", ABANDON_24)]:
        for scheme in ("ledger", "trezor"):
            k = keys(scheme, mnemonic, 0)
            others.append({"name": name, "scheme": scheme, "path": k["path"],
                           "private_spend_key": k["private_spend_key"],
                           "address_mainnet": k["address_mainnet"]})
    out = {
        "adr": "0059",
        "status": "Decided (ADR 0059, 2026-10-21): Cake Wallet's BIP-39 scheme",
        "generator": "tests/vectors/xmr_derivation.py",
        "scheme": {
            "name": "cake_bip39",
            "bip39": "PBKDF2-HMAC-SHA512, 2048 rounds, salt 'mnemonic' + passphrase (Keystead: empty)",
            "path": "m/44'/128'/account'/0/0, BIP-32 over secp256k1, account = 0 for Keystead",
            "spend": "sc_reduce32(k), k = the 32-byte BIP-32 private key, big-endian as serialised, then read little-endian for the reduction (no Keccak step)",
            "view": "sc_reduce32(keccak256(spend))",
            "keccak": "original Keccak-256 (pad 0x01), not SHA3-256",
            "scalars": "32 bytes little-endian, reduced mod l = 2^252 + 27742317777372353535851937790883648493",
        },
        "published_checks_passed": [
            "Ledger app-monero tests/test_crypto.py (abandon_12, account 0)",
            "Trezor tests/device_tests/monero test_getaddress.py and test_getwatchkey.py (accounts 0-2)",
            "Cake Wallet cw_monero/test/bip39_seed_test.dart (2 phrases, accounts 0-1)",
            "Monero tests/functional_tests/wallet.py (view key, public keys, 25 words, "
            "address, subaddresses 0/1, 1/0, 1/1, 1/2, 2/0)",
        ],
        "not_cross_checked": [
            "abandon_24 has no published Monero vector; it rests on the same code that "
            "reproduces every check above",
            "stagenet and testnet addresses: only the Ledger stagenet primary address is "
            "published; the others differ only by the network prefix byte",
        ],
        "vectors": vectors,
        "other_schemes_for_comparison": others,
    }
    sys.stderr.write("Keccak also checked against pycryptodome: %s\n" % KECCAK_CROSS_CHECKED)
    json.dump(out, sys.stdout, indent=2)
    sys.stdout.write("\n")


if __name__ == "__main__":
    main()
