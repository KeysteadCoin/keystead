# 0085 — Outside audits and legal reviews move to after launch, on triggers

Date: 2026-10-24 · Status: **decided** (owner, 2026-10-24: "outside audits and legal reviews move to after mainnet launch, funded from dev-fund revenue"). Amends ADR 0058 (SLIP-39's audit was a mainnet gate), ADR 0018 and the project summary (finality's outside review before mainnet), and the legal gates in the project's launch rules. Values and mechanics adopted the same day (owner: "adopt them"), in the Values section below.

## Context

The outside reviews (finality's proof-of-stake expert, SLIP-39 and family recovery, the market and custody) and the legal reviews (the custodial market, the depositor bonus flag, the pool's user balances, Meme Markets) were all gates before mainnet or before real money. A solo project can't pay for them before it earns anything; the dev fund only earns after launch.

## Decisions

1. **No outside audit or legal review is a launch gate.** They happen after mainnet, paid from dev-fund revenue, on these triggers (whichever comes first):

   | # | Review | Trigger |
   |---|---|---|
   | 1 | Consensus, finality and key handling (finality's outside PoS review; `slip39.rs`, `family.rs`) | the dev fund can cover it, 1,000 active wallets, or 12 months after launch |
   | 2 | Market and custody audit, plus a legal review (custodial market, depositor bonus flag, pool-held user balances) | $20,000 in market deposits held for 7 days, the dev fund can cover it, or 12 months after launch |
   | 3 | Meme Markets legal review | 100 tokens, or $100,000 cumulative volume |
   | 4 | A critical bug-bounty report | moves that area's audit to the front |

2. **Deposit caps until trigger 2 is done.** The custodial market enforces published caps on deposits, per user and in total: $500 per user and $25,000 in total. They are shown in the app and next to the proof of reserves, and lift automatically once trigger 2 is recorded done.
3. **Unchanged:** family recovery and the inheritance plan stay off on mainnet until trigger 1's audit is done and its findings fixed (ADR 0058's rule, with its gate moved). The depositor bonus flag stays off until trigger 2's legal review and the owner's explicit approval. Prediction markets and the fiat on-ramp stay off until the owner enables them, each with a legal review first; this table doesn't cover them.

## Consequences

- Mainnet runs consensus, finality and key-handling code that only internal reviews (no outside audit) have seen. A consensus or finality bug on a live chain can split it or wrongly burn stake, and needs a hard fork to fix; a bug in our own SLIP-39 code is kept off mainnet by decision 3.
- The custodial market takes real money before any legal review. The caps bound how much can be lost; they don't change the regulatory position, which doesn't depend on amounts.
- Per-user caps can be split across wallets, since there is no identity (KYC is out of scope). The total cap is the binding limit.

## Values (owner, 2026-10-24: "adopt them")

1. **Trigger 1 runs in two steps.** At its trigger: an outside design review of finality by a proof-of-stake researcher, and the SLIP-39 audit (each likely low tens of thousands of dollars). The full audit of the consensus code (likely six figures) starts when the dev fund can cover it.
2. **Trigger 2's deposit level sits under the total cap** ($20,000 against $25,000), since deposits can't pass the cap before trigger 2 is done; a market that keeps reaching its cap is the signal to review it.
3. **The 12-month backstop** exists because the fund grows slowly: in its first four years about 9,200 KSTD a year from mining (4.994 KSTD × 70% × 0.5% × 525,600 blocks), up to about 13,100 with its staking share (0.5% of the 30% staking budget at most), plus fees.
4. **Meme Markets gets a volume cap until trigger 3 is done**, like the deposit caps. Its size is set with the Meme Markets plan, which needs sign-off anyway (native assets are a consensus change).
5. **Only KSTD pools open until trigger 2 is done.** Pools without KSTD need $100k or $50k on the buy side before trading (ADR 0069 #26), which they can't reach under a $25,000 total cap; they take no deposits until then.
6. **"Active wallets"** is counted on-chain, since the wallet sends nothing home: addresses that made a transaction in the last 30 days, plus unspent stakes. It overcounts people with several addresses. It is published with the founder's stake share.
7. **"The dev fund can cover it"** means a quote in hand and at least 1.5× the quote in the fund, valued at the 30-day average price and counting only what can be sold without moving the price more than about 5%. While the caps keep Keystead's pools small, this in practice needs KSTD to trade somewhere else; until then the wallet trigger and the backstop are what fire.
8. **Dollar values for the caps** use the multi-exchange median price used for pools without KSTD (ADR 0069 #26, `docs/design/liquidity-pool-and-market.md`). KSTD deposits count at the pool's own price once trading opens and at zero before it, so before opening only the other side's deposits fill the cap.
9. **A deposit over the cap:** an on-chain transfer can't be refused once sent. The app shows the room left before it gives an address; anything that arrives over the cap isn't credited to the pool and stays withdrawable to the sender's own wallet, with the reconciliation tests every deposit path gets.
10. **"Lift automatically"** means a signed config flag the operator sets when trigger 2's report is published, with no new release; the app shows the change and links the report.
