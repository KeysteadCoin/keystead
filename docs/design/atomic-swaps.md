# Atomic swaps: the "Swap from my wallet" lane

Status: **design, 2026-10-26; the wallet side built (ADR 0090 "Built"): records, the watcher, restore, the tray. Offers and negotiation over chat are not built yet: `start_swap` takes terms already agreed.** Decided in ADR 0088 (the lane, the KSTD hash lock, BDK, offers between users) and ADR 0089 (BTC first, no direct XMR swaps for now, short windows plus reputation, signet, the offer board on the relays). Consensus side: `consensus.md` §3.7. Bitcoin side: `docs/design/btc-wallet.md` (being written).

## 1. What the user sees

Trade → **Swap from my wallet** → pick an offer (or post one) → confirm. Then a progress screen with plain steps:

1. "Locking your KSTD" / "Waiting for the other person to lock their BTC"
2. "Their BTC is locked. Collecting it…"
3. "Done. You received 0.0123 BTC."

Said once, plainly, before the first swap:
- A swap takes **about 1–2 hours** with BTC, because both chains must confirm.
- **Keep Keystead open, or open it again within 12 hours,** until the swap says Done. If you don't, you can lose the coins you locked. (The app also notifies on the device.)
- If the other person disappears, **your coins come back automatically** after the timeout (up to a day), less network fees. Nobody, including Keystead, can take them.

Never shown as "Confirmed" or "Final" until the coins received are final on their chain.

## 2. Roles

- **Maker:** posted the offer. Makes the secret, locks first, and claims first.
- **Taker:** took the offer. Locks second, claims last using the secret the maker revealed.

The side that locks first must have the longer timeout, so the maker's lock outlasts the taker's by a margin (§4).

## 3. The steps (maker sells KSTD for the taker's BTC)

| # | Who | What | Checks before going on |
|---|---|---|---|
| 1 | Taker | Takes the offer; sends a KSTD claim key and a BTC refund key | Offer not expired; amounts and price as shown |
| 2 | Maker | Makes a 32-byte secret `s`, `H = SHA256(s)`; sends `H`, a KSTD refund key, a BTC claim key | Keys valid |
| 3 | Maker | Pays KSTD to `HashLock { H, claim: taker, refund: maker, refund_after: T_kstd }` | — |
| 4 | Taker | Waits until that KSTD coin is **final** | ADR 0088 #13: a Pay coin, not coinbase, program valid (`HashLock::from_program`), right `H`, right claim key, right amount, `T_kstd` as agreed |
| 5 | Taker | Pays BTC to the HTLC `(H, claim: maker, refund: taker, T_btc)` | — |
| 6 | Maker | Waits for N BTC confirmations (by amount), then claims the BTC, revealing `s` | The HTLC script and amount as agreed; well before `T_btc` |
| 7 | Taker | Reads `s` from the maker's BTC claim; claims the KSTD | Well before `T_kstd` |

The reverse direction (maker sells BTC for KSTD) is the same with the chains swapped: the maker locks BTC first, the taker locks KSTD after enough BTC confirmations, and the maker's claim on KSTD reveals `s`.

