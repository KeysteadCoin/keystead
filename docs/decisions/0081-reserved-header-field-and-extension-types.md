# 0081 — The reserved header field takes any value; block extension types 1 and 2 released

Date: 2026-10-24 · Status: **decided** (owner, 2026-10-24: "go with your recommendations", after the format-freeze audit). A consensus change (decision 1) and a documentation change (decision 2), both before the format freeze.

## Decisions

1. **The header's `reserved` field takes any value** until a soft fork defines it. It was required to be zero (`consensus.md` §4.2 rule 3 for blocks, §4.3 rule 2 for headers), so giving it meaning later, as the planned UTXO-set commitment, would have *loosened* a rule: a hard fork, though the layout wouldn't change. Accepting any value now means a later rule that constrains it is a soft fork. Templates keep setting it to zero, and light clients accept any value too (they apply the same header rules). The field still counts in the header's hash, so it is covered by proof of work like the rest.
2. **Block extension types 1 and 2 are released.** They were reserved for stake burns and finality data (ADR 0053, `header-v4.md` §1), but finality was built with its own block fields and always-present merkle leaves (`finality.md` §3), and its burns follow from the block's evidence, which full nodes and light clients both apply (f4, f7). Only type 3 stays reserved (per-block asset settlement, ADR 0062); any other later feature takes a number by its own soft fork.

## Consequences

- `BlockError::BadReservedField` is gone; the light client's own check for it too.
- Miners could put 32 bytes of their own in the field (as with the nonce, or the coinbase); light clients store them with the header. A later soft fork that defines it makes blocks with any other value invalid from its activation height only: older blocks may carry anything, and light clients must not check them against it. A pool must pin the field to its template's value when it checks shares (phase 6).
- Tests: `the_reserved_header_field_takes_any_value` and the reserved case in `header_context_rules` (both failed before the change); the header vector case is renamed "non-zero reserved (any value, ADR 0081)" and is no longer expected to be refused.
- Docs: `consensus.md` §4.3, §4.10 note and §10.1; `header-v4.md` §1, §4.4 and §8; `finality.md` §3; ADR 0053's note on the extension area; Open Decision #13's summary (format-freeze items).
