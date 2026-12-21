# 0111 — Dust change in parent payouts is borne by the LP fund

Date: 2026-11-09 · Status: **decided and built** (owner, 2026-11-09: "77 go with your recommendation").

## The question (#77)

**Context (2026-11-09, ASIC lanes part B, second re-review, finding 4):** a BTC or LTC payout keeps change of none or at least 1,000 units. When no coin is left to add and the change would be under 1,000, the pool can only refuse the payout or give the change to the network fee. It now gives it to the fee, but only when the LP fund's unpaid part covers it, and takes it off that part when the payout is recorded, so the ledger and the chain still match. That happens only when the payout has no LP output: there is no LP address on that chain yet (#76), or the LP part is under 1,000. The project's pool-fee rule says pool-fee dust goes *to* the chain's LP address; here the LP fund bears up to 999 units per payout instead.

**Options:**
- (a) **Keep it:** the LP fund bears up to 999 units in those payouts. Once LP addresses exist (#76), its part is in the payout and this almost never happens.
- (b) Refuse such payouts and wait for more coins to arrive at the pool's address: no loss, but a quiet pool's payouts stall.
- (c) Take the dust from the dev fund's part instead, or split it.

**Recommendation: (a)**, built this way (testnet only, no value). Revisit with #76. **Blocks:** nothing.

## Decision: (a), keep it

When a BTC or LTC payout has no LP output and its change would be under 1,000 units, the change goes to the network fee and is taken off the LP fund's unpaid part, at most 999 units per payout. The ledger and the chain stay equal. Revisit when the fund addresses on those chains exist (#76; set for the testnet since, still open for mainnet), after which the LP part is normally in the payout and this rarely happens. Built in `crates/pool` (`parent_payout::build`, `ParentLedger::paid`), commit c7db587.
