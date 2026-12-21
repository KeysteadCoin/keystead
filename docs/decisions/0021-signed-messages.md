# 0021 — KSTD signed messages

Date: 2026-10-14 · Status: accepted and built (owner: "go with your recommendations", option (a)). Spec: `docs/spec/signed-messages.md`. Design: `docs/design/wallet-safety.md` §6.3.

## Decision

KSTD signed messages use a **labelled (tagged) hash**:

- The digest is `tagged_hash("KSTD/signed-message/v1", magic || lock || len || message)`.
- The signature is the consensus `Witness` (spend condition plus the required signatures) behind a version byte, in hex.

## Options considered

- **(a) Labelled hash: chosen.**
  - Verification uses the chain's own witness structure rules and the same audited libsecp256k1. No new cryptography is involved.
  - Multisig addresses work unchanged.
  - The tag keeps these signatures apart from transaction and vote signatures. The network magic keeps them apart across networks. Other chains use different prefixes.
- **(b) BIP-322 "virtual transaction".** Closer to Bitcoin's newer standard. But it needs a placeholder input that KSTD's transaction format does not model cleanly, which means more code for no safety gain here.

## Notes

- **Encoding:** the signature is hex, not base64. Hex avoids a new dependency, and the `hex` crate is already used. A single-key signature is 216 characters.
- **Verification code:** it lives in `wallet-core` (`message.rs`). It reimplements about 15 lines of the per-signature check in `consensus::validate::verify_input` instead of refactoring that consensus function, so consensus code is untouched. If the two ever diverge, the spec governs.
- **Signing policy (wallet only):**
  - The tool refuses empty or over-long text (over 1,000 characters).
  - It refuses hex that decodes to a KSTD transaction (ignoring whitespace and a leading `0x`), and EIP-712 typed data anywhere in JSON, nested or string-encoded. These guard against people being tricked; the tag is what makes signatures safe.
  - Only receive and change addresses sign; voting keys never do.
- **IPC:** the message text and the address go into Rust, and the signature comes out. No key crosses.
- **Test vectors:** `tests/vectors/signed_message.json` holds 3 valid cases (two single-key, one 2-of-3) and 13 invalid ones: 8 format cases, including a high-S signature, and 5 structure cases. An ignored test (`write_vectors`) regenerates the file, and the `vectors` test pins it.

## Known limits

- **Line endings:** web text boxes turn CRLF into LF, so a CRLF-signed message from another tool cannot be verified by pasting it in. The spec tells signers to use LF.
- **What a valid result proves:** that the address's owner signed this text at some point, not that the person sending it is that owner. The Verify tab says so.

## Effect on existing data

None. This is not a consensus rule, and nothing on chain changes.
