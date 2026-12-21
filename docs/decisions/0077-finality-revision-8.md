# 0077 — Finality revision 8: precisions found while building, and the light-client gate

Date: 2026-10-23 · Status: **decided** (owner: "#13: write items 1–17 into finality.md as revision 8", 2026-10-23; item 15 approved separately the same day). Revision 8 is adopted only after the independent review below has run and its findings are answered.

## Decisions (owner, 2026-10-23)

1. **Revision 8 writes in the seventeen precisions** found while building f3 and f4 (`docs/spec/finality.md` §12e lists them with the sections they change). Each fills a gap or follows Ethereum where the spec adapts it; none changes an approved rule except item 15.
2. **Item 15 changes the commitment:** each Unbonding entry in the finality state carries its `amount`, because a burn must add what it destroys to `burned` and the state is rebuilt without the coin set.
3. **Review before adoption.** The f3 build review already checked items 1–6 and 8–10. Items 7 and 11–17 get an independent review (a reviewer that did not write the code or the text, reporting findings without fixing them) before revision 8 is adopted.
4. **The outside reviewer gets a delta.** The revision 7 → 8 diff is packaged with a cover note in `docs/review/finality-rev7-to-rev8/`, so the outside proof-of-stake expert can re-review the change on its own, as well as revision 8 as a whole.
5. **f7 joins the pre-testnet gate:** light wallets must handle blocks carrying evidence (fetch it, check it and follow its burns, deriving finality themselves, `finality.md` §14) before the public testnet starts. Until then a light client stops at such a block rather than derive a wrong stake root.

## Consequences

ADR 0076 (dormancy and returns wait for empty queues) is written into revision 8 too. Testnet and regtest data already restarted with f4's format; item 15 is in that format. The roadmap's pre-testnet gate gains the f7 item.
