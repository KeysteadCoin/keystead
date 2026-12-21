# 0079 — One signing device per stake

Date: 2026-10-23 · Status: **decided** (owner, 2026-10-23); decision 1 for restored wallets replaced by ADR 0112 (2026-11-18). Builds on `docs/spec/finality.md` §12 (one signer per key) and the f6 review.

## Decisions (owner, 2026-10-23)

1. **Exactly one signing device per stake, chosen explicitly.** "This computer signs for staking" is off by default on any restored wallet, and a restore never turns it on by itself: the user turns it on, after a confirm that names the burn risk. A wallet created on a computer signs there by default, since no other device can hold its phrase yet (the builder's reading; the owner may choose off for new wallets too).
2. **The phone app and light wallets never sign by default;** they use vote delegation instead (`docs/spec/delegation.md`). Light wallets can't sign at all today. The phone app doesn't exist yet: this binds it when it does.
3. **After a restore, no signing until the chain is confirmed by peers in at least 4 distinct network groups** (IPv4 /16, IPv6 /32; announced tips at most 6 blocks below ours on our chain), counting only peers this node dialled: the light client's stale quorum (`header-v4.md` §4.5). Required once per restored wallet, checked and remembered just before its first watch and floor. Not on regtest, which has no peers. It means "not one host or one /16": it isn't protection against a full eclipse.
4. **The signing history exports and imports in the EIP-3076 interchange format** (version 5; `genesis_validators_root` is the network's genesis hash; each vote's source and target epochs and its signing root, Keystead's own `ffg_root`). Importing adds the votes to the signing protection, all or nothing, keeping the higher source where a target is already held, so no new vote can contradict them. Refused: another network's history, a file with nothing for this wallet's key, a source after its target, or an epoch the chain hasn't reached (a crafted file can't stop the wallet signing for good). The wallet shows how many votes it took and up to which epoch.
5. **A per-peer rate limit on relayed votes,** valid duplicates included: block votes 100 a second with bursts of 1,000, finality votes 2,000 a second with bursts of 60,000 (a full pool's rebroadcast every half minute fits; each rebroadcast starts at a random point). Past it they are dropped unread. A pre-testnet gate item.

## Consequences

- Moving signing between computers: stop signing on the old one first, then save its history, load it on the new one, turn signing on there (Advanced mode, Staking screen).
- Wallets restored before this change have no "restored" mark and sign by default like created ones; that is accepted on the test networks.
- Tests: `a_restore_leaves_finality_signing_off`, `two_wallets_from_one_phrase_never_both_sign`, `the_signing_history_exports_and_imports_as_eip_3076`, `restored_wallets_need_four_network_groups`.
- `finality.md` §12 should say this in its next revision.
