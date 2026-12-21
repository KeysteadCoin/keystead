#!/usr/bin/env python3
"""Turn Keystead family-recovery pieces back into your recovery words.

Keystead splits your 12 (or 24) recovery words with SLIP-39, the standard
Trezor published. Each piece is a list of 20 (or 33) words. Any enough of
them rebuild your original recovery words, which work in any BIP-39 wallet.

This script needs only two widely used, open-source libraries and none of
Keystead's code:

    pip install shamir-mnemonic==0.3.0 mnemonic==0.21

Run it on a computer you trust, ideally one that is offline. It reads one
piece per line from the keyboard (so the pieces don't end up in your shell
history) and prints your recovery words:

    python recover.py
    <type or paste piece 1, press Enter>
    <type or paste piece 2, press Enter>
    <press Enter on an empty line, or Ctrl+D / Ctrl+Z then Enter>

Licensed MIT, like Keystead. See ADR 0024 and ADR 0025.
"""

import sys

from mnemonic import Mnemonic
from shamir_mnemonic import MnemonicError, combine_mnemonics


def rebuild(pieces):
    """Recovery words from Keystead family pieces (no passphrase)."""
    entropy = combine_mnemonics(pieces, b"")
    if len(entropy) not in (16, 32):
        raise MnemonicError("these are not Keystead family pieces")
    return Mnemonic("english").to_mnemonic(entropy)


def main():
    print("Type or paste one piece per line. Finish with an empty line.", file=sys.stderr)
    pieces = []
    for line in sys.stdin:
        line = " ".join(line.split())
        if not line:
            break
        pieces.append(line)
    try:
        words = rebuild(pieces)
    except MnemonicError as e:
        print(f"Could not rebuild your words: {e}", file=sys.stderr)
        return 1
    print(words)
    return 0


if __name__ == "__main__":
    sys.exit(main())
