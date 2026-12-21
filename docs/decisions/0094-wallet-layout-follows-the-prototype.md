# 0094 — The wallet's layout follows the prototype; default chat relays

Date: 2026-10-27 · Status: **decided** (owner, 2026-10-27: "Go ahead with the UI plan, starting with the layout and Home; UI only, all existing tests keep passing", with the relay rules below).

## Why

The built wallet had drifted from `docs/design/wallet-prototype.dc.html` and from `wallet-safety.md` Part 5, which describe the same layout: each feature was built as its own tab and tested, but the prototype's overall shape and look were never carried over. The result showed more than Simple mode needs: 7–8 tabs and 4 header controls, the spendable amount three times on Home, no Stake or Mine buttons there, and a different look.

## Decision

1. **The layout follows the prototype**, in UI-only steps:
   1. **Shell and Home (built 2026-10-27):**
      - **Sidebar:** Home, Send and receive, Earn, Mine, Trade (coming soon), Chat; then Bitcoin once turned on (a test network only, ADR 0090) and Node in Advanced mode (ADR 0032). At its foot: Notifications, Settings, the Advanced switch, the always-visible figures (`docs/design/ux-guide.md` §3), and Lock.
      - **Send and receive** is one page with two tabs, Send and Receive, one at a time (changed in step 2 to follow `docs/design/ux-guide.md` §4; step 1 had them side by side).
      - **History** is Home's Activity, with its filters and scheduled payments.
      - **Home:**
        - the spendable headline;
        - the two money lines, each keeping spendable and not-yet apart;
        - the five buttons;
        - Staking, Mining and Pools cards;
        - the coin list;
        - Activity;
        - the never-asks note.
      - **Look:** the prototype's palette (light, dark and high contrast) and its borderless rounded cards.
   2. **Less clutter (built 2026-10-28, with `docs/design/ux-guide.md`):**
      - one price note, beside the always-visible figures, in place of "price not available yet" under every amount; amounts get their fiat value again once a price source exists;
      - status warnings in one line with "More"; alerts (a deep split, another version's final history, offline too long) stay whole, because they tell the user what not to do;
      - Receive in the prototype's order: the QR code, then the address and Copy; "Ask for an amount and add a note" as a checkbox-button, and "Sign or verify a message" a small button at the foot, both closed until opened;
      - Earn, Mine, Chat, Bitcoin, Node, Settings and Notifications in the same page column as Home, forms about 660 px wide;
      - the sidebar's figures, Notifications, Settings, the mode switch and Lock pinned to its foot, so they are always on screen; only the sections above them scroll on a short window;
      - Settings cards in the guide's order.
   3. **The prototype's typeface (built 2026-10-28):** DM Sans (variable) and DM Mono 400/500, bundled with the app from the Fontsource packages (`@fontsource-variable/dm-sans` and `@fontsource/dm-mono` 5.3.0, pinned). Vite emits them as the app's own files, never as `data:` URLs, which the app's CSP refuses; nothing is fetched at runtime. Both are under the SIL Open Font License 1.1; the licence texts ship in the app as `licenses/DM-Sans-OFL.txt` and `licenses/DM-Mono-OFL.txt` (`apps/wallet/public/licenses`).
      Then, to the guide (2026-10-28): its type scale (body 16 px, Large 18, Larger 20, the prototype's x1.12 and x1.25, down from 18/21/24; titles 30 and 20 px; nothing below 13 px; the Home headline the largest number, a confirm's amount 46 px); status warnings one at a time, the rest one click away, alerts always whole; and the Send review in the guide's pattern for irreversible actions (the amount, one sentence, To / Network fee / Total / Arrives rows, the warnings, "Send 1.5 KSTD", "Go back and change", and "Once a send goes out, it can't be undone."). The final approval stays in the app's own window (pentest F-17), not a password field on the page as the prototype draws it.
   4. **Simple mode hides the technical parts (built 2026-10-28):**
      - finality signing as one status line ("Finality signing: on."), its controls in Advanced; a stop because the staking key signed on another computer still shows in full, as an alert, since it risks a burn;
      - connection settings in Advanced (item 4 below);
      - chat's relays as below.
   5. **Bitcoin becomes a coin choice in Send and receive (built 2026-10-28):** KSTD and BTC chips above both tabs while Bitcoin is on; BTC's send form says how much can be sent. Bitcoin leaves the sidebar; its own page (balance, waiting payments, history and Speed up) opens from its line on Home, with Send bitcoin and Receive bitcoin buttons that open Send and receive with BTC chosen.
   6. **Earn** shows the prototype's four figures first: Staked, Available to stake, Current rate, Earned so far. Naming stakes, helper nodes and the pools link wait for what they need (stake labels, service nodes, the market).
   7. **Theme (built 2026-10-28):** Settings, Display, offers Same as this computer (the default, as before), Light or Dark; saved with the other display preferences (`Preferences::theme`, defaulting to System for files saved before it). Primary buttons stay deep green with white text in dark mode too, as the guide's palette has them.
2. **Rules still come from the design docs and ADRs.** Where the prototype disagrees with one, the rule wins. Two such cases in this step:
   - The headline is what can be spent now, not the prototype's "Everything you own" (`docs/design/ux-guide.md` §1 rule 5).
   - The wallet line never shows one blended total: the first version did, and the existing test caught it.
3. **Default chat relays:**
   - **Testnet:** the two seed servers (ADR 0083 addendum) are the default relays, labelled as run by the Keystead project.
   - **Mainnet:** the defaults come from at least two different operators, never more than one per operator. Community relays are added as they appear.
   - **Simple mode** shows one line: "Messages go through N relays", with N the actual count. The settings are in Advanced.
   - **Built 2026-10-28:** a chat with no relays yet starts on the network's defaults when it opens (`app-core` `chat::default_relays`: testnet's two seed servers, which run the relay on their node port; none on regtest; none on mainnet until two operators' relays exist). A relay the user chose is never replaced. `chat_status` names the project's relays, and the app labels them "Run by the Keystead project". Simple mode shows the one line on Chat and in Settings; with no relays at all (regtest) the boxes still show, as there is nowhere else to set them.

4. **Simple and Advanced (owner, 2026-10-28; `docs/design/ux-guide.md` §3, §6):**
   - **Spend** is hidden in Simple mode and shown in Advanced, after Send and receive, marked Coming soon, until it works; then it moves to Simple mode. Its screen is a preview: what it will do and what it waits for (a gift-card partner, and the market for swapping KSTD first; Part 4 of the owner's markets notes of 2026-10-24), with nothing that pretends to buy.
   - **Trade** stays in Simple mode, marked Coming soon, since Home's Trade button points to it.
   - **Connection settings** are Advanced mode's. Simple mode keeps one status line in Settings ("Connected to 8 nodes · up to date") and the offline banner's **Try again**. Try again (`AppCore::try_again`) dials the nodes in Settings now, and for the built-in node the network's seed nodes too; light mode re-reads its node list. It dials at most once in 10 seconds, however often the page asks, and the background rounds go on as before.

## Consequences

- No wallet-core, app-core or Tauri command changed in step 1. Step 2's only Rust change is the default relays above (app-core), with a test. Step 3 adds one command, `try_again`, with a test of its 10-second limit.
- Three Settings tests switch Advanced mode on before using the connection choices, which Simple mode no longer shows.
- The UI tests' navigation clicks now go through the sidebar (`openSection`). No assertion was removed or loosened; the strip test now visits every Simple section.
- Step 2 changed a few tests' steps, never their checks: they open the Receive tab, and "Ask for an amount" or "Sign or verify a message", before using them. Two checks of the per-amount "price not available yet" now check the one note instead, as this step intends.
- Fixes found on the way:
  - Home's figures refresh as soon as Settings or notifications closes. Before, the wallet page was rebuilt on return, so the refresh came for free.
  - Light mode never asks the miner for its status.
  - Step 2: Advanced mode's fee choices drew each radio button full width, squeezing its words into a narrow column.
