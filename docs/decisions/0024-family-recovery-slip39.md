# 0024 — Family recovery: SLIP-39 over the BIP-39 entropy, implemented in-house

Date: 2026-10-14 · Status: accepted (owner: "go with your recommendations, option A"). Core built; screens built later (`0025`). Design: `docs/design/wallet-safety.md` Part 3 (open question 2).

## Decisions

1. **Format: SLIP-39 over the BIP-39 entropy** (design option (a)).
   - The user's 12 (or 24) words are unchanged and keep working in any BIP-39 wallet.
   - Recombined pieces rebuild those same words.
   - Pieces use no passphrase. They are extendable (the current standard default), with iteration exponent 1 (20,000 PBKDF2 iterations), the reference default.
   - Splits offered: 2 of 3 (default) or 3 of 5, in one group.
   - **Drawback:** the pieces rebuild BIP-39 *entropy*, which SLIP-39 tools such as Trezor treat as a seed. Used there, they would open a different, empty wallet. Keystead must publish a small open-source recovery script (pieces → words) so users are never locked in. This is not built yet.
2. **Implemented in-house, because no audited Rust SLIP-39 library exists.**
   - **Survey (2026-10-14):**
     - `slip39`: GPL-3.0, incompatible with our MIT license.
     - `sssmc39`: self-described untested work in progress; last release 2020.
     - Blockchain Commons `sskr`/`bc-shamir`: only the C versions were reviewed, and SSKR is a different format.
     - Trezor's reference is Python and "not for sensitive secrets".
   - This is the "custom crypto" that needs the owner's explicit approval (`docs/design/engineering-rules.md`, Security). The owner approved it on these conditions:
     - **Every primitive is borrowed.** PBKDF2-HMAC-SHA256 comes from RustCrypto `pbkdf2` 0.12 (the one new dependency), HMAC-SHA256 from `hmac`, and the constant-time digest comparison from `subtle`.
     - **Secret bytes are touched only by constant-time code.** GF(256) multiplication is branch-free and table-free. The log/exp tables are used only on public share indices to compute Lagrange coefficients.
       - This differs from Trezor's bitsliced `shamir.c`, but it gives the same property for the secret operands.
     - **It passes all 45 official SLIP-39 test vectors** (`tests/vectors/slip39/trezor_vectors.json`, MIT, copied from `python-shamir-mnemonic`). That includes the BIP-32 root key each valid set implies, and that every valid piece re-encodes to identical words.
     - **It is cross-checked in both directions** against Trezor's `python-shamir-mnemonic` 0.3.0: the reference combines our pieces, and we combine the reference's. The cases cover 128- and 256-bit secrets, passphrases, two-level groups, and extendable and non-extendable pieces. Script and steps: `tests/vectors/slip39/xcheck.py`.
     - **Property tests:**
       - parsing random words or text never panics;
       - any single changed word is caught by the checksum;
       - split→combine round-trips;
       - pieces from different splits never combine.
     - **It got an independent review.** The review found no conformance bugs. It confirmed, line by line against the reference, the field layout, the padding rule, the checksum, the encryption rounds, the split/recover digest and the group rules. Its findings were all fixed:
       - **Hostile work factor:**
         - Generic `combine` refuses iteration exponents above 5 (`MAX_ITERATION_EXPONENT`). At 15, one forged piece would cost minutes of CPU.
         - The family layer goes further. It decodes first and accepts only Keystead's own settings (exponent 1, extendable, one group, 2-of or 3-of) **before any key stretching**, and only a 12- or 24-word result.
       - **Wiping:** buffers that held secret halves or word indices are now wiped and sized up front, so growing them can't leave an unwiped copy behind.
       - **Constant time:** the checksum uses masks instead of branches on secret-derived state. Identical-piece detection compares public fields first, then the value in constant time.
       - **No echoing:** an unknown word is reported by its position, never echoed, and piece text over 1,000 bytes is refused before parsing.
       - **Tighter types:** `Share` fields are private, so an inconsistent piece cannot be built. Pieces that aren't Keystead's get a dedicated `NotFamily` error.
       - **Tests:**
         - the official vectors now assert the *specific* error for each of the 30 invalid sets;
         - new tests cover duplicates beyond the threshold, mismatched lengths and the work limit;
         - pieces made by the reference with production settings (`tests/vectors/slip39/reference_family.json`) are combined on every test run, not only in the opt-in cross-check.
     - **An external audit is required before mainnet.** Until then, family recovery is for testnets only.
3. **Practice recovery** (`RecoveryPhrase::matches_family_pieces`): recombines on this device only, compares to the wallet in constant time, then wipes the result. Nothing is kept or moved.

## Not built yet (needs its own plan)

- **Off the UI thread:** recombining pieces stretches a key (20,000 iterations), so the screens must run it off the UI thread.
- **Screens.** Piece delivery is designed to go over encrypted chat (phase 7) or on paper. Showing or printing a piece is a new exception to "secrets never cross into the UI" (design ground rules). It needs the owner's approval, ideally with Rust writing the printable page straight to a file.
- **The open-source recovery script** (pieces → BIP-39 words) for users who leave Keystead.
- **The design's honest-limits text:** "any 2 can take everything"; re-splitting does not revoke old pieces.

## Effect on existing data

None. Nothing is stored; no consensus change.
