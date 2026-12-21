# 0091 — SOL in the wallet

Date: 2026-10-27 · Status: **decided** (owner, 2026-10-27: "we are also adding SOL as well"). Takes up Part 2 (SOL) of the owner's markets notes of 2026-10-24, which was parked until now. Amends **Open Decision #4** (which coins the wallet holds) and ADRs 0011 and 0016's asset list.

## Why

Many users are expected to come over from pump.fun, so they will hold SOL. The core premise is one app instead of seven: if a user still needs Phantom for their SOL, it is broken for them.

## Decisions

1. **SOL is a self-custody asset like the others:** the user's own keys, in this wallet, under the same recovery phrase. It touches custody only if the user chooses to trade.
2. **Keys:** Solana's standard derivation, `m/44'/501'/0'/0'` (ed25519, SLIP-0010: every level hardened), so the same 12 words restore SOL in Phantom and Solflare. Before any code, test vectors are published, checked against both wallets: the same "restore in a free app" rule as XMR (ADR 0059). Signatures use the audited `ed25519-dalek`, already in the workspace.
   - **The SLIP-0010 code (owner, 2026-10-27, #40):** a small, maintained crate if one passes `cargo deny` and a read of its source; otherwise about 30 lines of our own on the audited `hmac`, `sha2` and `ed25519-dalek`. Either way the tests carry SLIP-0010's official ed25519 vectors and real addresses made by Phantom and Solflare from the same test phrase, and the code gets a separate review.
   - **Chosen (2026-10-27): our own code.** The one maintained crate, `ed25519-dalek-bip32` 0.3 (used by Solana's own SDK), was read: it derives correctly, but leaves each derived key and chain code unwiped in memory and pins `ed25519-dalek` 2 beside the workspace's 3. So `crates/sol/src/keys.rs` does SLIP-0010 in about 30 lines on `hmac`, `sha2` and `ed25519-dalek` 3, wiping every intermediate. Tests: SLIP-0010's ed25519 vector 1 (every node), and `tests/vectors/sol_slip10.py`, a separate Python implementation (SLIP-0010, RFC 8032 public keys, base58) that must reproduce that vector and RFC 8032's first test key before it writes anything. Its standard address for the BIP-39 test phrase is `HAgk14JpMQLgt6rVgv7cBQFJWFto5Dqxi472uT3DKpqk`. **Still to do:** compare it with an address made by a real Phantom or Solflare from the same phrase (no published one was found).
   - **Restore finds older paths (owner, 2026-10-27):** on restore the wallet also checks the common older Solana paths: `m/44'/501'` (what the Solana CLI's `--derivation-path` gives with no value), the CLI's key made without any path (the seed's first 32 bytes used directly, no SLIP-0010), `m/44'/501'/n'` (Ledger-style), and further Phantom accounts `m/44'/501'/n'/0'` (up to 20 of each numbered kind). Not checked yet: Sollet's and early Solflare's `m/501'/n'/0/0`, which used BIP-32 rather than SLIP-0010; add it if users ask (separate review, S1). Each candidate is pinned by a test vector before it is scanned. Funds found there are shown with where they were found, and the wallet offers to move them to its own account: a normal send review and approval, never automatic.
3. **Balances and history:** Solana has no practical light client, so it uses JSON-RPC from **3 independent providers with 2-of-3 agreement**, the same rule as ETH (ADR 0060). Disagreement is shown plainly, and the user's own RPC node is an option in Advanced mode.
4. **SOL first; Solana tokens (SPL) later.** Pump.fun tokens are SPL tokens, and Solana wallets get flooded with airdropped scam tokens. When SPL tokens come, unknown ones are hidden by default and shown with a fingerprint, as in Meme Markets. USDC stays on Ethereum first (ADR 0069 #15); USDC on Solana comes with SPL support.
4b. **Solana addresses have no checksum.** A mistyped address usually still decodes to some valid address (a test pins this: dropping one character of a real address gives another valid one). So the wallet checks what can be checked (exactly 32 bytes, not another chain's address, and whether it is an ordinary wallet's address: a point on the curve; one that isn't belongs to a program or is a typo, and the app says so), and the send review and first-send warning carry the rest.
5. **Spending safety:** SOL counts in the one wallet-wide dollar limit (ADR 0090 #11), priced like BTC by the median of several exchanges, with the same stale and out-of-date rules (ADR 0090 #12).
6. **Accounts and rent:** a Solana account must keep a minimum balance (rent exemption, about 0.00089 SOL for a plain account). The wallet keeps that back and shows it under "Not spendable yet", with the reason, never in the spendable balance (`docs/design/ux-guide.md`).
7. **When:** holding and sending SOL is built in **phase 8** (multi-asset self-custody), **right after LTC and ahead of ETH** (owner, 2026-10-27, #40), so SOL builds the 3-provider check that ETH then reuses. **USDC on Solana** (an SPL token) can follow SOL as a cheaper stablecoin route than USDC on Ethereum, which needs ETH for gas. **Devnet only** (with 2-of-3 providers for balances) until the separate review, as BTC is held to test networks (ADR 0090 #2); the wallet refuses SOL on mainnet until then. **Trading SOL** (a SOL/KSTD pool, or an atomic swap if Solana supports a workable one) waits for the market decision (Part 3 of the same notes, since taken up in ADR 0088).
8. **Export:** Advanced mode can export the SOL key in Solana's standard format (the 64-byte keypair Phantom and the Solana CLI import), under the same rule as the other chains' exports (written to a file the user picks; never across the UI boundary).

## Not changed

Consensus, genesis and fund addresses. The custodial market's pairs (the market's own decision, Part 3).

## Open (PENDING)

None: #40 is settled in #2 and #7 above (owner, 2026-10-27).
