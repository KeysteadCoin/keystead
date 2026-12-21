# 0023 — Payment links

Date: 2026-10-14 · Status: accepted and built (owner: "go with your recommendations"). Spec: `docs/spec/payment-links.md`. Design: `docs/design/wallet-safety.md` §6.4. Scheme name: ADR 0016 #32.

## Decisions

1. **Format:** `keystead:<address>?amount=<KSTD>&message=<note>`, following BIP-21.
   - The amount is a strict decimal: up to 8 decimal places, above zero, at most the supply cap.
   - The note is at most 80 characters, the same cap as payment messages in the design.
   - Unknown keys are ignored, except `req-*` keys, which make the link invalid.
   - `+` is a literal plus (RFC 3986).
2. **Hostile input:**
   - Links over 2,000 characters are refused before parsing.
   - Duplicate keys (after decoding and lower-casing), bad percent-encoding, invalid UTF-8, a `#` fragment, a mixed-case address, a bad address or one for another network are refused with a plain reason.
   - Error messages never repeat text from the link.
   - Property tests show the parser never panics and that build→parse round-trips.
3. **The note is someone else's text.**
   - Controls and invisible format characters (bidirectional overrides, zero-width characters, tag characters, line separators) are removed.
   - Runs of combining marks are cut to 2.
   - It is shown as plain text in its own clipped box, and only next to a payment to the link's own address.
   - Pasting a new link, or a link that fails, clears the previous link's amount and note.
4. **A link only fills the Send form.**
   - Pasting a link into "Who to" fills in the address, the amount and the note.
   - The payment still goes through the review screen and every spending-safety rule; there is no other path.
   - The note is shown on the review.
5. **Receive:** "Ask for an amount and add a note" builds the link and a QR code locally, and says that anyone who sees the link can read the note and the amount.
6. **Review.** An independent review found no high-severity issues. All its findings were fixed: the stale note and amount, link text echoed in errors, `%+A`, fragments, display cleaning, spec precision, and error codes in the vectors.
7. **No new dependencies.** Percent-encoding is about 30 lines in `wallet-core/src/link.rs`, less than the 50-line bar in `docs/design/engineering-rules.md`.

## Not in this slice

- Opening links from a browser or other apps: registering the `keystead:` scheme needs the installer and a deep-link plugin. That belongs with the installer work.
- Scanning QR codes with a camera.
- The "let them reply in Keystead chat" option, which waits for chat.
- Keeping the note with the payment in Activity. It is shown on the review only.

## Effect on existing data

None. This is not a consensus rule, and nothing is stored.
