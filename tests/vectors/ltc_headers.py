"""Litecoin header and filter-header vectors (phase 8, LTC step L3; ADR 0092).

A separate implementation of Litecoin's header rules, written from
Litecoin Core's `pow.cpp`, `chainparams.cpp` and `validation.cpp` rather
than from the Rust code: scrypt proof of work, the retarget (Litecoin goes
back a full 2,016 blocks, and shifts by one bit against overflow), the
test network's minimum-difficulty blocks, the median-time-past rule, and
BIP157's filter-header chain. Test-only.

Input: `ltc_headers_raw.json`, real headers fetched from Litecoin peers
(see its `source`). Each network's data is the last 11 headers of a
retarget period, the 60 after it, and the block the retarget looks back to
(the anchor). This script checks every rule on them; only then does it
write the light client's checkpoint for the period's last block and the
filter headers after it.

`mainnet` and `testnet` are the release checkpoints; `mainnet_segwit` and
`testnet_segwit` the older ones a restore starts from (checklist 6.4): the
last block before SegWit activated (1,201,536 on mainnet and 6,048 on
testnet, `SegwitHeight` in Litecoin Core's `chainparams.cpp`), so the first
block scanned is the first that could pay a SegWit address. The testnet one
is a minimum-difficulty block, so its walk bits come from the whole period
before it (`period_headers`), every rule checked on each.

Run: python tests/vectors/ltc_headers.py > tests/vectors/ltc_headers.json
"""

import hashlib
import json
import os
import sys

INTERVAL = 2016
SPACING = 150
TIMESPAN = 302_400  # 3.5 days
POW_LIMIT = 2**236 - 1  # 00000fff...: mainnet and testnet


def dsha(b):
    return hashlib.sha256(hashlib.sha256(b).digest()).digest()


def scrypt_hash(header):
    return hashlib.scrypt(header, salt=header, n=1024, r=1, p=1, dklen=32)


def set_compact(bits):
    """arith_uint256::SetCompact, refusing negative, zero and overflow."""
    size = bits >> 24
    word = bits & 0x007FFFFF
    value = word >> 8 * (3 - size) if size <= 3 else word << 8 * (size - 3)
    negative = word != 0 and bits & 0x00800000 != 0
    overflow = word != 0 and (size > 34 or (word > 0xFF and size > 33) or (word > 0xFFFF and size > 32))
    assert not negative and not overflow and value != 0
    return value


def get_compact(value):
    size = (value.bit_length() + 7) // 8
    compact = value << 8 * (3 - size) if size <= 3 else value >> 8 * (size - 3)
    if compact & 0x00800000:
        compact >>= 8
        size += 1
    return compact | size << 24


