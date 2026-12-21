# Plan: paying the pool's miners — needs the owner's sign-off

Status: **plan only** (2026-10-31). `crates/pool` builds the
**unsigned** payout plan (`kstd-pool plan`, `Ledger::payout_plan`) and
nothing past it. Who holds the pool's payout key, how it signs, and when it
pays are the owner's to decide. Nothing here touches consensus, custody's
cold keys, or the dev/LP fund addresses.

## What exists

- Every template pays **the pool's own address** (`--address`), whose key
  the operator holds elsewhere; the pool server holds no key.
- When a share is a block the node takes, its split is fixed then: 1% kept
  (0.5% dev fund, 0.5% LP fund, rounded down, dust to the LP fund) and the
  rest to the miners in that lane's PPLNS window, by share weight.
- The ledger credits a block only once its coinbase has matured
  (`coinbase_maturity`, the network's own rule) and the chain still has it
  at its height; a replaced block is orphaned and never credited.
- `payout_plan(threshold)`: one output per miner owed at least `threshold`,
  plus the funds' owed fees to `dev_fund_lock` and `lp_lock` (the consensus
  fund locks; paid whatever their size). `kstd-pool plan` reserves it: what
  it pays leaves the balances under the plan's number, so a second plan
  can't pay it again. `kstd-pool paid --plan N` records it once in a block
  (a second time is refused), and `release --plan N` returns one never
  sent. Both refuse while the pool runs on the ledger (it holds a lock).
- `PayoutPlan::with_fee` takes a payment's network fee from the miners'
  outputs by amount, rounded up; the funds' outputs pay none (ADR 0099 #3).
- `kstd-pool serve --stats ADDR` answers `GET /stats`, read-only: each
  lane's power, miners, the pool's share of the last 100 blocks, the fee,
  the minimum payout and the schedule (the wallet's pool list).

## The scheme (PPLNS, `docs/design/merged-mining-pool.md` §3.2; the details below were decided in ADR 0099, owner, 2026-10-31)

1. **Window size** (`DECISION #pool-1`, ADR 0099 #1): the reach in multiples
   of the block's difficulty. Recommendation **2×**: common practice; long
   enough that pool-hopping doesn't pay, short enough that a new miner is
   paid within a couple of blocks' time.
2. **Payout threshold and schedule** (ADR 0099 #2): recommendation **10 KSTD
   on testnet, paid in one batch transaction every 6 hours**, with a manual
   payout below the threshold on request when it covers its fee
   (the pool's fairness rules, `docs/design/merged-mining-pool.md` §3.2); shown in plain words before
   anyone mines.
3. **Who pays a payout's network fee** (ADR 0099 #3): not the 1%, which is
   the funds'. Recommendation: **each miner's output pays its share of the
   batch's fee**, by amount, rounded up per output, so the funds' 1% stays
   exactly 1% and nobody's payout pays for anyone else's.

## Signing (the part that is the owner's)

- **The pool's payout key** is a hot key by nature (payouts run often).
  Proposal: a dedicated key file on the pool machine, not seed-derived, with
  a small hot balance. Each batch is built from the plan, checked against
  the ledger (every output ≤ owed; total ≤ the hot balance), signed, sent,
  and `paid` once in a block.
- **Reconciliation** (as custody, `docs/design/merged-mining-pool.md` §4): after each batch,
  on-chain balance of the pool address == owed + unpaid immature rewards +
  float. On a mismatch, payouts halt and an alert fires.
- **The funds' outputs** go straight to the consensus fund locks (multisig
  scripts, `docs/spec/consensus.md`); the pool never holds a fund key.
- **Pool balances are custody** (`docs/design/merged-mining-pool.md` §3.2): mainnet waits for
  trigger 2's review; the 6-month inactivity forfeiture (to the dev fund,
  with the 30-day warning) is built with payouts.

## Not built yet, and why

- Signing, sending, the batch schedule, reconciliation against the chain,
  forfeiture: each needs the payout key and the decisions above.
- The merged coins (DOGE, PEP, ELA, HTR, the parents): the later part of
  roadmap phase 6 (pool server); each needs its adapter and safety checks.
- External miners' protocols (xmrig's for RandomX, kawpowminer's for
  KawPow): `crates/pool` speaks Keystead's own stratum v1-style protocol, a
  KSTD header per job. Adding xmrig/kawpowminer compatibility is a protocol
  layer over the same jobs and checks.
- Vardiff (per-miner share difficulty): a fixed share difficulty per lane
  for now (`--lane algo:difficulty`).
