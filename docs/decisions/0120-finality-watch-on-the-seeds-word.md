# 0120 — A finality watch may begin on the seeds' word, then runs long

Date: 2026-12-11 · Status: **approved** (owner, 2026-12-11); built on `fix/finality-watch-seeds` for 0.2.4. Separate review done (two passes, 2026-12-14); the owner signed off the final diff and confirmed `LONG_WATCH_EPOCHS` = 36 (2026-12-14). Amends ADR 0079 decision 3 (as extended to every wallet by Block 2 A3-1). Node and wallet policy, not consensus.

## Why

Since 0.2.2, every wallet waits before its first finality watch on a computer until peers in 4 network groups (IPv4 /16, IPv6 /32) confirm its tip. On the testnet, every peer a wallet dials is one of the project's three servers, all in one /16, and no user node is reachable. So no 0.2.2 wallet could begin its watch. A 10,000 KSTD wallet stopped signing after its update, and finality stalled at height 24,580 on 2026-12-09.

## Decisions (owner, 2026-12-11)

1. **Two ways for a key's watch to begin** when its chain isn't confirmed on this computer yet. That covers the first start on a computer, a restored wallet, and a headless signer's new signing record.
   1. **Peers in 4 network groups confirm the tip** (ADR 0079, unchanged). The usual watch follows: 2 epochs plus a random 0–2 (ADR 0112).
   2. **At least 2 release-pinned seeds confirm the tip, and no node this one dialled shows a conflicting branch.** The long watch follows: `LONG_WATCH_EPOCHS` (36) plus the same random 0–2, counting only epochs with a vote due. That is about 12 hours at mainnet's 20-minute epochs and about 16 hours at testnet's 27.
2. **A seed is known by its key, never by its address.**
   - Each release pins the seeds' node keys (ADR 0040), which each seed proves on the encrypted connection when it is dialled (`seed_nodes::seed_keys`).
   - Only nodes this node dialled count, as for the groups.
   - A node at a seed's address that can't prove the seed's key counts for nothing.
   - Testnet pins the two keys published in ADR 0083. Mainnet has none until its seeds exist, so path 2 stays closed there until a release pins them.
3. **A conflicting branch stops the long watch.**
   - A conflicting branch is a tip announced by a dialled node, held by this one, on a branch that leaves ours more than 6 blocks below our tip. A fresh fork at the top is a race for the latest block, not a conflict.
   - While one is shown, a key waits instead of beginning.
   - If one appears during the long watch, the watch ends and nothing is signed. It begins again in full once no dialled node shows one.
   - The usual watch (path 1) isn't affected, as before.
4. **The long watch runs only the first time a key starts on a computer.**
   - When it has run in full, the computer is marked, as path 1 marks it: the wallet's "already passed on this computer" mark (below), or the headless record's flag. Later starts use the usual watch at once.
   - A restart during the long watch starts it again from the beginning.
   - A restored wallet's own confirmation is marked at the same moment.
5. **Headless signers (`kstd-node --finality-seed`) follow the same rule**, through the same code (`keystead_node::first_watch`).
   - A new signing record starts unconfirmed. The flag is kept in the record file, so a restart during the long watch waits again.
   - Records written before this change have no flag and don't wait.
   - `--finality-seed-never-signed` still skips the wait, once per seed.
6. **A signer that can't begin says so plainly, never silently.**
   - **Earn screen:** "confirming" now gives both counts: networks of 4, seed servers of 2. Where the release pins no seeds (mainnet until its seeds exist), it gives the networks' count only, as before.
   - **No seed connected at all:** the Earn screen says the wallet isn't signing yet, that no seed server can be reached, that it starts by itself once it reaches them, and to check the connection.
   - **Conflicting branch:** "conflict" says a computer it connects to shows a different version of the chain.
   - **Long watch:** "watching" says it's the first time on this computer, so the check takes longer.
   - **Node log:** the headless signer logs the same states, each change once.

## The "already passed on this computer" mark, and copying

- **What it is:** a 16-byte HMAC in the operating system's keychain (Windows Credential Manager, macOS Keychain), stored beside the rollback pin (ADR 0086 #17), not in the wallet folder. Its key is derived from the wallet's seed. The message is a fixed label plus the keychain's random install ID (`rollback.rs`, `groups_confirmed`).
- **Copying the wallet folder to another computer:** that computer's keychain has no entry, so the wallet waits there.
- **Copying the keychain record too:** the other computer has another install ID, so the MAC doesn't match. An edited record fails the same way. Test: `the_group_check_is_remembered_per_wallet_and_computer`.
- **Where there's no usable keychain:** the fallback store is a folder outside the wallet folder (`%LOCALAPPDATA%\Keystead\Pins` on Windows), so copying the wallet folder alone still doesn't carry it.
- **Known limit:** a clone of a whole disk or user profile carries the keychain, the install ID and the wallet folder together, so the copy has the mark too. That copy skips only the long first-start watch. It still runs the usual watch, which stops it if it sees the key signing elsewhere (ADR 0112), and it still takes the floor (the earliest vote it may sign). Before this change the same clone skipped the group check in the same way. Nothing on one computer can tell a full clone from the original. The defence is the user signing on one computer only, which the app says on the Earn screen and in the confirm when signing is turned on.

## What the long watch is for

The seeds are the project's own servers. Their word that a tip is current is weaker than peers in 4 independent networks: one operator, or whoever takes over both servers' keys, could show a wallet a private branch.

Path 2 doesn't remove the floor or the watch. It makes the watch long, so a key that also signs on another computer that's online for part of a day is seen before this one signs. A dialled peer on a conflicting branch ends it. A wallet whose only peers are the seeds is trusting them for liveness already, since they are where its blocks come from.

**Limits (separate review, 2026-12-14):**
- Only branches this node holds are judged. If the seeds showed a private branch with more work, an honest peer's tip would sit on a branch with less work, which this node may never fetch, so no conflict is seen. The long watch's length is then the only defence. Counting "a dialled peer's tip we don't hold" as a conflict was not done: a peer that is simply ahead of us announces such tips during every sync.
- A dialled peer that is behind on our own chain is not a conflict, however far behind (fixed in review: it was counted as one at 7 or more blocks behind).

## Consequences

- The testnet's signers can begin again once updated to 0.2.4, without peers in 4 groups. The stalled key's recovery doesn't depend on it, since it goes dormant either way.
- Light-mode wallets don't sign, so they are unaffected.
- No consensus rule, spec, genesis value or fund address changes. `finality.md` §12 should mention it in its next revision, with ADR 0079.
- **Tests:**
  - `a_signer_whose_peers_share_one_network_group_signs_after_the_long_watch`: today's network, the regression.
  - `seeds_that_cant_prove_their_pinned_keys_dont_open_the_long_watch`: unauthenticated seeds refuse path 2.
  - `a_dialled_peer_on_a_conflicting_branch_stops_the_long_watch`: a conflicting branch stops the watch.
  - `only_pinned_seed_keys_confirm_the_tip`.
  - `the_pinned_seed_keys_are_the_published_ones`.
  - `the_long_watch_keeps_a_new_record_waiting_until_it_has_run`: headless.
  - `an_older_record_without_the_flag_doesnt_wait`.
  - `the_long_watch_is_longer_and_only_for_its_own_start`: wallet.
  - `only_a_branch_leaving_ours_deep_enough_conflicts`: the 6/7-block boundary, and peers behind on our chain.
  - `a_stopped_long_watch_counts_for_nothing`: wallet.
  - The Earn screen's texts in `App.test.tsx`.
