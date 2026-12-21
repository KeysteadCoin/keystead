# Helper-node UI — design

Status: design draft (2026-11-26). Mocks beside this file: `helper-select-mock.html`
(select & delegate), `helper-create-mock.html` (create & run). Grounded in Code's
2026-11-26 delegation report, ADR 0105 / 0075, and `docs/spec/delegation.md`.

## What this is

Helper nodes (service-node mode) vote on blocks on behalf of stakers who delegate to
them, so a staker's stake keeps voting even when their wallet is closed. Two user flows:
**selecting/delegating to a helper** (every wallet user) and **creating/running one**
(operators). Delegation is permissionless; founder-run seed helpers are only the
bootstrap. Post-launch per ADR 0105; in progress on testnet.

## Build split

- **Selection & delegation — build now.** High value: opens "stake without staying
  online" to every wallet user. This is the Earn-screen picker + confirm + revoke +
  the M5 alert.
- **Create & run — designed, ready to pull forward.** Running a helper is CLI-only today
  (`kstd-node --service-node`); the in-wallet creation flow is drawn here so it's ready,
  but it stays the next step unless pulled into the current build.

## Owner decisions (2026-11-26)

- Register **both** seed helpers (founder-run label); recruit independent operators; the
  concentration cap guards against any one helper dominating.
- Commission **5% to owner address on testnet**; **reconsider 0% on founder-run helpers
  for mainnet**.
- Figures: **chain-verified only when judging other helpers**; self-reported figures
  (uptime, peer %) appear **only on your own helper's dashboard, clearly labelled**.
- Delegate/revoke confirm: **no password, like staking** (moves no coins; M5 alert backs it).
- **No registration fee.** The ≥100 KSTD self-stake is the Sybil gate; a fee can't be
  chain-enforced for node records (only an app convention) and adds nothing over the stake
  lock. (Corrected 2026-11-26 after the ADR 0116 review.)

## Screen 1 — Select & delegate (`helper-select-mock.html`)

- **Your stakes**: each stake shows its delegation state — "Not delegated · keep this
  wallet open to vote" vs "Delegated to X · votes while you're offline" — with Delegate /
  Revoke. The contrast is the pitch, shown at the decision point.
- **Helper picker**: a card per registered helper with **commission, votes carried this
  epoch (✓ verified), self-stake**, a **capacity-vs-cap bar** (amber "nearly full" near
  the concentration cap, steering delegation to spread out), a **status** badge
  (active/new/retiring/degraded), and a **founder-run** label (label only, never ranking —
  `service-nodes.md`). Figures are chain-verified only; no self-reported numbers here.
- **Confirm** (no password): the one-sentence summary — "Your coins stay in your wallet.
  Helper X signs this stake's block votes and keeps 5% of each vote's reward. Revoke any
  time; unstaking always ends it." Takes effect at the **next epoch boundary** (every
  1,440 blocks), then governs votes a period later — minutes to ~a day; the app shows the
  real wait per stake (not a fixed estimate).
- **M5 alert**: a notification if a delegation record names one of your stakes that this
  wallet didn't make; tells the user unstaking is the sure way out.

## Screen 2 — Create & run (`helper-create-mock.html`)

- **Always-on expectation up front**: a helper only earns while online; needs a machine
  that stays on and a self-stake ≥ 100 KSTD.
- **Register form**: name (public label only — "judged by performance, not name"),
  commission %, payout address, self-stake (≥ 100 KSTD), and **where it runs** — "On this
  computer" (keep the app open) vs "On a server" (`kstd-node --service-node`, for true
  24/7). Tunable dev-fund registration fee.
- **Running dashboard**: delegations received, votes carried this epoch, commission earned,
  capacity-vs-cap — all **✓ verified from chain** — plus uptime and "had a peer" marked
  **"reported by your node"** (self-reported, segregated from verified). Process-status
  line ("running on this computer · keep the app open"). Manage: change commission, retire.

### Screen 2 as built (owner, 2026-12-09)

Built on `feat/helper-create`, with its own review.

Changes from the mock above:
- **No fee.**
- **Commission:** the operator's own, 0–10%, empty by default.
- **Founder-run helpers:** 5% on mainnet, as a label only.
- **No chat-relay bundling.**

The rest:
- **Where the key lives:**
  - **On this computer:** in the wallet's encrypted database, never a file and never from the recovery phrase. Helper mode runs while the app is open and the wallet unlocked, and the tray says so.
  - **On a server:** a sealed key file (ADR 0109 #75) plus the setup steps.
- **Before registering:** if this computer isn't reachable from outside (`fix/peers`' check), the screen says so.
- **Mainnet:** waits for delegation to open and says when.

## Open items

- **Key-handling review: PASSED** (ADR 0116, 2026-11-26) — no critical/high; delegation
  sig domain-separated from payments and block votes, only makeable with the stake's own
  key, nothing secret reaches the UI. Mediums/lows fixed.
- The cap shown in-app is an **estimate**; consensus checks the exact cap when the record
  is mined.
- Whether to pull Screen 2 (create & run) into the current build, or keep it as the
  fast-follow after Screen 1 ships.
- **Chat-relay bundling** — default helper nodes to also run `--relay` (incentivized chat
  relays); proposed, owner decision pending (and confirm intent vs ADR 0038/0105).
- Service-key-file encryption = mainnet gate (ADR 0109 #75): built in the
  node and `kstd-keytool` (`new-node-key`, `encrypt-node-key`; password from
  `KSTD_SERVICE_KEY_PASSWORD` or a prompt; mainnet refuses a plain file). Operator
  steps: `docs/testnet/helper-nodes.md`.
