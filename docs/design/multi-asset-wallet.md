# Multi-asset self-custody

Merged from the 2026-10-14 multi-asset wallet design addendum (Parts 1 and 3). Part 2 (the full exchange) is in `liquidity-pool-and-market.md`. Decision: ADR 0011. Open questions: Open Decisions #4, #10 and #15. The addenda reconciliation of 2026-10-22 is ADR 0069. Where the original addendum differs, this file and the ADRs win.

## Review notes (2026-10-14, updated 2026-10-22)

- **Recovery phrase length:** settled. New wallets get 12 words; restore accepts 12 or 24 (ADR 0016 #33).
- **Monero from a BIP39 seed:** settled by ADR 0059 (Cake Wallet's BIP-39 scheme, `docs/spec/xmr-derivation.md`, with test vectors).
- **Display currencies other than USD** need an exchange-rate source; the market's pool prices are crypto pairs.
- **Part 3 (local ASIC proxy) cannot merge-mine on an ordinary third-party pool.** The merge-mining commitment must be inside the parent chain's coinbase, which the pool builds, and Stratum v1 gives the miner only a few bytes of extranonce. Part 3 below is corrected to say so.


## Status: CONFIRMED design · not yet implemented

## Why
Keystead's premise is **one app instead of seven**. If a user still needs a second wallet for their Bitcoin, Ethereum, or Monero, or a separate exchange account to swap between them, the premise breaks. This addendum makes the wallet a real home for the user's main coins and the market a real exchange, not just a KSTD on-ramp.

---

# Part 1 — Multi-asset self-custody

## Scope
| Asset | Custody | Why it's included |
|---|---|---|
| KSTD | Self-custody (native) | The chain |
| BTC | Self-custody | Most-held coin; SHA-256 merge-mining audience |
| ETH | Self-custody | Second most-held; gateway to stablecoins |
| XMR | Self-custody | **We merge-mine with Monero.** Miners earn XMR in the app, so they need somewhere safe to hold it. |
| LTC | Self-custody | **We merge-mine Scrypt with Litecoin.** ASIC miners earn LTC (and DOGE) alongside KSTD, so they need it in the same app. |
| DOGE | Self-custody | Paid out by Scrypt merged mining alongside LTC. Also one of the most-held coins among casual users. |
| USDC (on Ethereum) | Self-custody (ERC-20) | Stable "cash" balance for traders. See stablecoin note. |
| SOL | Self-custody | Many users are expected to come over from pump.fun holding SOL (ADR 0091). SOL first; Solana tokens (SPL) later. |

**Self-custody here means the user's own keys, in this wallet, never the custody ledger.** Holding these coins has nothing to do with the liquidity pool. Coins only touch custody when the user chooses to trade (Part 2).

## Keys
- **One recovery phrase covers every asset.** BIP39 seed → per-chain derivation:
  - KSTD: Keystead's own path (spec)
  - BTC: BIP84 native SegWit (`m/84'/0'/0'`)
  - LTC: BIP84 native SegWit (`m/84'/2'/0'`, `ltc1` addresses)
  - DOGE: BIP44 legacy (`m/44'/3'/0'/0`, `D…` addresses). Dogecoin doesn't use SegWit addresses.
  - ETH and ERC-20: BIP44 (`m/44'/60'/0'/0`)
  - XMR: Cake Wallet's BIP-39 derivation (`m/44'/128'/0'/0/0`, no hash before the reduction), published in `docs/spec/xmr-derivation.md` with test vectors (ADR 0059). Users can restore their XMR from the same 12 words in Cake Wallet.
  - SOL: Solana's standard derivation (`m/44'/501'/0'/0'`, ed25519, SLIP-0010, every level hardened), so the same 12 words restore SOL in Phantom and Solflare. Test vectors checked against both before any code (ADR 0091). A restore also checks the common older Solana paths (`m/44'/501'`, `m/44'/501'/n'` and the like) and offers to move any funds found, through the normal send review. Devnet only until the separate review.
- **Export for each chain:** let users export a standard Monero seed or keys, a BTC descriptor, and an ETH private key in Advanced mode, so they're never locked into Keystead. That's what "your keys" actually means. The XMR export is shown on screen only, in the recovery phrase's flow, or written as an encrypted file (ADR 0059).
- Same security rules as KSTD: keys encrypted at rest, never cross into the UI layer, all signing in Rust. The per-chain key export below is **not yet an approved exception** to the IPC rule (only the recovery phrase is, ADR 0005 decision 14). Preferably Rust writes the export straight to a file the user picks, so it never crosses the boundary.

## Chain connections (how each asset syncs)
| Asset | Light-wallet approach | Trust notes |
|---|---|---|
| BTC | Compact block filters (BIP157/158) from public peers. No Electrum servers (ADR 0069 #14). | Filters verify inclusion like Keystead's light mode. Electrum servers learn the user's addresses and can hide coins, so they are not used. |
| LTC | Compact block filters like BTC, through our own Litecoin light client (scrypt header checks), since the BTC one follows Bitcoin's proof of work only (ADR 0092) | Same notes as BTC. 16 filter-serving Litecoin nodes were counted on 2026-10-27; too few filter peers is said plainly. |
| DOGE | Electrum-style servers or the user's own node; compact block filters aren't widely served for Dogecoin | Query several servers and flag disagreement, like ETH. Support the user's own dogecoind in Advanced mode. |
| ETH / USDC | JSON-RPC from 3 keyless independent providers, cross-checked (ADR 0060) | Single-provider RPC can lie. At least 2 of 3 must agree on the finalized block and on each value; disagreement is shown plainly. Helios is an optional, warn-only check, off by default behind an Advanced-mode toggle. Optional: user's own node URL in Advanced mode. |
| SOL | JSON-RPC from 3 independent providers, cross-checked, the same rule as ETH (ADR 0091) | Solana has no practical light client. At least 2 of 3 must agree on the finalized slot and each balance; disagreement is shown plainly. Optional: the user's own RPC node in Advanced mode. The rent-exempt minimum (about 0.00089 SOL) is kept back and shown under "Not spendable yet". |
| XMR | Remote node + **local view-key scanning** (the wallet scans blocks itself). Never send the private view key to a server. | Monero is different: the wallet must scan each block with the view key to find its outputs. Sync is slower than BTC/ETH; show progress plainly. Support the user's own monerod in Advanced mode. |

## Monero specifics
- **Subaddresses:** a fresh subaddress for every receive. Never reuse.
- **Sync:** restore-height support (users enter the date the wallet was made, so scanning doesn't start from 2014). Background scanning while the app is open; show "Monero: syncing (72%)".
- **Fees and unlock:** Monero outputs are spendable only after 10 confirmations (~20 min). Show these under "Not spendable yet", with the reason and the time ("Arriving, unlocks in about N minutes"), never in the spendable balance (`ux-guide.md` §5; ADR 0069 #12).
- **Merge-mining payouts:** the built-in miner's "Monero payout" defaults to this wallet's own XMR account (a fresh subaddress).
- **Use audited libraries only** (Monero's own wallet library or a well-maintained Rust implementation). Never write Monero's cryptography (ring signatures, Bulletproofs, key derivation) from scratch. This is a hard rule.
- **Legal note:** some exchanges and regions restrict privacy coins. Holding XMR in self-custody is lower-risk than trading it through a custodial pool. Part 2's XMR pools are subject to the same legal review as the rest of custody, including privacy-coin rules, as part of the market legal gate (ADR 0069 #21).

## Stablecoin note (USDC)
Settled (ADR 0069 #15):
- USDC's issuer can **freeze** specific addresses. Self-custody of USDC is still subject to that. Say so once in plain words when the user first receives USDC.
- Start with USDC on Ethereum only. Other chains come later.
- ETH gas fees are needed to move USDC. Show "You need a little ETH to send USDC" when the ETH balance is too low.

## Wallet UX
The 24h change on Home and the fee display are settled (ADR 0069 #16).
- Home shows every asset in one list with fiat value and 24h change (already in the prototype).
- Send/Receive: pick a coin first, then the screen adapts (address format, fees, confirmations).
- **Address safety:** validate address format and checksum per chain. Refuse to send BTC to an ETH address, etc. Warn on first send to any new address, on every chain.
- Fees: Simple mode shows one recommended fee per chain in fiat. Advanced mode shows low/medium/high and custom.

---

---

# Part 3 — ASIC merged mining from the wallet (Scrypt and SHA-256)

- CPUs and GPUs can't mine Scrypt or SHA-256 profitably, so the built-in miner does **not** hash these algos.
- Instead, Advanced mode's miner screen offers a **local stratum endpoint** for the user's own ASICs on their home network: one port for Scrypt (pays LTC + DOGE + KSTD via merged mining) and one for SHA-256 (pays BTC + KSTD).
- The wallet acts as a merge-mining proxy (the same Namecoin/Dogecoin-compatible AuxPoW format as the node, `docs/spec/multi-algo.md`): it builds work, adds the KSTD commitment, and forwards shares. LTC/DOGE/BTC rewards go to the wallet's own self-custody addresses.
- **Where the parent work comes from (corrected 2026-10-14).** The KSTD commitment has to sit inside the parent chain's coinbase, and an ordinary pool builds that coinbase itself, so the proxy cannot add KSTD on top of a third-party pool's jobs. It works only:
  - **solo**, against the user's own bitcoind/litecoind (dogecoind for DOGE): the user earns KSTD, but parent-chain rewards are a lottery for a home ASIC;
  - with a pool that itself merge-mines KSTD as an aux chain (the official pool, phase 6, or a third-party pool that adds KSTD);
  - with Stratum v2 custom jobs, where the pool supports them.
  The UI must not promise LTC/DOGE/BTC income from a home ASIC on a pool that doesn't support KSTD.
- Default: bound to the local network only, off until the user turns it on, with a list of connected ASICs and their hashrate.
- **SETTLED:** DOGE is a full wallet asset with self-custody and trading pairs (Parts 1 and 2). Merge-mining DOGE payouts go to the wallet's own DOGE addresses.

## Open questions
1. Ship the local ASIC proxy at launch, or after the pool server (Phase 6)?
