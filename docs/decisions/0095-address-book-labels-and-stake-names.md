# 0095 — Address book, address labels and stake names

Date: 2026-10-28 · Status: **decided** (owner, 2026-10-28: "Do build the address book in Send (with its addresses included in the look-alike check), 'Manage my addresses' with labels in Receive, and naming stakes. Labels and names are local only, with no new key handling.")

## Why

`docs/design/ux-guide.md` §4 and the prototype have Send start from "Who are you paying?" (an address book), Receive offer "Manage my addresses", and Earn ask "Name your stake". The wallet had none of them.

## Decision

1. **Local only.** Names and labels live in three tables of `wallet.db` on this computer: `address_book` (address → name), `address_labels` (own address → label) and `stake_names` (staking transaction → name). They are never sent anywhere, never on-chain, and not in the chat backup. `wallet.db` is not encrypted, as for history; they are display text, trusted for nothing.
2. **They survive.** The tables are outside the lists that drop or clear tables on a schema change or a reset test network, like `meta` and the finality signing record.
3. **Plain text, one line.** Every name passes `clean_label`: whitespace becomes a space, hidden and control characters (bidi overrides, zero-width) go (`display_safe`), at most 40 characters, refused rather than cut. The address book holds at most 1,000 people.
4. **Address book (Send).** Chips under "Who are you paying?" fill in the address; "Save to address book" appears under a valid address not in it; "Edit address book" removes people. An address must be this network's. Its addresses join the **look-alike check** (wallet-safety.md Part 2) in `wallet-core`, beside the wallet's own and those it has paid, so the app's own approval window warns too. The review's To row shows the name above the address; the approval window still shows only the address and amount, so a name typed into the page can't change what is approved.
5. **Manage my addresses (Receive).** Lists the receive addresses handed out (used, labelled, or the one shown now), newest first, each re-derived from the keys before it is shown as ours (`wallet.db` is not encrypted). "New address" gives the next receive address never shown, never Receive's current one, which may already have been given to someone; it is refused while 10 handed-out addresses are unpaid (`MAX_OPEN_REQUESTS`), so a restore from the recovery words still finds every payment (the unpaid run stays under the 20-address lookahead), and refused while an inheritance plan is on (payments then all go to the plan's address, ADR 0051). No key is made beyond the addresses the wallet already derives; showing a QR code is refused for any address that isn't ours.
6. **Stake names (Earn).** "Name your stake (optional)" in the stake form; the name is saved with the staking transaction once it is confirmed, so it shows before and after the stake is in a block. Each listed stake can be named or renamed.

## Consequences

- `wallet-core`: `wallet/labels.rs`, three `CREATE TABLE IF NOT EXISTS`, four plain-words errors, `known_locks` (the look-alike list) and `open_request_addresses` shared by chat requests and new labelled addresses. No schema version change.
- `app-core` and the shell: eight commands (`address_book`, `save_contact`, `remove_contact`, `own_addresses`, `new_address`, `own_address_info`, `set_address_label`, `set_stake_name`); `SendPreview.to_name`, `StakeItem.name`.
- Tests: wallet-core (cleaning, the book and its limit, the look-alike list, labelled addresses and their cap, stake names), app-core (the commands, and refusing another's address), and four UI tests.
- **Separate review (2026-10-28), all fixed with tests:** a new labelled address now needs the recovery phrase confirmed, like every other receive address; a chat request past the cap never reuses a labelled address (it was made for someone in particular), and is refused if every open one is labelled; an address is handed out and labelled in one transaction; a damaged database that holds no unused address says so plainly; and names read back from `wallet.db` are made safe and cut to 40 characters again, as an edited file could hold anything. Held as built: a contact never counts as "paid before", so the first-send warning and the 24-hour wait still apply to people in the address book.
