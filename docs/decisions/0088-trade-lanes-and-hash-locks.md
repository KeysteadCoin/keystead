# 0088 — Trade: atomic swaps beside the custodial market, and hash-locked coins

Date: 2026-10-26 · Status: **decided** (owner, 2026-10-26: "lets wait on the meme markets for now and lets just focus on the actual trade menu and add atomic swaps … for people who dont want to leave self custody"; then, asked directly: the hash lock "Yes, build it", "Atomic swaps first", "BDK", "Users' offers, P2P"). Reopens Open Decision #5 (market type, ADR 0010) only to add a lane; the custodial market's design is unchanged. Takes up Part 3 of the owner's markets notes of 2026-10-24. Adds `consensus.md` §3.7 (a consensus rule, soft fork). Meme Markets trading is on hold.

## Decisions

### The Trade menu has two lanes

1. **"Swap from my wallet" (atomic swaps):** KSTD ↔ BTC, then LTC, and later others where a sound protocol exists. Each side keeps its own keys throughout: both lock coins on their own chain under one secret's hash, and either both payments happen or both are refunded after timeouts. Keystead holds nothing, so the custody rules and the trigger-2 deposit caps don't apply to this lane.
2. **"Keystead market" (custodial, as designed):** the fast lane for any pair, with passive pools, under every custody rule of `docs/design/liquidity-pool-and-market.md` (cold reserve, hot float, batches, reconciliation, proof of reserves, deposit caps until trigger 2).
3. **Order:** the swap lane reaches a working trade first. The market engine (`crates/market`, a pure library) is built in parallel; its server comes after the swap lane.
4. **No bridges.** No wrapped BTC/ETH on Keystead.

### Hash-locked coins (consensus, `consensus.md` §3.7)

5. **Witness version 2 becomes a hash-locked coin:** `program = hash | claim condition | refund_after | refund condition`; a claim reveals a 32-byte secret with `SHA256(secret) == hash` and the claim side's signatures; a refund needs the refund side's signatures once the coin is `refund_after` blocks old. Signatures use their own message, `Tagged("KSTD/sighash/v3", … | way)`, so a claim signature can't refund and neither moves to a direct or policy spend.
6. **Why this shape:**
   - It is the standard hash time-locked contract (BIP-199 style), so the other chain's script and ours lock the same hash under the same rules. The 32-byte secret length is enforced on both sides; a mismatch between chains lets one side claim while the other can't (the Decred atomicswap fix of 2018).
   - **No format change.** Version 2 was reserved for this kind of upgrade (ADR 0050): its lock is already `Tagged("KSTD/lock/v2", program)` and its data already carries per-spend proofs. The rules only add checks, so activation is a soft fork, and the format freeze is unaffected.
   - Two fixed sides rather than a general script: small enough to review completely, and all a swap needs.
7. **Activation:** `hashlock_height` is 0 on regtest and testnet. **On mainnet it stays unset (off) until the owner sets a height.** Below it, version 2 is reserved as before. The mainnet height should be fixed in the genesis parameters before launch (0, or a set height): changing it after launch would be an unsignalled flag day, which ADR 0053 rules out; after launch it would go through a signalled deployment (§4.9).
8. **Chain data:** none affected. No public chain exists; on regtest, a version 2 spend was never relayed or mined, so no existing coin changes meaning.
9. Built: `crates/consensus/src/hashlock.rs`; the check in `validate.rs`; node policy relays and mines version 2 spends from the height (`mempool.rs`); `wallet-core`'s `sign_hashlock_input`. Tests: `crates/consensus/tests/hashlock.rs` (claim, refund wait, way and network binding, the one valid layout, multisig sides, staked coins, activation, two property tests), `node/tests/policy.rs` (relay and mining), and vectors `tests/vectors/hashlock.json` from a separate Python implementation (`hashlock.py`).

### Wallet side (not consensus)

10. **BTC and LTC use BDK** (`bdk_wallet`, with `miniscript` for the swap scripts), pinned exactly. Compact-filter sync through `bdk_kyoto` is pre-1.0 and unaudited, so it is pinned and read before each update.
11. **Swap partners are users' own offers, peer to peer,** carried over the chat relays. An LP-fund market maker waits for Open Decision #7 (who holds its keys, its published rules).
12. **Swap timeouts are wallet rules,** counted in each chain's own blocks: the side that holds the secret locks for at least twice as long as the other, and no wallet treats a locked KSTD coin as safe before it is final. The node keeps the first-seen of two conflicting spends, so near a refund's start a claim and a refund race; the claimer's wallet claims with a wide margin before the refund opens.
13. **What a wallet accepts as the other side's KSTD lock** (review L1): a Pay coin only (not a Stake coin, which would make the claimer wait out unstaking while the secret is already public, and stays exposed to the funder's finality key; not an Extension coin, which anyone can take; not a coinbase output still maturing); final; paying to a program that `HashLock::from_program` accepts (both conditions well formed, at most 1,024 bytes; review M1); with `refund_after > 0`, the secret's hash and the claim key the swap agreed.

Review (independent, 2026-10-26): no Critical or High findings. M1 (a lock too large to ever spend) fixed in `HashLock::check` and the spec; L3 (key checks after the cheap secret and wait checks) and L4 (the signer refuses a wrong secret or an unspendable lock) fixed; L1 and L2 recorded above; the missing negative tests added.

## Found while checking libraries (2026-10-26)

- **LTC costs much more than BTC.** rust-bitcoin and BDK have no Litecoin network, the only Rust Litecoin crate is unmaintained since 2023, and the compact-filter client checks Bitcoin's proof of work, so LTC needs our own network constants and address codec plus a Scrypt-aware filter client. MWEB funds would not be visible to a filter wallet. Hence question #29 (answered in ADR 0089).
- **XMR swaps can't use a hash lock.** Monero has no scripts; the working protocols (COMIT's, now eigenwallet) use ECDSA adaptor signatures and a cross-curve proof from crates with no independent audit, and that code is GPL. KSTD needs no further consensus change to take Bitcoin's role in such a protocol, but the crypto needs an explicit exception to the audited-libraries rule. Hence question #30 (answered in ADR 0089).
- **The free option:** whoever holds the secret can wait out a swap's window and walk away if the price moves. Hence question #31 (answered in ADR 0089).
- A swap service is an attack target: Boltz suspended its swaps in August 2026 after repeated exploits. The swap lane has no Keystead-run service; a later LP-fund market maker would need its own review.

## Consequences

- A user can trade KSTD for BTC without giving up their keys, once BTC is in the wallet (phase 8 work, brought forward).
- The custodial market stays as designed, as the optional fast lane.
- Meme Markets trading waits; ADR 0062's reservations are untouched.

## Addendum (2026-12-15, signed off 2026-12-18): mainnet height set

The owner set (signed off 2026-12-18) mainnet's `hashlock_height` to **0** (checklist 1.6), as on testnet: version 2 spends are checked from genesis, so no coin is ever funded unprotected. Hash locks being on no longer says when swaps open on mainnet; the wallet's `MAINNET_SWAPS_OPEN` (off) does, checked by the screen and by every swap command (`reserve_swap_keys`, `start_swap`, the swap board). The release that opens swaps turns it on. §7's "stays unset (off)" is superseded.
