# 0109 — Owner decisions of 2026-11-05: questions #70–#75

Date: 2026-11-05 · Status: **decided** (owner, 2026-11-05). Some parts are built with this ADR; the rest are scheduled as stated.

The owner's words: "#70 (a) 20,160 blocks. #71 (a). #74 (a), with the next P2P change. #75 (a). #72: (1) size-bounded caches now; (2) structural sharing before mainnet using the `imbl` crate (MPL-2.0 exception in deny.toml with the reason), not our own map. #73: (b). Public request for comment now (draft it in docs/review/ for me to post under the project name); the paid scoped review after launch, finished before finality first switches on; a written risk acceptance under checklist 3.4 naming the flag-day soft fork. Burn rule: (ii), evidence burns nothing while ever_on is false. That's a consensus change: write the spec change, tests (including the off-again periods after ever_on and §9's launch window), a separate-agent review, and the testnet reset plan; show me before merging."

## #70 — The KSTD opening window: 20,160 blocks

Trading in the KSTD pools opens **20,160 blocks (about 14 days) after the market's published start** (ADR 0103 #3), and never before block 20,160 or before finality can credit KSTD deposits. Whichever is latest applies. The 30-hour and 24-hour closes, the minimums, the 10-depositor rule and the 25% cap (ADR 0089) count back from that opening height. This is market-server configuration, not consensus. ADR 0103's planned wording changes now read "20,160 blocks after the market's published start" wherever they said "a fixed time later".

## #71 — Mainnet's genesis time: set once, with the keys

`MAINNET_GENESIS_TIME` (`DECISION #71`, ADR 0106) is set to the announced launch time, rounded to a UTC hour. It goes in one commit with the regenerated fund addresses and the newly mined genesis nonce, with the Python vectors regenerated, and the hash is published with the signed binaries. Until then the placeholder stays. The owner sets it at the key ceremony, before genesis.

## #72 — The finality state's clone and caches

1. **Now (node only):** both finality-state caches are bounded by size (validators plus stakes per state) instead of by count. An evicted state is rebuilt from the stored per-epoch state. Nothing committed changes. **Built 2026-11-05** (`crates/node/src/finality.rs`, `FfgCache`): each cache keeps at most 128 states and 1,000,000 entries (validators, stakes, Unbonding outputs, proven and burned keys), about 0.25 GB, so about 0.5 GB for the two; the newest state always stays. At 100,000 validators and stakes that is about 5 states per cache instead of 128.
2. **Before mainnet (consensus representation, nothing committed changes):** unchanged parts are shared between states: a chunked list for `validators` and **`imbl`'s persistent ordered map** for the sorted maps, not a map of our own. `imbl` is MPL-2.0. When it is added, `deny.toml` gets an explicit, single-crate exception with the reason: file-level copyleft, applied to `imbl`'s own files only, used unmodified, with no obligation on Keystead's code. Its encoding must stay byte-identical to today's, proved by tests against the current path, with an independent review. A mainnet launch gate.
   **Built 2026-11-06** (branch `work/imbl-sharing`):
   - **The change:** `validators` is `imbl::Vector` (a chunked RRB list), and `stakes`, `unbonding`, `proven`, `banned` and the key index are `imbl::OrdMap` / `OrdSet` (imbl 7.0.2). Five loops that used `retain` or `values_mut` now collect the keys that change and update only those, so the rest stays shared. Node and light keep their own types (`banned_keys_at` and the light client collect a `BTreeSet`).
   - **The proof:** two scenarios, recorded on the old `BTreeMap` and `Vec` code before the change (`tests/vectors/ffg_state_sharing.json`, 46 states, and `ffg_state_sharing_2.json`, 66), pin each state's bytes and commitment. The new code reproduces all of them, and planting a wrong `OrdSet::insert` check makes the test fail. Every consensus, wire, light, node and wallet-app-core test passes, with the node and light pentest features.
   - **Measured** (release, this PC): a clone at 100,000 validators and stakes takes about 140 ns, down from 27 ms; the encoded state is the same 26,800,208 bytes. A block still copies what it changes; each epoch's transition rewrites every validator's flags, so the validator list is shared within an epoch, not across one.
   - **Determinism:** imbl uses a random generator only in `Vector::sort` (seeded with 0), which nothing here calls, and random hashing only in its hash maps, which aren't used.
   - **Licence:** `deny.toml` names imbl in its own exception with the reason. MPL-2.0 also stays in the global allow list, which other crates need (owner, 2026-11-06: no narrowing).
   - **Independent review (report only):** no Critical, High or Medium findings, and no call that compiles but means something different. Its Lows: four untested paths (a stake unstaked before it activates, two stakes of one key exiting in different epochs, an Unbonding output spent while held, and evidence against a key with one outstanding), all added in the second scenario; `banned_keys_at` and the light client now rebuild a set rather than clone it (negligible; could return the shared set later).

## #73 — Finality's outside review, and the burn rule

**Option (b):**
- **A public request for comment now.** A draft is prepared for the owner to post under the project name.
- **A paid scoped review after launch, finished before finality first switches on** on mainnet (`ever_on`). It is trigger 1's finality step (ADR 0085), brought forward to that deadline.
- **A written acceptance of the risk**, a mainnet launch gate: `docs/launch/finality-risk-acceptance.md`. It names the emergency switch: a flag-day soft fork that makes finality evidence invalid.

**The burn rule, option (ii):** evidence burns nothing while `ever_on` is false, so no stake is lost to a signing bug before finality has ever protected anything. This is a consensus change. It is built on its own branch with:
- the spec change;
- tests, including the off-again periods after `ever_on` and the launch window of the finality spec's §9;
- an independent review;
- a testnet reset plan.

It is **not merged until the owner has seen it.**

**Built 2026-11-05, on the branch `consensus/burns-wait-for-ever-on` (not merged):**
- **The rule:** evidence is valid only once finality has switched on on the including chain, and only when both votes target `first_on − 1` or later (`FfgState::evidence_floor`). `first_on − 1` is the earliest epoch finality can ever count: the first transition after the switch-on at `first_on` reads `on` before the switch and looks back two epochs, which a test shows. After the switch-on, evidence burns in every later off period too.
- **The state:** `ever_on:u8` became `first_on`, encoded `0`, or `1 | epoch:u64`. A state where finality never switched on encodes byte for byte as before, so all three genesis hashes are unchanged.
- **Version bumps:** protocol 29, chain format 25 and light store format 13.
- **Plans and spec:** the testnet reset plan is `docs/plans/testnet-reset-burns-wait.md`; the spec, `finality.md`, is amended.
- **Testnet reset (owner, 2026-11-06):** testers' wallets set the old chain data aside by themselves, with no manual step (the plan's option (a); `TESTNET_RESET_FROM` in app-core).