**Failure paths, each automatic:**
- Taker never locks (after step 3): the maker refunds the KSTD after `T_kstd`.
- Maker never claims (after step 5): the taker refunds the BTC after `T_btc`; then the maker refunds the KSTD after `T_kstd`.
- Maker claims late, near `T_btc`: the taker may already have refunded (first seen wins, ADR 0088 #12). The maker's wallet never claims inside the last quarter of the window.

## 4. Timeouts (wallet rules, ADR 0088 #12)

- Counted in each chain's own blocks: KSTD's relative wait (`refund_after`, from the lock's creation); Bitcoin's absolute `CHECKLOCKTIMEVERIFY` height or relative `CHECKSEQUENCEVERIFY` (`btc-wallet.md` says which).
- **Second lock ≤ half the first.** Proposed: the first lock 24 hours, the second 12 hours (KSTD 1,440 blocks; BTC 72 blocks).
- The taker locks only after the first lock is final (KSTD) or has N confirmations (BTC), and only if at least 18 of the first lock's 24 hours remain.
- These numbers are proposals, tuned on testnet. The free option (the secret holder can lock and walk away) is met by these short windows and by reputation (§6), with no deposit unless testnet shows abuse (ADR 0089 #3).
- **Deadlines are checked when acting, not when agreeing.** KSTD's refund wait is relative (it starts when the lock is mined), while the Bitcoin lock is recommended absolute (a fixed height, `btc-wallet.md`). So the gap between the two deadlines depends on when each lock confirmed. `keystead-swap` takes each lock's actual refund height as seen on its chain and checks the margins (`taker_min_remaining`, `maker_claim_margin`) at every decision, which is what its tests exercise.
- **Bitcoin's lock opens a block late:** a refund with `nLockTime = h` can be mined only in a block at height `h + 1` or later. The refund height the swap logic uses is that first minable height, from `keystead-btc`.
- **What the swap layer checks before acting on the other side's lock:** the exact script and amount agreed, its depth (KSTD: final; BTC: the agreed confirmations), and the blocks left before its refund opens, all at the moment of acting. A light client can be shown less than the truth (a hidden spend), never a fake confirmation on mainnet, so the side that must learn the secret from the other's claim is told plainly that its own node is safest.

## 5. Keys, secret and records

- **Swap keys and the secret come from the recovery phrase,** each swap at its own counter: keys at `m/44'/coin'/0'/6'/n'` (`KeyChain::Swap`, hardened), the secret by HKDF with its own label (`HdRoot::swap_secret`), as the chat and plan keys are made (no new cryptography). A restored wallet can re-derive them. A counter is never used twice, and one phrase must not run swaps on two devices at once (ADR 0090 #4).
- **The swap records are essential:** a lock's address commits to the other side's key and the hash too, so the recovery words alone can't find a swap coin without the lock's recovery note (ADR 0090 #4). The records (terms, both keys' public parts, txids, deadlines; no secret) are sealed beside the wallet (`swaps.sealed`, a key from the seed), written **before** the wallet locks anything. A restore from the words alone finds open swaps from their notes, and finishes one only when the other side's lock holds exactly the note's amount.
- The secret is as sensitive as a key until the maker's claim reveals it. It never crosses the Tauri IPC boundary and is never logged.
- Signing happens in Rust: `wallet-core`'s `sign_hashlock_input` for KSTD, `keystead-btc` for BTC.

## 6. Messages and offers

- The negotiation (steps 1–2 and the lock txids) travels as end-to-end encrypted chat messages between the two wallets' chat identities (ADR 0037), as new message types. The relay sees only ciphertext.
- **Finding offers: an offer board on the chat relays** (ADR 0089 #5). An offer is a signed, expiring, public message: pair, amounts, price, expiry, the maker's chat address, and the maker's completed-swap count. A relay keeps offers with a cap per maker and rate-limits them with its existing stamps; wallets read several relays and merge them, shown as "from relays, not checked by Keystead". A relay can hide offers, not forge them. Offers can also be shared by link or in chat. The board is built after the pentest relay fixes (ADR 0086), on top of them.
- **Makers are told their offer is public:** before posting, one sentence says that anyone reading a relay sees the offer, its amounts, and the swap and chat addresses in it.
- **Reputation:** an offer shows the maker's completed-swap count; a maker with none is labelled **"New"**. The count is the maker's own claim until offers carry proof, and the app says so.
- **At most 3 swaps open per wallet** (`MAX_OPEN_SWAPS`): the wallet won't take or accept a fourth until one is Done or refunded.
- The two sides never learn each other's IP addresses from the protocol (relays in between).

## 7. What runs where

| Piece | Where |
|---|---|
| Swap state machine (steps, deadlines, what to do next), pure and tested without a network | new crate `crates/swap` |
| KSTD lock, claim, refund | `wallet-core` + `consensus::hashlock` |
| BTC HTLC, claim, refund, watching for the secret | `keystead-btc` |
| Offers and negotiation messages | `messaging` + `chat-sync` |
| Background watcher (claims and refunds while the app is open; notifications) | `app-core` |
| Screens | `apps/wallet/src` (after the Meme Markets UX work there is done) |

## 8. Tests

- The state machine: every step's timeout and failure path, including the race at the refund boundary, with fake chains; a property test that no sequence of the counterparty's actions (or silence) leaves our side without either the other coin or a refund once the deadlines pass.
- End to end on regtest: a KSTD regtest node and a Bitcoin regtest (`bitcoind`) with both wallets, the happy path and each failure path.
- The secret never appears in logs, IPC payloads or error messages (a test scans them, as for keys).
