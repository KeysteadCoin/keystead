# Payment links (KSTD)

Status: **adopted** 2026-10-14 (owner: "go with your recommendations"; ADR 0023). This is **not a consensus rule**: nodes never see links. It fixes the format so every wallet and tool writes and reads the same links. The scheme name `keystead:` was chosen in ADR 0016 #32.

A payment link asks to be paid: an address, optionally an amount and a short note. It follows the rules of Bitcoin's BIP-21, so it will look familiar to other tools. A link only fills in a wallet's Send form. **It never skips the review screen or any spending-safety rule.**

## 1. Form

```
keystead:<address>[?<key>=<value>[&<key>=<value>]...]
```

- The scheme `keystead` and the parameter keys are case-insensitive. Writers use lower case.
- Readers first remove ASCII whitespace (space, tab, line feed, form feed, carriage return) from both ends of the link.
- `<address>` is a KSTD address (bech32m). It may be all upper case, as QR codes in alphanumeric mode carry it; readers lower-case it before decoding. **Mixed case is invalid** (as in BIP-173).
- A `#` anywhere makes the link invalid. URL parsers disagree on fragments, so the same link could otherwise ask for different things in different wallets.
- The query is split on `&`. Each part is `key=value`; a part with no `=` has an empty value. Empty parts, and parts whose key is empty, are skipped.
- Keys and values are percent-decoded (RFC 3986). `+` is a literal plus sign, not a space. A `%` must be followed by exactly two hex digits (`0-9 a-f A-F`; no sign). Anything else, or a decoded value that is not valid UTF-8, makes the link invalid.
- Keys are compared after decoding and ASCII lower-casing, so `amount`, `Amount` and `%61mount` are the same key.

## 2. Parameters

| Key | Meaning |
|---|---|
| `amount` | The amount asked for, in KSTD, as a plain decimal: one or more digits, then optionally `.` and 1 to 8 digits. No sign, exponent, grouping or spaces. It must be more than zero and at most the supply cap (21,000,000). |
| `message` | A note for the payer, at most 80 Unicode scalar values after decoding (counted before any trimming or cleaning). It travels in the link only; nothing goes on the blockchain. |
| `req-*` | Any key starting with `req-` is a **required** feature. A reader that does not know it must refuse the whole link (as in BIP-21), so a future must-have feature is never silently skipped. No `req-` keys are defined yet. |
| anything else | Optional. Readers ignore keys they do not know (for example `label`). |

Writers emit `amount`, then `message`. They percent-encode every byte of the note except the unreserved characters `A–Z a–z 0–9 - . _ ~`, and write the amount in the shortest form, with no trailing zeros. A writer leaves out an empty note.

## 3. Reading

A reader (here `wallet-core`, `link::parse`) refuses, with a plain reason, a link that:

- is longer than 2,000 characters after the outer whitespace is removed (checked before anything else);
- does not start with `keystead:`;
- has an address that does not decode, or that belongs to a different network ("this payment link is for a different Keystead network");
- has a mixed-case address or a `#`;
- has a bad amount, a note over 80 characters, bad percent-encoding, or the same key twice;
- has an unknown `req-` key.

Error messages never repeat text taken from the link, which could carry a phishing sentence.

**Showing the note.** The note is someone else's text. After decoding and the 80-character check, readers:
1. remove Unicode `White_Space` from both ends;
2. remove hidden characters, which can hide or reorder text: every control character (category Cc), and U+00AD, U+0600–U+0605, U+061C, U+06DD, U+070F, U+180E, U+200B–U+200F, U+2028–U+202E, U+2060–U+2064, U+2066–U+206F, U+FEFF, U+FFF9–U+FFFB, U+E0001 and U+E0020–U+E007F;
3. keep at most 2 combining marks in a row (U+0300–U+036F, U+1AB0–U+1AFF, U+1DC0–U+1DFF, U+20D0–U+20FF, U+FE20–U+FE2F), so stacked accents cannot draw over the rest of the screen;
4. remove Unicode `White_Space` from both ends again, since removing a hidden character can leave spaces at an end. (Added 2026-10-16, ADR 0035: without it, a note read and written back by a reader that trims could differ.)

An empty result means no note. The note is shown as plain text, never as HTML or links, inside its own box, and only next to a payment to the link's own address.

## 4. Privacy

Anyone who sees a link can read its note and the amount, and can tie the address to whoever shared it. Wallets say so where links are made.

## 5. Test vectors

`tests/vectors/payment_links.json` gives valid links on regtest, with the expected address, amount and cleaned note. It also gives invalid links, each with a reason and an error code: `not_a_link`, `too_long`, `bad_address`, `wrong_network`, `bad_amount`, `note_too_long`, `bad_encoding`, `duplicate` or `required`. Every implementation must reject each invalid link for the stated reason.