def retarget(last_bits, first_time, last_time):
    span = min(max(last_time - first_time, TIMESPAN // 4), TIMESPAN * 4)
    new = set_compact(last_bits)
    shift = new.bit_length() > POW_LIMIT.bit_length() - 1
    if shift:
        new >>= 1
    new = new * span % 2**256 // TIMESPAN
    if shift:
        new = (new << 1) % 2**256
    return get_compact(min(new, POW_LIMIT))


def fields(h):
    return dict(
        prev=h[4:36],
        time=int.from_bytes(h[68:72], "little"),
        bits=int.from_bytes(h[72:76], "little"),
    )


def period_walk(net, d, headers, anchor):
    """The test network's walk bits at the checkpoint, from the whole period
    before it (anchor first): each header's proof of work and link, the
    minimum-difficulty rule and the walk (`GetNextWorkRequired`) as Litecoin
    Core applies them inside a period, which the 11 headers alone can't."""
    period = [bytes.fromhex(x) for x in d["period_headers"]]
    assert len(period) == INTERVAL + 1 and period[0] == anchor, net
    assert period[-11:] == headers[:11], net
    limit = get_compact(POW_LIMIT)
    first = d["anchor_height"] + 1  # the period's first block
    assert first % INTERVAL == 0
    walk = None
    for i, h in enumerate(period[1:], start=1):
        f = fields(h)
        prev = fields(period[i - 1])
        assert f["prev"] == dsha(period[i - 1]), (net, first + i - 1)
        assert int.from_bytes(scrypt_hash(h), "little") <= set_compact(f["bits"]), (net, i)
        if i == 1:
            walk = f["bits"]  # the retarget block: where every walk stops
            continue
        if net.startswith("testnet") and f["time"] > prev["time"] + 2 * SPACING:
            assert f["bits"] == limit, (net, first + i - 1)
        else:
            assert f["bits"] == walk, (net, first + i - 1, hex(f["bits"]), hex(walk))
        if f["bits"] != limit:
            walk = f["bits"]
    return walk


def check(net, d):
    test_network = net.startswith("testnet")
    headers = [bytes.fromhex(x) for x in d["headers"]]
    start = d["start_height"]
    anchor = bytes.fromhex(d["anchor_header"])
    checkpoint = start + 10
    assert (checkpoint + 1) % INTERVAL == 0, "the checkpoint ends a period"
    assert d["anchor_height"] == checkpoint - INTERVAL, "Litecoin looks back a full period"
    times = [fields(h)["time"] for h in headers]
    walk = fields(headers[10])["bits"]
    if d.get("period_headers"):
        walk = period_walk(net, d, headers, anchor)
    else:
        # Without the period, the checkpoint must not be a minimum-difficulty
        # block (its walk would end further back).
        assert not (test_network and walk == get_compact(POW_LIMIT)), net
    for i, h in enumerate(headers):
        f = fields(h)
        target = set_compact(f["bits"])
        assert target <= POW_LIMIT
        assert int.from_bytes(scrypt_hash(h), "little") <= target, (net, start + i)
        if i == 0:
            continue
        assert f["prev"] == dsha(headers[i - 1]), (net, start + i)
        height = start + i
        if height <= checkpoint:
            continue
        # Median time past of the 11 before.
        assert f["time"] > sorted(times[i - 11 : i])[5], (net, height)
        prev = fields(headers[i - 1])
        if height % INTERVAL == 0:
            want = retarget(prev["bits"], fields(anchor)["time"], prev["time"])
            assert f["bits"] == want, (net, height, hex(f["bits"]), hex(want))
        elif test_network and f["time"] > prev["time"] + 2 * SPACING:
            # GetNextWorkRequired returns the limit itself: exact, not a choice.
            assert f["bits"] == get_compact(POW_LIMIT), (net, height)
        else:
            # No minimum-difficulty blocks in these stretches: the walk back
            # stops at once, on the block before.
            assert f["bits"] == prev["bits"], (net, height)
    # BIP157: header(n) = dsha(filter_hash(n) || header(n - 1)), byte order
    # as on the wire (the JSON holds them reversed, as RPC prints them).
    assert d["cf_start_height"] == checkpoint + 1
    fh = bytes.fromhex(d["cf_prev_header"])[::-1]
    filter_headers = []
    for x in d["cf_filter_hashes"]:
        fh = dsha(bytes.fromhex(x)[::-1] + fh)
        filter_headers.append(fh[::-1].hex())
    cp = headers[10]
    return dict(
        checkpoint=dict(
            height=checkpoint,
            hash=dsha(cp)[::-1].hex(),
            header=cp.hex(),
            prev_times=times[:10],
            anchor_time=fields(anchor)["time"],
            walk_bits=walk,
            filter_header=d["cf_prev_header"],
        ),
        source=d["source"],
        headers_after=[h.hex() for h in headers[11:]],
        hashes_after=[dsha(h)[::-1].hex() for h in headers[11:]],
        retarget_bits=fields(headers[11])["bits"],
        filter_hashes_after=d["cf_filter_hashes"],
        filter_headers_after=filter_headers,
    )


def self_check():
    # Litecoin mainnet's genesis meets its own target under scrypt, and the
    # compact form round-trips the proof-of-work limit.
    genesis = bytes.fromhex(
        "01000000" + "00" * 32
        + "d9ced4ed1130f7b7faad9be25323ffafa33232a17c3edf6cfd97bee6bafbdd97"
        + "b9aa8e4e" + "f0ff0f1e" + "cd513f7c"
    )
    assert dsha(genesis)[::-1].hex() == "12a765e31ffd4059bada1e25190f6e98c99d9714d334efa41a195a7e7e04bfe2"
    assert int.from_bytes(scrypt_hash(genesis), "little") <= set_compact(0x1E0FFFF0)
    assert get_compact(POW_LIMIT) == 0x1E0FFFFF
    # Bitcoin's first retarget (pow_tests.cpp, get_next_work), where the
    # one-bit shift never applies: 2016 blocks in 1,262,293 s from 0x1d00ffff.
    global TIMESPAN
    saved, TIMESPAN = TIMESPAN, 14 * 24 * 60 * 60
    assert retarget(0x1D00FFFF, 1261130161, 1262152739) == 0x1D00D86A
    TIMESPAN = saved


def main():
    self_check()
    here = os.path.dirname(os.path.abspath(__file__))
    raw = json.load(open(os.path.join(here, "ltc_headers_raw.json")))
    out = {net: check(net, d) for net, d in raw.items()}
    # Retargets near the limit, where Litecoin's one-bit shift applies (the
    # real periods above are far from it): (last bits, time span, result).
    out["retarget_cases"] = [
        [bits, span, retarget(bits, 0, span)]
        for bits in (0x1E0FFFFF, 0x1E0FFFF0, 0x1E07FFFF, 0x1D00FFFF, 0x192ED12F)
        for span in (0, TIMESPAN // 4 - 1, TIMESPAN // 2, TIMESPAN, TIMESPAN * 3, TIMESPAN * 5, -1000)
    ]
    json.dump(out, sys.stdout, indent=1)
    sys.stdout.write("\n")


main()
