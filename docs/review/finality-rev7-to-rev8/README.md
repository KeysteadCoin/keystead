# Finality revision 7 → 8: a delta for the outside review

For the outside proof-of-stake expert reviewing `docs/spec/finality.md` (ADR 0018). Revision 7 was the design approved for the public testnet. Revision 8 writes in what building it found. This folder lets you review just that change, as well as revision 8 as a whole.

## What is here

- `finality-rev7-to-rev8.diff`: the whole text change, as a unified diff of `docs/spec/finality.md`.
- `finality-rev7.md` and `finality-rev8.md`: both revisions in full.

## What changed, in short

Revision 8's §12e lists seventeen precisions, each with the section it changes. Plus ADR 0078 (replacing ADR 0076, which an internal review of revision 8 found unsafe): going dormant and returning from dormancy spend credits of their own, fed by what an empty queue leaves and, once a validator has waited 4 epochs, by up to half the churn.

Most are gaps filled the way Ethereum's phase0 and Altair do it. Where they differ from Ethereum or from revision 7's wording, they are worth your attention first:

1. **Burned validators leave the weight totals at once** (§5, §12e item 11). Both the attesting weight and the total drop them. Phase0 keeps a slashed validator in the total until it exits. We believe accountable safety is unaffected, since conflicting finalisations still need a third of a shared registry to equivocate. Please check this.
2. **A burned key's stake entries exit at most two epochs on** (§3, §8, §14; item 13), instead of leaving at once as revision 7 said. This keeps seeded committees fixed, as phase0 keeps a slashed validator seated.
3. **Dormancy and returns have credits of their own** (§2, §14; ADR 0078). Revision 7 let them take a queue's leftover credit. That allowed a lock-up: a validator cycling dormant → return → dormant could keep someone else's coins from ever unlocking. ADR 0076's first fix made them wait for an empty queue. Its saved credit could then be spent in one burst of exits, and its wait had no bound. Now only these moves spend their own credits. A queue's carry-over and a move's never mix, and a guard gives a long-waiting move up to half the churn. The cost: exits or activations can run at as little as half speed while a large offline share drains (§13 item 9).
4. **Justification starts at `E >= 3`** (§5; item 9), as phase0's does. Revision 7 said `E >= 2`.
5. **The commitment's Unbonding entries carry an amount** (§14; item 15), so a burn can count what it destroys. This is a format change, approved by the owner.
6. **Cancellation and burns** (§8; items 14, 16): which restored outputs a cancellation burns, and when evidence is valid and in what order it is checked.

## How it was checked

- Items 1–6 and 8–10 were checked by a separate internal review of the f3 build.
- Items 7 and 11–17 were checked by a separate internal review of revision 8 (see ADR 0077). Its two findings on ADR 0076 led to ADR 0078, and a further separate review checked ADR 0078's build.
- Each item is implemented and tested in `crates/consensus/src/ffg_state.rs` and `crates/node/`.
- Internal reviews are not a substitute for yours. Nothing here has been reviewed outside the project yet.