**Independent review (report only): no Critical or High findings.**
- **Medium 1, for the owner to accept or not.** The rule goes beyond the literal "(ii)" in one case. Without the floor, a double vote from a signing bug before the switch-on would become burnable the moment finality switched on. That would defeat the decision's purpose, and the review agrees the floor is needed. The cost is narrow: during the launch window, a private branch whose finality switched on before the honest chain's can't have its early equivocations burned on the honest chain. §9's registry-sharing rule (F2) already doesn't count on burns there. The spec's §13 item 13 asks the outside reviewer. **Accepted (owner, 2026-11-06):** the floor stays at `first_on − 1`.
- **Medium 2, fixed.**
  - **The problem:** node policy still treated every staked key as burnable before the switch-on. Free double-signs could then be relayed as foreign votes and evidence: the spam that reviews M1 and H1 closed.
  - **The fix:** `burnable_keys` is empty while `first_on` is unset. Foreign votes, and the evidence `gather` relays, must be at or above the floor (`Chain::evidence_floor`).
  - **The cost:** before the switch-on, a wallet no longer hears of another device signing with its key through relayed votes. It still hears once finality is on, when a burn becomes possible.
  - **Tests (confirmed before merging, owner, 2026-11-06):** `evidence_before_finality_switches_on_is_dropped` (a peer's evidence) and `relayed_double_votes_before_finality_switches_on_are_refused` (two relayed votes for one target, each refused as a foreign vote, so no evidence forms). The second fails with the fix taken out.
- **Lows, fixed:**
  - round-trip and bad-flag tests for `first_on`;
  - a test that the evidence refused before the switch-on is otherwise valid;
  - a node test that a peer's evidence before the switch-on is dropped and never reaches a template;
  - the reset plan's step 0 (a `final_height` of 0 doesn't prove finality never switched on).
