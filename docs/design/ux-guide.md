# Keystead wallet: UX guide

> How the desktop wallet should look, read and behave, so the built app matches the design. Written by the owner, 2026-10-28.
> **Source of truth for layout and look:** `docs/design/wallet-prototype.dc.html` (open it in a browser; it's clickable). **Source of truth for rules:** this guide's rules, `docs/design/engineering-rules.md`, the ADRs and `docs/design/wallet-safety.md`. Where the prototype and a rule disagree, the rule wins (ADR 0094), and you note the difference for the owner. Don't silently pick one.
> UI work only. Nothing here changes wallet-core, consensus or security logic. If a screen seems to need that, stop and ask.

---

## 1. The feel, in seven rules

1. **One job per screen.** A screen answers one question ("Send money", "Receive", "Stake"). If it needs two, use tabs, with one showing at a time, never two crowded columns.
2. **Three steps or fewer** from Home for every core task: send, receive, stake, start mining, buy, sell. Count clicks while you build.
3. **Plain words, always.** No jargon in Simple mode (glossary in §7). Every confirm screen says exactly what happens, in one sentence.
4. **Calm by default.** Show the answer first and the detail on request. A warning is one line with "More", not a paragraph. Nothing flashes or nags.
5. **Never mix money that can't be spent with money that can.** Spendable is the headline; "Not spendable yet" is always separate, with a reason and a time.
6. **A mode changes what's shown, never what's allowed.** Simple and Advanced use the same wallet-core and the same safety rules.
7. **Never call money "Confirmed" while it can't be spent yet, or while its block could still be cancelled.** The headline balance is what can be spent now; a maturing reward or unlocking stake says "Not spendable yet" with its reason and time, never "Confirmed" alone. Money in a block the stakers may have cancelled carries the "Possibly cancelled" badge instead (ADR 0034).

## 2. The look

**Colours** (CSS custom properties on the app root; copy the values from the prototype's `.kw`, `.kw.dark` and `.kw.hc` classes; never hard-code a hex in a component):

| Token | Light | Dark | Use |
|---|---|---|---|
| `--bg` | `#F3F2EE` | `#111412` | Page background (warm off-white) |
| `--side` | `#E9E7E0` | `#181C19` | Sidebar |
| `--surface` | `#FFFFFF` | `#1E2320` | Cards |
| `--soft` | `#F3F2EE` | `#272D29` | Inset areas, tab tracks, notes |
| `--text` / `--text2` / `--muted` | `#1B1F1C` / `#2E3531` / `#4A514D` | `#F4F3EF` / `#E4E2DC` / `#C3C8C3` | Body, secondary, labels |
| `--pos` / `--posbg` | `#1F5F4A` / `#DCEBE4` | `#82DBB0` / `#1E3A2F` | Good news, locked, done |
| `--neg` | `#8A2E1F` | `#FFA08B` | Danger, irreversible, errors |
| `--warnbg` / `--warnfg` | `#FBF1E2` / `#5C3407` | `#3A2B15` / `#F7E0BD` | Warnings, "Coming soon" |
| Accent (buttons) | `#1F5F4A` (deep green) | same | Primary buttons only |

Coin chips have their own pairs (`--kstd-bg/fg`, `--btc-bg/fg` and so on). **The KSTD coin image** (`docs/brand/`, `KstdCoin` in `components.tsx`) is Keystead's logo: beside the name at the top of the sidebar and in the setup and unlock header, large (120 px) above the greeting on the welcome and unlock screens, and KSTD's icon among coins (Home's coin list, and coin lists to come); other coins keep their letter discs. Never show the coin smaller than 32 px: below that, use the key mark (favicons, tray, small app icons). High contrast (`.kw.hc`) darkens muted text and borders: support all three themes on every screen.

**Type:** DM Sans for text, DM Mono for addresses, amounts in tables, ids and codes. **Bundle both fonts with the app** (no Google Fonts request at runtime: the wallet must work offline and send nothing home). One exception, also bundled: the Games screen's Keybound card sets its title in the game's own face, IM Fell English SC (`@fontsource/im-fell-english-sc`, pinned; SIL OFL 1.1, licence text in `apps/wallet/public/licenses/IM-Fell-English-SC-OFL.txt`).

| Role | Size / weight |
|---|---|
| Screen title (h1) | 30 px / 700 |
| Card title (h2) | 20 px / 700 |
| Body | 18 px, big text by default (a Simple-mode rule); secondary about 17 px |
| Small print | never below 14 px |
| Big amount on a confirm | 46 px / 700 |
| Home headline balance | the largest number in the app |

Text size Large and Larger (Settings, Display) scale everything above, layout included: about ×1.17 and ×1.33 (21 and 24 px body). The prototype draws at 16 px; the app is larger by design (owner, 2026-10-28).

**Shapes and space:**
- Cards are borderless and rounded (14–16 px radius) on `--bg`.
- Inputs and buttons have a 10–12 px radius; pills and chips 999 px.
- Space groups with gap, not margins: 12–20 px between cards, 14–16 px inside them.
- Content max width is about 1,040 px, with forms about 660 px.

**Controls:** every clickable thing is at least 44 px tall, with `font-family: inherit`. Use the primary button (accent fill, white text) once per screen at most, for the main action. Secondary buttons are surface-coloured with a thin border. Option choices are chips (selected = dark fill). Yes/no options use the checkbox-button pattern from the prototype (a 24 px box plus a label, the whole row clickable).

## 3. The shell

**Left sidebar** (fixed), top to bottom:
1. Logo and wallet name.
2. **Main:** Home · Send and receive · Earn · Mine · Trade · Chat. Trade stays in Simple mode, marked "Coming soon", because Home's Trade button points to it.
3. **Advanced mode adds:** Spend (after Send and receive, Coming soon until it works), Pools, Node, Explorer, and the "Coming soon" group: Predict, Meme Markets, KeyPay, Games. Spend moves into Simple mode once it works. Each has a small amber "Coming soon" pill and opens an honest preview screen: what it will do and when, with nothing pretending to work.
4. A coin appears in the sidebar or coin lists only when it's turned on (Bitcoin only when enabled).
5. **Bottom (always visible, a project rule):** balance, staking status and current APR, sync status, liquidity pool totals. Below them: Notifications, Settings, the Simple/Advanced switch, and Lock.

**Main area:** the screen title, then the screen. Status banners (offline, sync stalled, offline too long) sit above the title, one at a time, short, with one action ("Try again").

## 4. Screens

### Home
In this order:
1. **The spendable balance** as the headline, with fiat beside it (or one "Price not available yet" note for the whole screen, not one under every amount).
2. **Two money lines:** "In your wallet" (spendable, plus "Not spendable yet" shown separately with its reason and time) and "In the Keystead market and pools" ("Not open yet" until it is).
3. **Five big buttons:** Send · Receive · Trade · Stake · Mine. Trade shows "Coming soon" until the market opens.
4. **Cards:** Staking (status, APR, "Keep the app open to earn") · Mining (on/off, one Start/Stop) · Pools.
5. **Your coins** (one row per enabled coin, spendable amounts only). Graduated meme tokens go under their own "Meme tokens" heading.
6. **Activity:** recent items with the History filters (Money in, Money out, Mining rewards, Staking moves and rewards), each opening Details.
7. A small footer line: "Keystead will never ask for your recovery phrase."

### Send and receive
**Two tabs, Send | Receive, one at a time.** Home's Send and Receive buttons open the matching tab, and payment links open Send.
- **Send:** "Which coin are you sending?" (chips) → "Who are you paying?" (address book, or "+ Someone new" with QR scan and paste) → Amount (fiat, what you have, the daily limit left) → optional message → **Review send** (primary).
- **Review screen** (the pattern for every irreversible action): "Check before you send", the amount at 46 px, fiat, one plain sentence, To / Fee / Total / Arrives rows, first-send and scam warnings, the safety wait if it applies, the password, a large Confirm, "Go back and change", and "Once a send goes out, it can't be undone."
- **Receive:** coin chips → large QR → address (mono, first and last characters easy to compare) → Copy. "Ask for an amount and add a note" as a checkbox-button. **"Manage my addresses"** and **"Sign or verify a message"** are small buttons at the bottom, closed by default.

### Spend (Advanced only while Coming soon)
Pick a store → amount and coin → confirm → code shown and kept in Activity. "Keystead never holds your money."

### Earn
"Earn by staking": the current APR and what it means in one line → "How much do you want to stake?" → "Name your stake" (optional) → Review → done. Then Your stakes (each with status: counting from / unstaking until). Delegation and service nodes are in Advanced only.

### Mine
Simple: **one Start/Stop button** with sensible defaults; it shows "CPU mining · GPU mining", today's rewards, and that it pauses on battery or heat. It never auto-starts or runs hidden. Advanced: lane switches (CPU, GPU, both), intensity, threads, pool URL, worker name, and live stats.

### Trade
Two lanes (ADR 0088): **"Swap from my wallet"** (atomic swaps: offers, then a swap screen that shows the deadline in plain words, "Keep Keystead open until about 9:40 PM") and **"Keystead market"** (Coming soon until it opens; deposit caps shown).

### Chat
A conversation list and a thread. Requests for money open the normal send review. Simple mode shows one line, "Messages go through 3 relays"; relay settings are in Advanced.

### Settings
Grouped cards, in the prototype's order (what protects the money first, how it looks last): Security (password, recovery-words check-up, lock) · Family and recovery · Spending safety (daily limit and large-send amount; loosening waits 24 hours and says so) · Privacy and connection (Simple: one status line; Advanced: nodes, light mode, price feed) · Display (mode, text size, high contrast, theme) · Notifications · Chat · Updates · Your keys (Advanced). Each setting is a row: its name and one line on the left, its control on the right (a switch, pills, or a button). Taxes and reports opens from Home's Activity.

### First run
Welcome → Choose a password → Write down your recovery phrase ("This is the only way to get your money back if this computer breaks.") → typed check of the words → A few choices (text size, high contrast). **No receiving until the words are confirmed.**

## 5. Patterns

| Pattern | Rule |
|---|---|
| Amounts | Coin amount plus fiat. Spendable and not-spendable are never summed into one figure. Use one "price not available" note per screen. |
| Addresses | DM Mono, with a checksum-verified preview. Show the first and last characters. Warn on a first send to a new address. |
| Warnings | One line, amber, with "More" to expand. Red only for danger or irreversibility ("Creator can sell any time", "can't be undone"). |
| Errors | Say what's wrong and what to do, next to the field: "You only have 12.5 KSTD." |
| Waiting states | Say how long, in plain time: "Confirming, about a minute", "Final in about 8 minutes". |
| Empty states | One line plus the action: "No stakes yet. Stake KSTD". |
| Coming soon | An amber pill in the sidebar; the screen says what it will do and when (a condition, e.g. "Opens at block 20,160"), never a fake working UI. |
| Long forms | Steps with a step indicator ("1 · About it · 2 · … · 3 · Review"), Back and Next, and Review last. |
| Advanced-only detail | Hidden in Simple mode, never disabled-and-visible. |

## 6. Simple vs Advanced

| Simple mode shows | Advanced mode adds |
|---|---|
| Spendable balance, fiat, the five actions | Fee control, coin control, raw transaction view and export, RPC console |
| One Start/Stop for mining | Lanes, threads, intensity, pool URL, worker |
| Staking with defaults | Delegation, service nodes, staking breakdown |
| "Finality signing: on/off" as one status line | Its controls and doppelganger details |
| "Messages go through 3 relays" | Relay choices |
| Connection works by itself. Settings shows one status line ("Connected to 8 nodes · up to date"), and the offline banner keeps "Try again" | Nodes, light mode, peers, sync details, logs, Node tab, Explorer, Pools, the price-feed switch |
| Coming soon features hidden | The Coming soon group as previews |

## 7. Words

| Don't say (Simple mode) | Say |
|---|---|
| UTXO, inputs, outputs | coins, money |
| Hashrate | mining speed |
| Nonce, block template | (nothing; hide it) |
| Mempool | "waiting to be confirmed" |
| Finalized / finality checkpoint | "final" ("can't be reversed") |
| Stake ticket, validator | "your stake" |
| Slashing / burn | "lose the stake" (explain once, plainly) |
| Seed / mnemonic | "recovery phrase" or "recovery words" |
| Gas, fee rate | "network fee" |
| Transaction ID | "payment ID" (Advanced shows txid) |

Tone: friendly, short and specific. Talk about the user's money ("your money is safe; it lives on the blockchain, not in this app"), never about the software's internals. Avoid exclamation marks, emoji and blame.

## 8. Accessibility

- Real `<button>`, `<a>`, `<input>` and `<label>` elements. Nothing clickable is a bare div.
- Everything is keyboard reachable, with a visible focus ring.
- Contrast is at least 4.5:1 for text in all three themes. Never rely on colour alone (add a word or icon).
- Support text size "Larger" with nothing cut off: layouts wrap, they don't clip.
- Icon-only buttons have `aria-label`. Tabs use `role="tablist"` / `role="tab"` / `aria-selected`.

## 9. How to build each screen (checklist)

1. Open the screen in the prototype and click through it.
2. Read the rules that apply (this guide's UX rules, the screen's ADR, `wallet-safety.md`).
3. Build it to match: structure, order, words, sizes, colours. **Copy the prototype's wording** unless a rule says otherwise.
4. Count clicks for core tasks (3 or fewer from Home).
5. Check Simple and Advanced, light/dark/high contrast, and text size Larger.
6. Keep every existing UI test passing. Add a smoke test for each new Simple-mode flow, and don't loosen a check to make a test pass.
7. Run `pnpm tauri dev` and **look at it**. Tests don't show the look.
8. Report what differs from the prototype and why, as a short list for the owner.

**Don't:**
- add screens, settings or wording the prototype and rules don't call for;
- show a feature as working before it is;
- put security or signing logic in the UI (everything sensitive stays in Rust);
- use the system font, blue accents or bordered card grids.
