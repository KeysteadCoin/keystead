# Prediction markets (DEFERRED)

Merged from the `PREDICTION_MARKETS.md` addendum on 2026-10-14. Decision: ADR 0014.

**Do not implement.** This is built only after the core system is complete, working and security-tested, and only when the owner says to start. Then: check this file against `docs/design/engineering-rules.md`, the ADRs, the spec and the code as built; propose a plan and a roadmap phase; and wait for approval.

## Review note (2026-10-14): extension field (resolved by ADR 0017)

**The owner chose to reserve extension points** (spec §10.7), so this feature can arrive as a soft fork. Design it within soft-fork limits. In particular, pay the 1% fee as ordinary outputs in market transactions, **not** folded into the coinbase dev/LP outputs. Changing amounts that old nodes check would be a hard fork.

The original review note follows.

The addendum asked for a reserved, versioned transaction type or extension field so this could ship later without a hard fork. That would not work with the format as built. The transaction version must be exactly 2, unknown output kinds are rejected, and trailing bytes are invalid, so old nodes reject anything new. Market state, claim transactions and folding market fees into the coinbase fund outputs would change consensus regardless. The recommendation is a planned hard fork with an activation height. Whether to reserve anything is listed under Open Decision #13 for the owner.


## Status: PROPOSED · deferred until after launch and security testing

## Summary
Prediction markets where **every question is answered by Keystead's own chain data**: staking ratio, per-algo block share, difficulty, transaction counts, and similar. Because the chain itself resolves every market, there is **no oracle**: no price feeds and no one reporting real-world results.

**Out of scope, permanently for this design:** markets on outside prices (BTC, ETH, etc.), sports, elections, or any real-world event. Those need an oracle and fall under US derivatives or gambling regulation. Don't add them, even as "templates for later."

## Legal gate (required before real money)
- Markets ship **disabled on mainnet** behind a feature flag. Testnet only until the owner explicitly enables them.
- Before mainnet, the owner gets a review from a lawyer familiar with CFTC rules. Even on-chain-only markets are still bets.
- Build a clean hook for KYC and region restrictions on market participation (not on the rest of the wallet), so it can be switched on if the legal review requires it.

---

## Market templates (no free-form questions)
Markets can only be created from a fixed list of templates. Each one resolves from deterministic chain data at a fixed height:

| Template | Example | Resolves from |
|---|---|---|
| Staking ratio | "Will eligible staked supply be ≥ 40% at block H?" | Staking state at H |
| Algo share | "Will RandomX mine the most blocks between H1 and H2?" | Block headers in the window |
| Difficulty threshold | "Will KawPow difficulty be ≥ D at block H?" | Difficulty at H |
| Activity (capital-weighted) | "Will blocks H1–H2 contain ≥ N qualifying transactions?" | Count of txs in the window that spend ≥ [A] KSTD of inputs aged ≥ [N_age] blocks |
| Service nodes | "Will there be ≥ N active service nodes at block H?" | Service-node registry at H |
| Active wallets (capital-weighted) | "Will ≥ N addresses be active between H1 and H2?" | Distinct addresses that sent ≥1 tx in the window spending ≥ [A] KSTD of inputs aged ≥ [N_age] blocks |
| Stakers | "Will there be ≥ N eligible stakers at block H?" | Staking state: distinct stakes meeting the min amount and min age at H |
| Online stakers | "Will ≥ N stakers vote between H1 and H2?" | Distinct solo stakers + service nodes whose committee votes were included in the window |
| New stakers | "Will ≥ N new eligible stakes appear between H1 and H2?" | Stakes that first became eligible (min amount + age) inside the window |
| Delegation share | "Will ≥ X% of eligible stake be delegated to service nodes at block H?" | Staking state at H |
| Staking APR | "Will the staking APR be ≥ X% in epoch E?" | The epoch's computed APR (already a consensus value) |
| Staking Reserve | "Will the Staking Reserve hold ≥ X KSTD at block H?" | Reserve balance at H |
| Merge-mining adoption | "Will ≥ X% of SHA-256 blocks between H1 and H2 be merge-mined?" | AuxPoW vs native proof type in headers. Same template for Scrypt, and for Monero-merged vs native RandomX |
| Algo lanes active | "Will ≥ 3 algos each mine ≥ 1 block in every 1,000-block window between H1 and H2?" | Block headers. Same rule that activates the 40% cap |
| Milestone timing | "Will block H (e.g. the first halving) be mined before date T?" | Median-time-past of block H. Long horizons only; see Manipulation rules |

Adding a new template is a spec change and needs owner approval.

### User-count templates: why they're defined this way
"How many people use Keystead" is the most interesting question and the easiest to fake. Each template above is defined so that faking it **costs real money**, and the size cap is tied to that cost:
- **Active wallets and Activity** count only transactions that spend at least [A] KSTD of coins that have sat unmoved for at least [N_age] blocks. Faking N wallets means holding N × A KSTD for the full age period, which is real locked capital, so the size cap must stay well below that cost.
  - **Fees are NOT a valid cost.** A miner can put its own high-fee transactions in blocks it mines and get 99% of the fee straight back, so a fee floor costs a miner almost nothing. Never define a template by fees paid.
  - Plain "addresses that sent a transaction" is **not allowed**: anyone can split dust across 10,000 addresses for almost nothing.
- **Stakers** is the strongest proxy for real users. Each fake needs the full minimum stake, locked for the minimum age.
- **Online stakers** is the on-chain stand-in for "wallets online." A vote only gets into a block if the staker (or its service node) was online when selected, so this is provable from the chain. It counts service nodes once each, not their delegators.

