#!/usr/bin/env python3
"""Scans release files for personal identifiers and AI provenance.

It is meant for binaries, installers' contents, site files, images and PDFs,
before a release or before the source goes public (mainnet checklist 2.4).
It reads every file as bytes, searches each one as ASCII and as UTF-16
(MSVC's assert paths are UTF-16), and looks inside PNG metadata chunks
(including C2PA `caBX` content credentials) and inflated PDF streams.

Personal words (names, e-mail addresses, user names) never go in this file
or in the repo. Put them one per line in a text file outside the repo and
pass it with --words. Built-in patterns cover only generic leaks: home
folders, build folders, AI provenance.

    python tools/release/identifier-scan.py --words <file outside repo> <file or folder>...

Exit code 0: nothing found. 1: findings, printed with some context.
"""

import argparse
import os
import re
import struct
import sys
import zlib

BACKSLASH = chr(92)

# Generic patterns: home folders, the dev PC's build folders, AI provenance.
BUILTIN = [
    "Users" + BACKSLASH,
    "/Users/",
    "/home/",
    "Keystead-wt",
    "keystead-target",
    "keystead-repro",
    "keystead-keys" + BACKSLASH,
    "keystead-keys/",
    "Anthropic",
    "Claude",
    "c2pa",
]

# Known harmless hits, as (pattern, a byte string seen next to it).
ALLOWED_CONTEXT = [
    # The keystore's format label, not the keys folder.
    ("keystead-keys", b"keystead-keystore-v"),
]


def png_chunks(data):
    """Yields (type, payload) for each PNG chunk, or nothing if not a PNG."""
    if not data.startswith(b"\x89PNG\r\n\x1a\n"):
        return
    i = 8
    while i + 8 <= len(data):
        (n,) = struct.unpack(">I", data[i : i + 4])
        kind = data[i + 4 : i + 8]
        yield kind, data[i + 8 : i + 8 + n]
        i += 12 + n


def blobs(data):
    """The file itself, plus inflated PDF streams and PNG metadata chunks."""
    yield "file", data
    for m in re.finditer(rb"stream\r?\n(.*?)\r?\nendstream", data, re.S):
        try:
            yield "pdf stream", zlib.decompress(m.group(1))
        except zlib.error:
            pass
    for kind, payload in png_chunks(data):
        if kind in (b"caBX", b"tEXt", b"iTXt", b"zTXt", b"eXIf"):
            yield "png " + kind.decode(), payload


def scan(path, words):
    try:
        with open(path, "rb") as f:
            data = f.read()
    except OSError as e:
        return [f"could not read: {e}"]
    found = []
    seen = set()
    for where, blob in blobs(data):
        for w in words:
            if w in seen:
                continue
            for enc in ("ascii", "utf-16-le"):
                try:
                    needle = w.encode(enc)
                except UnicodeEncodeError:
                    needle = w.encode("utf-8") if enc == "ascii" else None
                if not needle:
                    continue
                start = 0
                while True:
                    i = blob.find(needle, start)
                    if i < 0:
                        break
                    start = i + 1
                    ctx = blob[max(0, i - 40) : i + len(needle) + 40]
                    if any(w.startswith(p) and a in ctx for p, a in ALLOWED_CONTEXT):
                        continue
                    found.append(f"{where}: {w!r} ({enc}) ...{ctx!r}...")
                    seen.add(w)
                    break
                if w in seen:
                    break
    return found


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--words", help="file of extra words, one per line, kept outside the repo")
    ap.add_argument("paths", nargs="+")
    args = ap.parse_args()
    words = list(BUILTIN)
    if args.words:
        with open(args.words, encoding="utf-8") as f:
            words += [line.strip() for line in f if line.strip() and not line.startswith("#")]
    files = []
    for p in args.paths:
        if os.path.isdir(p):
            for root, _, names in os.walk(p):
                files += [os.path.join(root, n) for n in names]
        else:
            files.append(p)
    bad = 0
    for path in sorted(files):
        hits = scan(path, words)
        if hits:
            bad += 1
            print(path)
            for h in hits[:20]:
                print("  " + h)
    print(f"{len(files)} files scanned, {bad} with findings")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
