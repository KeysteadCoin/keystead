# Signed messages (KSTD)

Status: **adopted** 2026-10-14 (owner approved option (a), "labelled hash"; ADR 0021). This is **not a consensus rule**: nodes never see these signatures. It fixes the format so every Keystead wallet, and any other tool, produces and accepts the same signatures.

A signed message proves that whoever controls a KSTD address agreed to a piece of text, without moving money. Uses: proving ownership to an exchange or a buyer, or settling a dispute.

## 1. What is signed

```
digest = tagged_hash("KSTD/signed-message/v1",
                     magic || lock || len || message)
```

- `tagged_hash(tag, data)` is `SHA256(SHA256(tag) || SHA256(tag) || data)`, the same construction the chain uses everywhere (BIP-340 style).
- `magic`: the network's 4 message-start bytes (consensus §8). A signature made for one network is invalid on every other.
- `lock`: the 32-byte lock hash of the address being signed for (the hash of its spend condition, consensus `KSTD/lock/v0`).
- `len`: the byte length of `message` as a 4-byte little-endian unsigned integer.
- `message`: the exact UTF-8 bytes of the text. **No normalisation of any kind**: not of line endings, Unicode form, or whitespace. Wallets must sign and verify the bytes as given.
  - **Line endings:** text boxes in web-based interfaces, including the Keystead wallet's, always hand over line breaks as LF. A message signed with CRLF line breaks therefore cannot be verified by pasting it into such a box. Signers should use LF line breaks.

The digest is written in hex in byte order, exactly as the hash function outputs it (no reversal).

**Message limits.** At least 1 character and at most 1,000 Unicode scalar values (so at most 4,000 bytes). A message outside these limits has no valid signature.

**Why it cannot be misused elsewhere.**
- The tag differs from every consensus tag (`KSTD/sighash/v1`, `KSTD/vote/v2`, `KSTD/txid/v1` and the others). A signed-message digest can therefore never equal a transaction or vote digest, so a message signature can never authorise a spend or a vote.
- Other chains' message formats use their own prefixes or tags: Bitcoin's `"\x18Bitcoin Signed Message:\n"`, BIP-322's `BIP0322-signed-message`, and Ethereum's EIP-191 prefix. A KSTD signature is therefore never valid there, and theirs is never valid here.

## 2. The signature

```
signature = lowercase_hex(version || witness)
```

- `version`: one byte, `0x01`.
- `witness`: the consensus `Witness` encoding (consensus §3): the spend condition (threshold and sorted compressed public keys), then exactly `threshold` signatures in ascending key-index order. Each signature is a 64-byte compact, low-S ECDSA signature over `digest` by `condition.pubkeys[key_index]`.
- A single-key address has a 1-of-1 condition, so its signature is 108 bytes (216 hex characters): the version, the threshold, two 4-byte list lengths, one 33-byte key, one key index and one 64-byte signature. Multisig addresses work the same way with more keys and signatures.

Signers produce deterministic signatures (RFC 6979), so the same key, network, address and message always give the same signature.

## 3. Verifying

Given an address, a message and a signature, a verifier:

1. Removes ASCII whitespace (space, tab, line feed, form feed, carriage return) from both ends of the address, then decodes it for the expected network to get `lock`. A wrong network prefix or checksum fails.
2. Checks the message limits (§1).
3. Removes ASCII whitespace (as in step 1) from both ends of the signature text, then accepts upper- or lower-case hex. The decoded length must be at most 4,096 bytes. Because of this, several texts can encode one signature: compare decoded bytes, never signature text.
4. Requires `version = 0x01`, and that the witness decodes with **no trailing bytes**.
5. Applies the consensus witness structure rules: a valid condition (1 ≤ threshold ≤ keys ≤ 15, keys strictly ascending, every key a valid curve point), exactly `threshold` signatures, and strictly ascending key indexes, each in range.
6. Requires `lock_hash(condition) = lock`.
7. Computes `digest` and checks every signature against its key with libsecp256k1. High-S signatures are rejected.

The result is **valid** or **not valid**. There is no third answer: anything that cannot be decoded is not valid.

## 4. Signing policy (wallet behaviour, not format)

The signing tool in the Keystead wallet refuses:
- an empty message, or one over the limits;
- a message that is a hex-encoded KSTD transaction, ignoring whitespace anywhere and a leading `0x`;
- a message that is JSON holding an EIP-712 typed-data request (an object with `types` and `primaryType`) anywhere: at the top, nested, or inside a JSON-encoded string.

These refusals stop people being tricked into signing something they don't understand. They are not what keeps signatures safe: the tag (§1) already means a message signature can never authorise a spend or an approval anywhere.

The tool is for words the user wrote themselves. Signing happens in `wallet-core`; the UI sends text and receives the signature, and keys never leave Rust.

## 5. Test vectors

`tests/vectors/signed_message.json` gives, for fixed keys on regtest:
- the digest and the expected signature, for single-key addresses and for a 2-of-3 address (the first 2 keys in key order sign);
- cases that must fail:
  - format: a different network, a changed message, a changed address, a changed signature byte, a trailing byte, a bad version, an empty message, and a high-S signature;
  - structure, each for the lock of its own bad condition, so only the structure rule can reject it: threshold 0, keys out of order, duplicate keys, fewer signatures than the threshold, and a key index out of range.

Every implementation must pass them.
