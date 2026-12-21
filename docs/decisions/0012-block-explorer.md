# 0012 — Built-in block explorer

Date: 2026-10-14 · Status: design accepted by the owner (`EXPLORER.md`, marked CONFIRMED); nothing implemented. Full design: `docs/design/explorer.md`.

## Decisions

1. **A shared, read-only `explorer` crate** powers the wallet's Explorer tab and a public web explorer (`apps/explorer-web`). It never signs, holds keys, or depends on key-handling code.
2. **Data sources and labelling:**
   - Full node: local data, fully verified, and queries never leave the machine.
   - Light mode: anything not verified against headers or filters is labelled "Shown by server, not verified".
3. **Indexes:**
   - Block and transaction lookups are always on.
   - An address index is opt-in. It lives in a separate database, and is rebuilt deterministically after a reorganisation.
4. **Simple mode** gets only a plain-words Details view per transaction. **Advanced mode** gets the full Explorer tab.
5. **Keystead-specific pages:**
   - mining lanes;
   - staker votes;
   - finality;
   - staking;
   - service nodes, including the founder label;
   - dev and LP fund flows;
   - supply;
   - the liquidity-pool proof.
6. **The public explorer** has no wallet functions, logins or "connect wallet". The wallet links only to the official URL.
7. **Search input** is parsed strictly into one of four types. Server text is never rendered as HTML.

## Review findings recorded with the decision

- **The node has no transaction index yet.** One must be built.
- **Light mode cannot verify finality or votes** until a stake-snapshot commitment exists (Open Decision #13).
- **On-chain public notes for fund payments** need a KSTD data output (#13).

## Still open

Open Decision #17: whether the address index ships in v1, hosting, and a Simple-mode stats page.

## Effect on existing code and chain data

None. Indexes are kept outside consensus data.
