# Swap review follow-ups (the swap security review, findings S-2 to S-6)

**Status:** queued (owner, 2026-12-01). These are kept apart from the swap security review itself, whose branch `gate/6.10-swap-review` carries only the review and S-1's gate. The findings, file:line references and exploit paths are in that review's §4. Swaps are off on mainnet twice over (Bitcoin refused there, the hash-lock height unset), so none of this blocks the testnet. All of it comes before swaps are switched on for mainnet.

Swap code changes get an independent review (`docs/design/engineering-rules.md`, Review: market and swap code), plus a regtest scenario where the finding names one.

## Order

1. **S-4 (Medium), first and together with the mempool watch (ADR 0117-swap-deadline-gap-and-mempool-watch).** The gap between the two deadlines is assumed from nominal block times, never measured, and is thinnest when the maker gives the coin. A thin or reversed gap widens the window a pinning attack (S-1) needs, so it ships with the watch, not after it. The build:
   - Before the taker locks, measure the real gap: (blocks left on the first lock × that chain's block time, at a pessimistic rate) − (the second window × its block time, also pessimistic), and require at least 6 hours plus slack (`htlc-pinning.md` §2).
   - Use KSTD's recent median block interval from block timestamps, not 60 s.
   - If the gap is short, refuse to lock: the swap ends with nothing locked.
   - Narrow the taker's 3/4 rule in the coin-first direction.
   - Record the rule in an ADR. It changes no consensus.
   - Test it with KSTD block times stretched on regtest, and with a late-mined taker lock.
2. **S-2 (Medium).** An error after the maker's lock is broadcast closes the swap as "nothing locked" and strands the coins. The fix:
   - Set `our_lock_txid` as soon as the broadcast returns `Ok`.
   - Treat errors after the broadcast as a `problem`, not an outcome.
   - Mark `nothing_locked` only when the error came before signing or broadcasting.

   The open question is whether `bip157`'s broadcast can fail after a peer took the transaction; the outside reviewer is asked to look at it.
3. **S-3 (Medium).** The fee guard refuses claims and refunds at their deadline instead of capping their fee, and claims start at 1 sat/vB when estimation fails.
   - **Needs the owner's decision first:** may the watcher pay up to the guard, or more, without a dialog when the alternative is losing the whole lock? That loosens a spending-safety rule. It is the review's §6, question 2.
   - Then: fall back to the last good estimate (or a conservative floor), and bump every block once inside the maker's claim margin.
4. **S-5 (Medium).** Anyone can clone an accept, and the maker can't tell the copy from the real one. There are two options (review §6, question 4):
   - (a) the accept carries a signature by `taker_key` over the domain, network, offer ID, accept author and timeouts, signed in wallet-core;
   - (b) refuse to confirm any `taker_key` that appears in more than one accept.

   It needs the owner's choice.
5. **S-6 (Medium, availability).** A wallet that is behind marks real offers "not paid" for the whole session. The fix: retry rather than finalise while the wallet isn't synced or the fee block could still be reorganised, and make `NotPaid` final only at `FEE_SETTLED_DEPTH` on a synced chain.

The Lows (S-7 to S-13) and Infos stay in the review for later. S-7 (a swap is declared Done at the claim's first confirmation) and S-8 (no minimum coin amount) are the ones to fold in alongside S-2 and S-3.
