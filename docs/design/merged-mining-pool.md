# The official pool: merged coins, fees and payouts

Pool software (`crates/pool`), not consensus. Roadmap phase 6 (pool server), after phase 5 (multi-algo and AuxPoW). Owner-approved rules for the official Keystead pool, recorded from the merged-mining pool design (approved 2026-10-21, with the owner's later answers). The one consensus-adjacent value, Keystead's AuxPoW chain ID, is fixed in ADR 0055. The KSTD lanes' numbers (PPLNS window, payout threshold and schedule, who pays a payout's network fee) are in ADR 0099; the testnet payout setup in ADR 0105; the ASIC lanes' build plan in `docs/plans/asic-lanes.md`; payouts in `docs/plans/pool-payouts.md`. Open Decision #18 is the merged-mining pool.

## 1. What it is

Keystead is itself an AuxPoW chain: its SHA-256 lane takes work from BTC miners and its Scrypt lane from LTC miners. One parent block can carry commitments to several aux chains at once, so the official pool can pay miners in KSTD **and** other coins for the same hashing.

When the pool finds a parent block it also earns the **parent** reward (LTC on the Scrypt lane, BTC on the SHA-256 lane), so the pool runs a node and a wallet for each parent too.

### 1.1 Coins, per lane

| Lane | Parent | Launch set | Later (after its check) | Not supported |
|---|---|---|---|---|
| Scrypt | LTC | **KSTD, DOGE, PEP (Pepecoin)** | BELLS (borderline: only Gate/MEXC) | LKY, JKC, DINGO |
| SHA-256 | BTC | **KSTD, ELA (Elastos), HTR (Hathor)** | FB (Fractal Bitcoin), once its merged-block share is confirmed; SYS (borderline) | NMC (no trading), RBTC (DEX-only) |

- When to add Fractal Bitcoin is still open (Open Decision #18). Its code makes about one block in three merge-minable (90 s target for merged blocks against 30 s overall; ADR 0055).
- **PEP is not PEPE.** PEP (Pepecoin) is a merge-minable Scrypt chain; PEPE is an Ethereum token and not part of mining. The UI shows the ticker and the full name so the two are never confused.
- **The KawPow lane takes no merged coins:** no Ravencoin merged mining (ADR 0055).

### 1.2 Listing criteria

A coin is supported only if it has real volume on at least one large exchange (Coinbase, Kraken, Binance, OKX, Bybit, KuCoin, Gate, HTX, MEXC); Gate/MEXC-only counts as borderline. A coin that trades only on small or doubtful venues is added only if users ask for it **and** it passes an audit:
- open source and buildable from source;
- no premine, or only a disclosed one;
- its merged-mining code exists and is in use;
- active maintainers (recent releases);
- no unpatched consensus CVEs;
- its AuxPoW format and chain ID are documented and don't collide with Keystead's (§2.3).

## 2. How jobs are built

### 2.1 One job, several chains

For each lane the job builder:
1. gets a block template from every **enabled and healthy** aux chain (§4);
2. builds the merged-mining Merkle tree of the aux block hashes, each chain in the slot its chain ID calls for;
3. puts the root, the tree size and the nonce in the parent coinbase, in the format that chain expects;
4. sends one stratum job: miners hash once.

When a share meets an aux chain's target, the pool submits that aux block to **that** chain's node, with the parent header, the coinbase, the coinbase branch and the aux branch. Each chain is checked on its own: one share can make a DOGE block without a KSTD block, and the reverse.

### 2.2 Each coin's format is checked from its source

Not every coin uses Namecoin-style AuxPoW. Each coin's format is verified from its source code before its adapter is written. DOGE, PEP and BELLS are in the Dogecoin/Namecoin family; ELA, HTR and FB each have their own merged-mining details and submission RPC (HTR's commitment is not in the tree at all, ADR 0055). Each coin gets its own adapter behind one trait (internal id, template, commitment, submit, health). If a coin needs its own coinbase tag instead of a tree slot, the job builder keeps the parent coinbase under its size limit, with a test that fills every slot.

