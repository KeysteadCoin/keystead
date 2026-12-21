# Family recovery without the Keystead app

Keystead's family recovery splits your recovery words into pieces using **SLIP-39**, the open standard Trezor published. If Keystead ever disappears, you can rebuild your recovery words from enough pieces with `recover.py`. It uses only two widely used libraries and none of Keystead's code.

1. On a computer you trust, ideally offline, install Python 3 and then:
   ```
   pip install shamir-mnemonic==0.3.0 mnemonic==0.21
   ```
2. Run `python recover.py`, type or paste one piece per line, and finish with an empty line.
3. It prints your 12 (or 24) recovery words. They work in any BIP-39 wallet.

**Why not a Trezor or another SLIP-39 tool?** Keystead's pieces rebuild your BIP-39 recovery *words*, so your words stay the same everywhere. A SLIP-39 tool would treat the rebuilt secret as a wallet of its own and show a different, empty wallet. Use this script instead. It does the one extra step of turning the secret back into your words.

**Keep it safe:** anyone with enough pieces can take your money. Close the window when you're done, and don't save the output anywhere.

`recover.py` is tested against pieces made by Keystead (`tests/vectors/slip39/keystead_family.json`). See ADR 0024 and ADR 0025.