### Not allowed as templates
These can't be verified from the chain, so they would need an oracle or a trust-me report. They're excluded:
- Wallets or nodes "online right now," peer counts, connected wallet counts (P2P data that each node sees differently, and easy to fake by spinning up fake peers)
- Wallet downloads, app installs, website visits, social followers
- Anything a single participant can decide cheaply (see Manipulation rules)
- Anything measured by **fees paid** or **raw transaction counts**, since miners can recover the cost (see above)

### Never allowed: markets that pay for harming the network
No template may pay out when something bad happens, such as rejected blocks, reorgs, missed votes, chain stalls, a finality checkpoint failing, difficulty collapsing, or service nodes going degraded. A market like that pays people to attack the chain, because a big enough "yes" bet makes sabotage profitable. Every template must be one where the outcome is driven by the network growing or being used, not by it breaking.

### Never allowed: markets insiders control
No template may depend on anything the dev team or the multisig holders can move directly: dev fund balance, LP fund balance, dev-fund spending, or genesis/config parameters. The owner and key holders would be trading on outcomes they decide. Also exclude the custody pool's balances, since they're off-chain and controlled by the operator.

## Manipulation rules (consensus-enforced)
Some outcomes can be pushed by large participants: a whale can stake, and a pool can point hashrate at one algo. These rules keep that from being profitable:
- **Betting closes before measurement starts.** For window templates, betting closes at least [K] blocks before H1. For point-in-time templates, it closes at least [K] blocks before H.
- **No single-block or single-transaction questions**, such as "Will block X contain tx Y?" One miner could decide those for free.
- **Size cap per market,** scaled to how expensive the metric is to move. For example, a staking-ratio market's total pool is capped at [X]% of the stake it would take to move the ratio across the threshold. Document each template's cap formula in the spec.
- **Resolve only after finality.** A market resolves once a finality checkpoint covers the resolution height, so a reorg can never flip a payout.
- **Milestone timing uses median-time-past, with long horizons only.** Miners can shift block timestamps within the consensus limits, so "before date T" markets must resolve on median-time-past and be at least [M] days out, which makes a few minutes of timestamp drift irrelevant.
- **Early-network caution.** At launch, difficulty is low and one miner can cheaply dominate a lane, so mining templates (algo share, merge-mining adoption, lanes active) stay disabled until total network difficulty passes a threshold set in the spec.

## Mechanism: parimutuel pools (v1)
- Each market has a **YES pool** and a **NO pool**. Bettors add KSTD to either side. At resolution, the winning side splits the whole pot in proportion to what each bettor put in.
- This needs no market maker and no liquidity provider, and the market creator can't lose money. It's the simplest mechanism that's safe.
- The displayed "odds" are just pool ratios: `YES% = YES pool / total`.
- Later option, needing owner approval: an LMSR automated market maker for live trading in and out of positions, sharing infrastructure with the main market (Open Decision #5, the market type; ADR 0010).

## Fees
- **1% of the winning payout: 0.5% → dev fund, 0.5% → liquidity pool.** This is consistent with every other Keystead fee. Fold it into the existing coinbase dev/LP outputs of the resolving block, not extra outputs.
- If nobody bet on the winning side, every bettor is refunded in full with no fee.
- Integer fixed-point math only. Rounding dust goes to the LP output.

## On-chain lifecycle
1. **Create:** a market-creation tx with the template, parameters, close height, resolution height, and a creation bond of [B] KSTD. The bond is refunded at resolution and forfeited to the LP if the market is invalid.
2. **Bet:** a bet tx locks KSTD into the YES or NO pool. Only allowed before the close height.
3. **Resolve:** automatic. Every node computes the outcome from chain data once finality covers the resolution height. No one submits a result.
4. **Claim:** winners collect with a claim tx (same accrue-and-claim pattern as delegator rewards), so a resolving block never needs thousands of payout outputs. Claims never expire.

All market state lives in consensus state and must rebuild deterministically on reorg.

## Wallet UX
- **Advanced mode only at first.** Add it to Simple mode later only if it can be made truly clear.
- When it does reach Simple mode, show the question in plain words, current odds as a percentage, and "If you're right, you'd get about X KSTD," with the 1% fee shown before confirming.
- Always show "Bets are final. You can lose what you put in." on the confirm screen.

## Placement
```
crates/markets/     # templates, pool accounting, resolution logic (consensus-critical parts)
apps/wallet/        # "Predict" tab (Advanced mode)
```
Resolution logic is consensus code, so all determinism rules in `docs/design/engineering-rules.md` apply, and changes get an independent review.

## Testing
- Property tests: pool payouts always sum to the pot minus the fee, with dust accounted for; one-sided markets refund exactly.
- Every template resolves identically across nodes on a multi-node regtest, including across a reorg before finality.
- Negative tests: betting after close, resolving before finality, creating a market with an illegal close/resolution gap, exceeding the size cap.
- Simulation: a whale attempts to move the staking ratio to win a market. Confirm the size cap makes it unprofitable.

## Open questions (ask when the feature starts)
1. Values for K (close gap), X (size cap), B (creation bond), A and N_age (minimum aged coins for a transaction to count as activity), M (milestone horizon), and the difficulty threshold that enables mining templates.
2. Should market creation be open to everyone, or limited to a curated list at launch?
3. Should the parimutuel v1 ever be upgraded to LMSR, or stay simple?
4. Does Simple mode ever get the Predict tab?
