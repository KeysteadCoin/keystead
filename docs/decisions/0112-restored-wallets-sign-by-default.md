# 0112 — Restored wallets sign finality votes by default, after a randomised watch

Date: 2026-11-18 · Status: **decided** (owner, 2026-11-18). Replaces ADR 0079 decision 1 for restored wallets; ADR 0079's decisions 2 to 5 stand.

## Decisions (owner, 2026-11-18)

1. **Finality signing is on by default for every desktop wallet, restored ones included.** A second wallet opened from the same recovery words starts signing on its own, but only after its watch (`finality.md` §12): if during the watch it sees its key sign a vote it didn't make, it stops for good and says so, and signs again only when its user turns signing back on (the confirm that names the burn risk is unchanged). The first computer runs the same watch at every start, so whichever computer comes up second is the one that stops.
2. **Each watch lasts 2 epochs plus a random 0 to 2** (`DOPPELGANGER_EPOCHS` + up to `DOPPELGANGER_EXTRA_MAX`), chosen afresh from the OS random source at every start and stored in `meta` (`ffg_extra`). Two computers started at the same moment then usually finish their watches at different times, so the later one sees the earlier one's vote first.
3. **Only epochs with a vote due count** (review M1). The watch ends after as many epochs in which the node reported a finality vote due for this key (`note_finality_duty`) as it lasts, and no sooner than that many epochs after its start. A twin can only be seen once it has something to sign: without this, two computers holding a new stake (or waiting for finality to start) would both pass their watches with nothing to see and sign together at the stake's first vote. With it, each needs 2 to 4 vote epochs of its own, and the shorter one's vote reaches the other first.
4. **ADR 0079 decision 3 stays, and wallet-core enforces it too** (review M2): a restored wallet whose chain isn't yet confirmed by peers in 4 network groups never reports signing as on, whichever program calls it (regtest excepted, as in the app).
5. **A watch's length, its count, its floor and its start are written in one transaction** (review L3), so a new random length never pairs with an old start.

## Why, and the risk accepted

The owner wants staking to keep working after a restore without a hidden setting. The risk the old default avoided remains in a smaller form: two computers whose watches end in the same epoch, neither having seen the other, can both sign. Identical chain views sign identical votes, which aren't slashable; votes differ, and the account is burned, only when the two computers' chains differ at that moment. The random extra wait makes ending together roughly a one-in-three chance instead of a certainty for computers started together, counting vote epochs (decision 3) closes the case where neither had anything to sign during its watch, and the plain warning on the Staking screen stays. The per-vote random delay (f6 review M2) still separates two computers that do end together, most of the time.

## Consequences

- Wallets restored under ADR 0079 keep signing off (their row says off); their users turn it on in Advanced mode, Staking. Accepted on the test networks.
- A new stake's first 2 to 4 vote epochs go unsigned on every computer, after each start too.
- Moving signing to a new computer no longer needs the user to turn it on there; stopping the old one first is still the advice (ADR 0079's consequences).
- After every start, signing begins after 2 to 4 vote epochs (about 40 to 80 minutes on mainnet's 20-block epochs) instead of exactly 2 epochs.
- Tests: `a_restore_signs_after_its_watch`, `a_watch_ends_only_after_votes_due`, `an_unconfirmed_restore_never_signs`, `the_finality_watch_length_is_random_within_bounds`, `two_wallets_from_one_phrase_never_both_sign` (rewritten); the network tests' twins no longer turn signing on by hand.
- `docs/spec/finality.md` §12 should say "2 epochs plus a random 0 to 2" and that restored wallets sign by default, in its next revision (not edited here: the spec changes with sign-off).
