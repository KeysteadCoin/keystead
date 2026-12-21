# kstd-xmr-recover

Get the Monero (XMR) in a Keystead wallet without Keystead. You type your
Keystead recovery phrase (12 or 24 words); it shows the **25-word Monero
seed** and your **Monero main address**. Monero wallets that take a 25-word
seed restore from it: Monero GUI, Feather, Cake Wallet, Monerujo. (Hardware
wallets don't: they make their own keys from their own words.)

It also opens a **Keystead XMR export file** (`--open`, below).

It ships with every Keystead release that holds XMR (ADR 0059, "Recovery
tool").

## Before you start

- **Use a computer you trust**, ideally one that is offline. Your recovery
  phrase controls every coin in your wallet, not only XMR.
- The tool never connects to the internet: it has no network code at all
  (a test checks its whole dependency tree). It writes nothing to disk.
- Your words are typed with the screen not showing them, and never on the
  command line, so they don't end up in your shell's history.

## Run it

```
kstd-xmr-recover
```

Type your recovery phrase when asked, then press Enter. It prints:

- your Monero main address. Keystead shows it in Advanced mode; when you
  receive, Keystead gives a new address each time instead. Payments to all
  of those belong to the same words, and a Monero wallet restored from the
  25 words finds every one (Keystead stays within the range such wallets
  look through);
- the 25-word Monero seed;
- what to tell a Monero wallet about the restore height: a date before your
  first XMR payment, or the beginning of the chain if you're not sure.

Options:

- `--show-keys` also prints the private spend and view keys, for wallets
  that restore "from keys".
- `--stagenet` shows the address on Monero's test network (stagenet), for
  Keystead's test builds.
- `--open FILE` shows what a Keystead XMR export file ("Save encrypted" in
  Keystead) holds. It asks for the password you chose when you saved it.

It only shows its results in a terminal window: run with its output sent to
a file or another program, it refuses, so the words are never written to
disk.

## Afterwards

- The 25 words can spend all of this XMR, like your recovery phrase. Don't
  photograph them, paste them into websites, or store them online.
- Close the terminal window when you're done, so the words aren't left on
  screen.

## How it works

The same derivation as the Keystead wallet (`docs/spec/xmr-derivation.md`,
ADR 0059; Cake Wallet's "BIP-39" Monero scheme):

1. the BIP-39 seed of your words (no passphrase);
2. the key at `m/44'/128'/0'/0/0` (BIP-32);
3. the private spend key `b` = that key reduced mod Monero's group order;
   the private view key `a` = Keccak-256 of `b`, reduced;
4. the 25 words encode `b` with Monero's own word list and checksum.

Libraries: `bip39` and `bip32`, RustCrypto's `sha3`, `curve25519-dalek`,
monero-oxide's `monero-wallet` (the address) and `monero-seed` (the 25
words; `third_party/monero-seed`). Its tests reproduce every row of
`tests/vectors/xmr_derivation.json`.

## Build

```
cargo build --release --locked -p kstd-xmr-recover
```

`--locked` builds with exactly the versions in `Cargo.lock`, as releases
are.
