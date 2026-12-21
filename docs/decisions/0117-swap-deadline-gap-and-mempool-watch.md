# 0117: The swap deadline gap is measured; the taker's coin lock is watched in mempools

Status: built on `followup/6.10-swap-findings` (the swap security review's S-4, and S-1's fix: option (a) of open decision #43, behind `DECISION #43`). The S-1 gate (no BTC or LTC taker off regtest) stays on; lifting it is the owner's decision. No consensus change.
Date: 2026-12-01

## Problem

Two findings of the swap security review share one cause, the time between the two refunds:

- **S-1 (High), HTLC pinning.** A maker can hold its claim of the taker's BTC or LTC lock unmined in mempools, where it blocks the taker's refund (BIP125 rule 3), refund its own KSTD at its deadline, and only then let the claim confirm. The taker's light client sees only mined spends (`docs/design/htlc-pinning.md`).
- **S-4 (Medium).** The gap between the taker's refund and the maker's was assumed from nominal block times. If the second chain runs slow or the first fast, the maker's refund can open first, and the maker refunds and still claims.

## Decision

1. **The taker reads its own lock's spends from mempools** (`keystead_btc::mempool`, app-core `mempool_watch.rs`). While a swap where it gave BTC or LTC is open, the wallet asks each source what spends its lock's outpoint, about once a minute (`MEMPOOL_EVERY_SECS`), until the secret is known or a spend is mined.
   - **Sources, `DECISION #43` (option (a)):** two public Esplora APIs where they exist: mempool.space and blockstream.info for Bitcoin and signet, mempool.space for testnet4, litecoinspace.org for Litecoin. `KEYSTEAD_BTC_MEMPOOL` / `KEYSTEAD_LTC_MEMPOOL` replace them, and `KEYSTEAD_BTC_RPC` / `KEYSTEAD_LTC_RPC` add the user's own node (Bitcoin Core's `gettxspendingprevout`, or a bounded mempool read on Litecoin Core). A Settings switch for these is a follow-up.
   - **Trust:** a reported spend counts only if it spends exactly our outpoint through the contract's script with a 32-byte preimage of our hash (`revealed_secret`). One honest source is enough; a lying one can only stay silent.
   - **Privacy:** only open swaps' lock outpoints are asked about, never the wallet's addresses. Once one source has shown the secret, no other is asked about that lock.
   - **Parsers** are bounded (`MAX_RESPONSE_BYTES`, `MAX_TX_BYTES`, `MAX_MEMPOOL_SCAN`) and fuzzed (`fuzz/fuzz_targets/btc_mempool.rs`, one of the pre-genesis fuzz set).
2. **The taker claims on the secret, not on the claim's block** (`keystead_swap::next`). A taker that knows the secret while the maker's claim of its lock is unmined claims the first lock at once. A taker that has claimed it is done, and never refunds its own lock.
3. **No lock without a working watch.** A taker that would give BTC or LTC locks only while at least `needed(configured)` sources answer (2 where 2 exist), and says why it waits otherwise. While its lock is open and the sources stop answering, it says so once ("A swap can't be fully watched").
4. **The deadline gap is measured before the taker locks** (`keystead_swap::deadline_gap_secs`). Taken pessimistically:
   - the maker's refund as soon as it can plausibly open: the blocks left at the faster of nominal and measured spacing, less two standard deviations;
   - the taker's as late as it can: its blocks at the slower spacing, plus two standard deviations, plus up to 30 minutes for a KSTD lock to be mined, since its wait is relative;
   - KSTD's spacing is the mean over the last voter period (144 blocks) from block timestamps; BTC and LTC use nominal spacing.

   The gap must be at least `MIN_DEADLINE_GAP_SECS`, 6 hours (`DECISION #43`, `htlc-pinning.md` §2: the check interval, a KSTD claim reaching finality, and offline slack). On regtest it must only be non-negative. Otherwise the swap ends with nothing of the taker's locked.

   Why this is enough against pinning: a pinned claim must be in mempools by the taker's refund height, or the taker's refund is mined first. So the secret is visible at least the gap before the maker's refund opens.

   ADR 0115's standard windows clear it when the taker locks promptly (about 7 h when the maker gives BTC, 9-10 h otherwise). It narrows the 3/4 rule in the coin-first direction: a taker locking with only 108 of 144 BTC blocks left is refused (S-4's own case). A KSTD chain running slower than nominal refuses coin-first swaps. That is the point.

## Not chosen

- **Peers' transaction announcements** as a source (option (b)): bdk_kyoto/bip157 don't pass them through, and a pinned claim may not reach our peers.
- **TRUC (v3) claims and refunds with a CPFP anchor** (`htlc-pinning.md` item 3): it protects our own spends from being pinned, but the attack above pins the maker's spend, which the mempool watch defeats. Kept as a follow-up for fee-bumping under congestion; Litecoin doesn't relay v3.
- **Measuring BTC/LTC spacing from headers:** the light client's checkpoints carry no times; nominal spacing with a 2σ allowance is used.

## Effect on existing data

None on chain. Records gain nothing new. Old swaps keep running: the gap is checked only before a taker's lock is sent.
