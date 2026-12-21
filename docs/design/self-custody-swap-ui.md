# Self-custody swap UI — 0.1.8 design

Status: design draft (2026-11-25). Owner-approved direction. The visual mocks live beside
this file: `selfcustody-swap-offers-mock.html`, `selfcustody-swap-review-mock.html`,
`selfcustody-swap-mock.html` (progress). Grounded in the real backend (`crates/swap`,
`apps/wallet/app-core/src/swaps.rs`).

## What this is

The trustless, self-custody side of Swap: two people swap **KSTD ↔ BTC/LTC** directly,
coin-for-coin, with no custodian. It's the 🔒 Self-custody method in the Swap screen,
beside the ⚠ Custodial market swap. Gated on the hash-lock height (`Status.swaps_live`);
live on test networks.

## Scope decisions (owner, 2026-11-25)

- **Coins: KSTD ↔ BTC and KSTD ↔ LTC.** Both fit the existing HTLC engine (same lock
  script model). **XMR is deferred** — Monero has no scripting, so a trustless XMR swap
  needs a different protocol (adaptor signatures), a separate major effort. XMR goes
  through the custodial market later, not this path. The coin picker does not show XMR.
- **An open offer channel**, not a private order book. Anyone can post; anyone can accept
  with one button, which hands off to the Swap screen to review and complete.
- **Anti-spam on posting:** (1) **one live offer per wallet** at a time — the structural
  defense: a spammer can never have more than one offer live, at any price, so the board
  can't be flooded; (2) an offer stays active **1 week maximum**; (3) posting **costs a
  small KSTD fee to the dev fund** — **0.01 KSTD, a tunable consensus/config parameter,
  NOT a hardcoded constant**, so it can be lowered if the price rises (a flat KSTD amount
  is wrong at both ends of the price curve — ~$0 at launch, too dear if the coin moons —
  so the fee is a minor speed bump, not the defense; one-offer-per-wallet is).
- Maker and taker both supported. Marketplace matchmaking beyond the open channel, and
  chat-integrated negotiation, are later stages.

## The protocol (from `crates/swap/src/lib.rs`) — what the UI must respect

Classic HTLC atomic swap. Two locks: the **maker** (posted the offer, holds the secret)
locks first on the chain of what they give; the **taker** locks second on the other chain.
The maker claims the second lock (revealing the secret); the taker claims the first with
the revealed secret. Exhaustive refund/timeout paths. The pure state machine returns one
`Action` at a time and the wallet executes it.

Outcomes (`SwapItem.state`): `open`, `swapped`, `refunded`, `nothing_locked`, `lost`.

**The one rule the UI exists to protect:** `Lost` (your coin went across and you didn't
collect theirs) is reachable **only if the app is closed past your deadline**. So
"keep Keystead open" is the single most important element in every swap screen, and the
offer board must hide/disable offers whose maker is offline.

## Backend already gives the UI (present, don't re-derive)

- `SwapItem { counter, role, give/give_amount, get/get_amount, state, status, deadline,
  act_by, restored, problem, created }` — `status` and `deadline` are pre-formatted plain
  English ("Keep Keystead open until about 9:40 pm tomorrow (in 26 hours)"). The UI shows
  these verbatim.
- `swaps()` → list; `swap_detail(counter)` → one; `swaps_due()`; `SwapHold {open, until}`
  for the tray + quit-warning; `SwapKeys`/`SwapTerms` for agreeing terms;
  `MAX_OPEN_SWAPS = 3`.

## Screens

1. **Self-custody method panel** (replaces today's placeholder when `swaps_live`):
   "Post an offer" + "Browse offers" + the user's own swaps list (open and past) from
   `swaps()`. Shows the keep-open hold from `SwapHold` when any swap is open.
2. **Swap offers channel** (`selfcustody-swap-offers-mock.html`): open public board.
   Direction toggle (selling / buying KSTD), pay-in filter (BTC/LTC). Each offer reads
   from the accepter's view ("Get 100 KSTD / You pay 0.00214 BTC"), with rate, expiry,
   maker key, and an **online/offline dot** — Accept is disabled for offline makers.
   One-button **Accept** → screen 4.
3. **Post an offer** (same mock): sell/buy KSTD, give/want amounts (sets the rate),
   expiry (≤ 1 week), the **0.01 KSTD (tunable) dev-fund fee**, and the one-offer-per-wallet rule.
   Posting publishes a signed offer to the channel; it locks nothing.
4. **Review and start** (`selfcustody-swap-review-mock.html`): the commit moment. Shows
   the agreed terms, both refund deadlines, the self-custody + auto-refund guarantee, the
   keep-open requirement, and "what happens next." For a board accept it's pre-filled
   from the offer (no copy-paste). Confirm → the wallet runs the swap. The maker side is
   a matching "someone accepted — lock your KSTD" confirm.
5. **Swap progress** (`selfcustody-swap-mock.html`): the 4-step ladder (Terms agreed →
   You locked → They locked → Swapped, reordered by role), the backend `status` line, the
   loud keep-open banner with the `deadline`, the ever-present refund reassurance, explorer
   links, and honest terminal states — including `Lost` shown plainly as "needs attention"
   with next steps, tied back to the open-app reminder.

## Backend work this implies (not just UI — confirm with build)

- **`Asset::Ltc`** in the swap engine: LTC lock/claim/refund, reusing the state machine
  (low risk; `ltc.rs` exists).
- **The offer channel**: a signed offer message on the relay/chat layer carrying
  {maker swap key, terms, expiry ≤ 1 week}, with publish / subscribe / list, and
  accept → `start_swap`. Enforce one-live-offer-per-wallet (the primary defense) and the
  dev-fund posting fee — a small KSTD payment to the dev-fund address on post, the amount
  a **tunable parameter (default 0.01 KSTD), not a hardcoded constant**.
- **Presence**: makers heartbeat to the channel so the board can show online/offline and
  disable accepts on offline makers.
- **Quit-warning + tray**: wire `SwapHold` so quitting with an open swap warns and offers
  "keep running in the tray."

## Open items

- Posting fee: default 0.01 KSTD, tunable parameter (owner can set/lower). One-offer-per-wallet is the primary anti-spam defense; the fee is secondary.
- Whether the maker auto-locks on accept or confirms first (mock assumes a confirm).
- Offer-channel moderation beyond expiry/fee/one-per-wallet (likely unnecessary given
  those three, but revisit if abused).
- Self-custody swaps touch keys and funds on two chains: this needs its own security
  review before mainnet (`engineering-rules.md`, Review), like C1/C2.
