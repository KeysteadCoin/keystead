# 0004 — Header version 2: committed block filters and a reserved field

Date: 2026-10-13 · Status: accepted and implemented (owner: "go ahead with the header change")

## Problem

The header committed to a block's transactions but not to what the chain's coins are. A light-wallet server could prove a coin exists, but a wallet could not tell when the server left one out.

## Decisions

1. **`filter_root` in every header**: a chained commitment to a compact filter over every output lock and every spent outpoint in the block. Construction and parameters follow Bitcoin's BIP158 (Golomb-coded set, P = 19, M = 784,931, SipHash-2-4). Full definition: `docs/spec/consensus.md` §4.5.
2. **The filter is keyed by the parent block's hash**, not the block's own hash as in BIP158, because the filter is committed inside the block's own hash. The parent hash is passed through a tagged hash first: review found that its leading bytes are proof-of-work zeros, so using them raw would have left most of the key constant.
3. **`reserved`: 32 bytes that must be zero**, held for a future UTXO-set commitment so that adding one does not need another header format.
4. **Header version is now 2** and the header is 152 bytes. Version 1 headers are invalid.
5. **Filters over a UTXO commitment, for now**: filters are a proven design, need no consensus-maintained accumulator, and fully close the hidden-coin gap. A UTXO commitment (which would also allow fast sync) is a much larger build.

## Costs

- 64 more bytes per header: about 34 MB per year of headers at 60-second blocks.
- Every node builds one filter per block when validating: one SipHash per output and input.
- A filter is about 21 bits per item, so a light wallet downloads roughly 3 bytes per output or input on the chain.

## Effect on existing chain data

**All existing chain data is invalid.** The three genesis blocks were re-mined (new nonces and hashes in the spec, §8). Delete any `data/` directory created before this change; the node refuses to open it ("belongs to a different network").

Nothing public existed, so no migration is provided.

## Not done here

- Serving filters over P2P. They are available over RPC (`getblockfilter`); a P2P message belongs with the light wallet in phase 2.
- Storing filters. The node rebuilds a filter from its block on request.