- **Lows, not done:** a test vector file for evidence at the boundaries, and a light-client test. The light client runs the same `apply_evidence`.
- **Re-check after the merge (separate review, 2026-11-06): Medium 2 closed on the relay paths; one new Medium, fixed.**
  - **The problem:** the node's evidence gatherer settled a key as soon as it held any piece for it, whether or not the floor counted that piece. A key's double vote before the switch-on, or below the floor, carried in a side block, then made the node skip that key (`holds`, `has`): its real double vote after the switch-on was never gathered, adopted or carried, so it escaped its burn.
  - **A first fix was too strict** (second separate review, Medium): forming evidence only at or above the floor threw away a double vote for `first_on − 1` signed during epoch `first_on − 1`, while the floor is still unset, though §8 counts it once finality switches on.
  - **The fix (node policy, not consensus):** every conflict is still kept, but only a piece that counts under the chain's floor now settles its key; a key whose piece doesn't count keeps having its votes held, and a piece that counts (found or relayed) replaces it. Pieces that don't count aren't offered to templates or relayed again. This also covers a reorganisation that moves the floor (that review's Low 1). Nothing committed changes.
  - **Tests** (`crates/node/src/evidence.rs`): `a_piece_below_the_floor_does_not_hide_later_evidence`, `a_double_vote_before_the_switch_on_counts_once_it_is_on` and `a_relayed_piece_that_counts_replaces_one_that_does_not`. All three fail on the original code; the second fails on the first fix too.
- **Third separate review (2026-11-06): one High and three Lows fixed; one Medium for the owner.**
  - **High, fixed:** before the switch-on no piece counts, so the key's first piece (an early double vote, free then) still blocked a later one, among them the double vote for `first_on − 1`, and the key escaped its burn. Now a piece that doesn't count is replaced by one whose earlier target is later (it counts under every floor the old one does). Test: `an_early_double_vote_does_not_shield_a_later_one`, which fails without it.
  - **Lows, fixed:** replacing a key's piece in a full store no longer evicts another key's (`replacing_a_piece_evicts_nothing`, fails without it); relayed evidence the floor doesn't count is dropped before the peer's budget and any copying; the gatherer tries every pair a vote makes rather than only the first.
  - **Medium, for the owner (pre-existing; part of Medium 2's fix):** a relayed single vote that doesn't fit the tip (another branch's) is refused while the floor is unset, so in epoch `first_on − 1` such a vote for `first_on − 1` isn't gathered, and a double vote made only of such relayed votes isn't caught. Votes carried in any block, on any recent branch, are still gathered, so a double vote that reaches a block is caught. Taking those votes before the switch-on would bring back the free double-sign relay Medium 2 closed. **Decided (owner, 2026-11-06): keep refusing them**; in the finality request for comment's scope.
- **Fourth separate review (2026-11-06): one Medium and two Lows fixed.**
  - **Medium, fixed:** with pieces that don't count now kept, a full store (64 pieces) still evicted by latest outer target, so about 64 burnable keys could push counting evidence out every epoch with surround votes reaching below the floor (free: they never burn). A full store now drops a piece that doesn't count first, then the earliest, and refuses a piece worth less than all it holds. Test: `a_full_store_keeps_pieces_that_count`, which fails both without the refusal and with the old choice of piece to drop.
  - **Lows, fixed:** among the pieces a vote makes, the one with the latest earlier target is kept (it survives a reorganisation that raises the floor best), and pieces are ranked before any is copied.
  - **Lows, left:** a key settled under one floor holds no new votes, so a reorganisation across the switch-on that raises the floor can lose a double vote signed meanwhile (narrow: before anything is final); the floor is read just before the gatherer's lock (harmless: every later use filters by the floor again).
- **Fifth separate review (2026-11-06): one Medium and two Lows fixed.**
  - **Medium, fixed:** the fourth review's "never drop a piece worth more" also protected dead pieces (keys already burned, kept for reorganisations, or keys only on another branch), so 64 of them, cheap to make from one side block, kept a large key's real evidence out of every node's store. A full store now ranks first by whether a piece burns any key with something to burn here, whether or not finality is on (`FfgState::staked_keys`, `Chain::staked_keys`: `burnable_keys` split in two, no rule changed), then by whether it counts, then by earlier target.
  - **Lows, fixed:** a piece worth only as much as all the store holds is refused, so equal pieces can't churn others out (an equal live piece burns its own maker, and a full store of them empties as they are carried and burned); a vote whose piece found no room is held where it can be (a surround's; not a double vote's second, see the sixth review).
  - **Low, not a change:** the cost per vote is bounded (pairs ranked by reference, at most 16 per key; the first in rank order that passes the shape check is copied).
- **Sixth separate review (2026-11-06): one Medium, left open for the testnet (owner, 2026-11-06, option D).**
  - **The attack:** the store holds 64 pieces in all, and a piece takes a place only from one worth strictly less (counting, naming a staked key, then earlier target). After finality switches on, an attacker with 64 keys, each with the 10 KSTD minimum stake (a pending stake or a not-yet-withdrawable Unbonding output is enough), relays each key's double vote for the current epoch `E` as off-tip single votes: every node's store fills with 64 pieces of the top worth for `E`. When a large key K then double-signs for `E`, its piece ties and is refused. K's second vote can't be held beside its first (one vote per target), isn't relayed (it wasn't kept), and a block's votes are gathered once, so nothing forms K's piece again, even after the fillers are carried (4 a block, about 16 blocks) and burned: K escapes its burn. The cost is at most 64 × 10 KSTD burned, and near nothing if the fillers' Unbonding outputs become withdrawable just after the pieces are placed, so that most die uncarried. Before the switch-on the same works against a double vote for `first_on − 1`, with fillers at that target whose coins are withdrawable by `first_on`.
  - **Why not fixed now:** a larger store (option C, `a982e63`) was built and reviewed; the seventh review found it trusted pieces no block here would take (one naming a key proven only on a side branch never burns its maker, so 4,096 such fillers cost only locked stake) and dropped displaced pieces, a High; and that trying 4,096 uncarriable pieces cost seconds per tip under the chain lock, a High. It was reverted (`ee16ab3`). On the testnet only founder and tester stakes exist, so the attack has no one to run it yet.
  - **The committed fix, C2 (owner, 2026-11-06): verified admission.** A piece enters the main store only after the check the next block would make (`apply_evidence` on a trial state, as relayed evidence already gets), so every piece there can be carried and burns its maker, and blocks never meet a piece they refuse. Then: a main store one piece per key with a high cap (4,096), spare pieces (64) that never displace main ones, a displaced or refused main piece kept waiting rather than dropped, a waiting piece replaced only by a better one, ranks kept in an index instead of rescanning, and no re-sorting on a chain error. Tests for each, and a clean separate review. **Deferred, not dropped:** built as a release during the testnet week, and it must land with a clean review before finality first switches on on mainnet (a mainnet launch gate, with the risk acceptance). In the finality request for comment's scope.

- **C2 built (2026-12-01, branch `gate/3.5-evidence-store`, not merged):**
  - Node policy only. Templates are still checked under the chain's lock by the unchanged `Chain::next_evidence`, so nothing here can affect block validity or on-chain burns.
  - Three separate review passes; the third was clean. Its three Lows were fixed after it and get their own pass before merging.
  - **Five departures from the text above, approved (owner, 2026-12-01):**
    1. Each place is ranked by the coins the piece burns of that key, then its earlier target.
    2. The waiting list is capped at 4,096 and drops its lowest piece when full. This is approved deliberately as the memory-DoS bound, and supersedes "a displaced or refused main piece kept waiting rather than dropped".
    3. A piece that can burn nothing any more stays dormant in its main place: not offered, and the first to give its place up.
    4. A piece refused on two tips isn't checked again until a reorganisation.
    5. The constants: 16 checks per tip, 16 template tries, 64 pieces rebroadcast.
  - **Before genesis:** an `evidence_store` fuzz campaign, and measuring `Chain::next_evidence` at 100,000 stakes.
  - The optional `finality.md` §8 paragraph is the owner's own commit.

## #74 — Relayed addresses: pass on by the sender's time

A relayed address is passed on when the time its sender gave (before the 2-hour penalty) is under 10 minutes old, as Bitcoin does. It ships with the next P2P change.

## #75 — The helper node's key file

It stays a plain file on test networks, documented as an exception: an always-on server can't type a password at each restart. Before any mainnet use:
- an encrypted key file (Argon2 and the `sealed` format, with the password from an environment variable or a prompt at start);
- signing a node record refuses a `reward_lock` equal to the node key's own lock.

A mainnet launch gate.
