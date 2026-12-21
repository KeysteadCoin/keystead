# Keystead: Monero keys from the recovery phrase

> **Status: published specification** (ADR 0059, 2026-10-21). This is how every Keystead wallet derives its Monero (XMR) keys from the user's one BIP-39 recovery phrase. It is public so that anyone can recover Keystead XMR without Keystead. Test vectors: `tests/vectors/xmr_derivation.py` (a separate implementation) and `tests/vectors/xmr_derivation.json`.

## 1. Derivation

Input: the BIP-39 recovery phrase (12 or 24 English words). Keystead uses no BIP-39 passphrase.

1. **Seed.** `seed = PBKDF2-HMAC-SHA512(password = NFKD(words), salt = "mnemonic", 2048 iterations)`, 64 bytes (BIP-39).
2. **Node key.** `k` = the BIP-32 secp256k1 private key at **`m/44'/128'/0'/0/0`**: 32 bytes, big-endian, as BIP-32 serialises it. 128 is Monero's SLIP-44 coin type. Keystead uses account `0'` only.
3. **Private spend key.** `b = k mod l`, reading the 32 bytes of `k` as a **little-endian** integer, with `l = 2^252 + 27742317777372353535851937790883648493`. Output: 32 bytes, little-endian. (This is Monero's `sc_reduce32`; there is no hash.)
4. **Private view key.** `a = Keccak-256(b) mod l`, with the 32-byte hash read little-endian. **Keccak-256 is the original Keccak** (padding byte `0x01`), as Monero's `cn_fast_hash` uses, **not** NIST SHA3-256.
5. **Public keys.** `B = b·G` and `A = a·G` on ed25519 (Monero's base point).
6. **Address.** Monero's standard address of `(B, A)`:

   | Network | Primary address prefix | Subaddress prefix |
   |---|---|---|
   | mainnet | 18 | 42 |
   | stagenet | 24 | 36 |
   | testnet | 53 | 63 |

   The keys are the same on every Monero network; only the prefix differs. Keystead's test networks use Monero stagenet.
7. **25-word Monero seed.** Monero's English `electrum-words` encoding of `b`, with its checksum word. Any Monero wallet restores from it.

Subaddresses are Monero's own `(major, minor)` scheme from `(a, B)`. Keystead hands out minors in major 0 and stays within 150 minors and 40 majors of the highest used, so other wallets' default lookahead finds them (ADR 0059).

## 2. Compatibility

- **The same keys as Cake Wallet's "BIP-39" Monero restore** (`cw_monero/lib/bip39_seed.dart`; checked against Cake's own tests). A user can type their 12 Keystead words into Cake Wallet and get the same XMR.
- **Keystead's offline recovery tool**, shipped with every release, turns the 12 or 24 words into the 25-word Monero seed and the address. Every Monero wallet restores from those.
- **Not the same keys** as Ledger's Monero app or Coinomi (which hash `k` before step 3), or as Trezor (SLIP-10 ed25519). The 25-word seed still restores in those wallets' Monero software.

## 3. Restore height

A BIP-39 phrase has no birthday. Keystead stores a creation height for each wallet, clamped against the Monero tip it first syncs to. Restoring elsewhere, use a date before the wallet's first XMR payment, or scan from genesis if unsure.

## 4. Test vectors

`tests/vectors/xmr_derivation.json`, for `abandon abandon … about` (12 words) and `abandon … art` (24 words), lists:
- the BIP-39 seed, `k`, `b`, `a`, `B` and `A`;
- the primary addresses on mainnet, stagenet and testnet;
- subaddresses `(0,1)`, `(0,2)` and `(1,0)` on mainnet and stagenet;
- the 25-word seed.

The same phrases under the Ledger and Trezor schemes are included, so a wrong scheme fails by name.

The generator checks itself against published vectors before writing anything:
- Cake Wallet's tests (this scheme);
- Ledger's and Trezor's tests (their schemes, sharing every step after the node key);
- Monero's functional tests;
- the BIP-32 and Keccak-256 known answers.

Implementations must reproduce the whole JSON.