### 2.3 Chain IDs never collide

Keystead's AuxPoW chain ID is `0x4B53` (ADR 0055, a genesis parameter). Two Namecoin-style chains share a slot in a tree of size `2^h` for every nonce when their IDs are equal modulo the tree size, and for no nonce otherwise; only a larger tree separates them.
- **Both lanes use a tree of at least 8 slots.** In 8 slots at nonce 0: Scrypt {KSTD, DOGE, PEP, BELLS} sit in slots 5, 0, 1, 6; SHA-256 {KSTD, ELA, FB} in slots 5, 6, 2 (ADR 0055; the slots move with the nonce, the collisions don't). At 4 slots, KSTD and PEP collide.
- The pool's config check refuses a tree size at which enabled coins collide.
- ELA's live chain ID is re-checked before ELA is enabled (its ID has changed before; ADR 0055).

### 2.4 A parent block is never withheld

The pool submits every parent block it finds, even when the aux chains are what made the block worth mining. This is tested.

## 3. Fees and payouts

### 3.1 The 1% pool fee applies to every coin

For **each** coin the pool earns (KSTD, the parent coins BTC and LTC, and every merged coin), the pool keeps **1%**, split **0.5% dev fund / 0.5% LP fund**, paid **in that coin** to the fund's address on that chain.
- Each chain's fund addresses are in the pool's config, and each is a **multisig or cold address**, as for KSTD. The pool server holds **no** key for a fund address; it only pays to them.
- Integer base units only. Each chain has its own decimals, read from config and checked against the chain at startup. Amounts are **rounded down**, and **dust goes to that chain's LP fund address**. The rule is tested with property tests.
- `kstd-miner` has no dev fee; this fee is the official pool's only.

### 3.2 Miner payouts

- **PPLNS per coin.** Shares are counted per coin: a coin's reward is split among the shares that were valid for that coin's job at the time, with one PPLNS window per coin, never one global window. A lane mining its parent alone (§4) credits the parent's own window.
- **Coinbase maturity:** a coin is paid out only once its coinbase has matured on its chain. Each chain's maturity rule is read from its source or RPC, not copied from documentation. An orphaned aux block reverses its credits.
- **Minimum payout per coin,** so network fees don't eat small payouts. Configurable, with a fee estimate shown.
- **Payout addresses:** miners using the Keystead wallet get an address for every enabled coin automatically (keys derived in `wallet-core`, never in the UI). External miners set an address per coin in the pool dashboard.
- **Inactive balances** (Open Decision #18's answer): a balance is paid automatically once it reaches the payout threshold. It is forfeited to **that chain's dev fund address** only if it is **below the payout threshold and the miner hasn't connected to the pool for 6 months**. Any connection resets the clock, so an active miner never loses a balance. Coins earned without a payout address count as a balance below the threshold. Fairness rules:
  - the terms (payout threshold, the 6-month rule) are shown in plain words before anyone starts mining;
  - a warning 30 days before forfeiture, in the pool dashboard and in the Keystead wallet for miners who use it;
  - a manual payout below the threshold on request, as long as the balance covers the network fee;
  - each balance's inactivity deadline is shown on the dashboard.
- **Pool balances are custody.** The pool holds miners' balances until payout, so custody rules apply: per-coin reconciliation of held balances (§4). *Changed 2026-12-16 (owner):* the official pool's mainnet payouts no longer wait for trigger 2's market and custody review; the pool is active on mainnet at launch, payouts and outside miners' balances included (ADR 0105, addendum of 2026-12-16; `docs/plans/kstd-payout-service.md` Q10). It therefore holds miners' balances before that review (ADR 0085), which still runs on its own trigger; **the owner accepts that custody risk** (2026-12-16). To limit what is held, on mainnet the official pool pays out every hour, to each miner whose balance has reached the minimum payout: 10 KSTD, 0.001 BTC or 0.01 LTC. Testnet's schedule is unchanged (ADR 0099). XMR is unaffected (P2Pool pays miners directly; the pool holds none). The merged coins keep the configurable minimum payout per coin above; no numbers are set for them by this change.

### 3.3 LP-fund coins with no pool

The LP fund's 0.5% arrives in coins (ELA, HTR, PEP and others) that may have no Keystead market pool to go into. It is **held as it is until that coin's pool opens**; the pool server never sells it. Pool openings: `liquidity-pool-and-market.md`.

### 3.4 Miner auto-LP (approved, deferred)

The opt-in option to put a share of mining payouts into the liquidity pool plugs in between payout and wallet, only for coins the market trades (`liquidity-pool-and-market.md`, Miner auto-LP option). Not built in this phase.

## 4. Startup and runtime safety checks

A merged coin set up wrong can lose every reward with no visible error, so a coin is merge-mined only while **all** of these pass. If one fails, **that coin is dropped from new jobs**, the other coins carry on, and an alert fires.

| Check | Fail state |
|---|---|
| The coin's node is reachable and fully synced (tip within N blocks of the best known peer tip, not in initial block download) | `Disabled(NodeNotSynced)` |
| The pool's payout wallet answers, and the pool-reward address is valid for that chain (format and network) | `Disabled(BadPayoutAddress)` |
| The dev fund and LP fund addresses for that chain are set and valid | `Disabled(FeeAddressMissing)` |
| Decimals and chain parameters in config match what the node reports | `Disabled(ParamMismatch)` |
| A regtest/testnet block passes the coin's adapter end to end (at first enable and after every upgrade) | `Disabled(AdapterSelfTestFailed)` |
| The template is younger than its limit | `Degraded(StaleTemplate)`, then disabled after a set time |

- **Every adapter is off by default.** A coin turns on only with an explicit config flag **and** every check green.
- **KSTD is never dropped.** If KSTD's check fails, the whole lane stops. One exception (owner, 2026-11-19): while the node refuses the lane's KSTD block only because consensus's 40% cap holds that algorithm back, the lane merge-mines its real parent alone instead of sitting idle, and carries KSTD again as soon as the node gives one. Those shares go to the parent's own PPLNS window, so they earn no KSTD. Any other KSTD failure still stops the lane.
- The dashboard shows each coin's state in plain words ("DOGE: paused, node is still syncing").
- **Reconciliation per coin,** as in custody: after each payout batch, the on-chain wallet balance must equal the ledger (owed + fees + float). On a mismatch, that coin's payouts halt and an alert fires.

## 5. Running it

- Each chain runs its own node; the parents need the most disk. Pruned nodes are fine where the coin's template and submit RPCs still work pruned (checked per coin).
- Node versions are pinned. When a coin upgrades, its adapter self-test must pass again before it is turned back on.
- Each node's RPC credentials are kept out of the repository and never logged.

## 6. Testing

- Unit tests: tree construction with 1, 3 and every slot filled; a chain-ID collision refused at config load; the coinbase size limit.
- Per-adapter tests against real testnet or regtest nodes for DOGE, PEP, ELA and HTR; FB when it is turned on.
- Property tests: the fee split and the miners' shares add up exactly to the reward for any amount and any decimals (99 / 0.5 / 0.5 per coin, dust to LP).
- Fault tests: a node goes down mid-job; an aux block is orphaned after being credited; a bad payout address at startup; a stale template. In every case the other coins keep mining and the failing coin's ledger stays correct.
- Reconciliation tests on every payout path, for every coin.
- An integration test where one share meets the KSTD and DOGE targets but not LTC's, and both aux blocks are accepted.
- A parent block found is always submitted (§2.4).

## 7. Adding or removing a coin

Adding: users ask, or the coin meets the listing bar (§1.2). Then the audit; the adapter, with its self-test passing on testnet; that chain's fund addresses set up as multisig, approved by the owner; turned on behind its flag with every check green; the first matured block watched before it is announced; the coin added to the wallet as send/receive only (trading needs its own decision under `liquidity-pool-and-market.md`).

Removing: stop putting it in jobs, let pending coinbases mature, pay out everything, then shut down its node. Ledger data is never deleted.
