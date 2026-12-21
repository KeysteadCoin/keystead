# 0062 — Room for native assets: reserved numbers, no format change

Date: 2026-10-21 · Status: **decided; reservations only, nothing built** (owner: "go with option A"). Context: the Meme Markets design notes, §3 and their open question 6 (native assets, an approved feature built after the market). Spec: `docs/spec/consensus.md` §3.5 and §4.2 rule 7. Part of Open Decision #13 (format-freeze items).

## Decision

1. **No format change for native assets in header v4's reset.** Tokens arrive later as a soft fork, through hooks the format already has, activated by signalling (ADR 0053).
2. **Three numbers are reserved,** with no meaning under today's rules:
   - **extension output kind `0x04`:** an asset output, payload `asset_id:32 | amount:u64` (40 of the 64 bytes);
   - **transaction extension type 1:** an asset issue (name, ticker, decimals, supply, flags, lock terms);
   - **block extension type 3:** per-block asset settlement (Meme Markets' launch batch and uniform per-block price).
3. **The extension output payload stays at 64 bytes** (option B, raising it to 128, was not taken).

## Why

- **The hooks already carry it.**
  - An extension output has the normal `amount` and `lock` plus a payload that fits an asset.
  - The block filter already covers every output's lock except a data output's, so light wallets find asset outputs with no filter change. The filter is a computed commitment, so changing what it covers would be a hard fork; it doesn't need to change.
  - Transaction extensions (1,024 bytes) hold the issue details.
- **Reserving something refused today gains nothing.** A transaction version or asset field that today's rules refuse needs a loosening to enable, which is a hard fork: the reset this was meant to avoid. The only "reserve now" that works is a number with no meaning yet, which a soft fork can then restrict.
- **Per-block results must be carried, not computed.** A computed merkle leaf can't be added by soft fork (header-v4 §1, the same reason stake burns were to use extension type 1, since released, ADR 0081). Settlement goes in the block extension area, hence type 3.
- **Cost:** none now. No encoding, limit, vector or chain data changes.

## Consequences and limits

- **Each asset output carries at least 1 base unit of KSTD**, because consensus refuses a zero-amount output other than a data output. Relaxing that later would be a hard fork; 0.00000001 KSTD per output is accepted as the cost, and it keeps zero-value outputs from bloating the coin set.
- **A spend rule for asset outputs can only add checks within today's witness form** (a well-formed spend condition and exactly `threshold` signatures, §3.5), with anything more in transaction extensions.
- **Outputs of kind `0x04` created before activation** are anyone-can-spend under today's rules (node policy refuses to relay or mine them). The activating soft fork must say how they are treated: for example, only outputs created at or after activation are assets.
- **Block extension space:** the area is 64 KiB for every type together (ADR 0053). Settlement records of about 50 bytes per token leave room for about 1,300 tokens settling in one block, shared with finality data.
- **The curve and batch-auction rules are not decided here.** The Meme Markets design notes put a bonding curve, a launch batch auction and a uniform per-block price in consensus. That is a large consensus surface, separate from the custodial main market (#5), and it needs its own decision before that design is built.
