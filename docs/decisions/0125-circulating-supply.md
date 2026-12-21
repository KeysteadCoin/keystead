# ADR 0125: Circulating supply is coins issued less the dev and LP funds' balances

**Status:** decided (owner, 2026-12-17). Settles DECISION #90. Not consensus: a definition the public API publishes for coin trackers and listing sites.

## Context

- Listing sites (CoinGecko, CoinMarketCap and the like) read a circulating supply. The public API publishes one in `/v1/supply` and as a bare number at `/v1/supply/circulating` (`docs/design/public-api.md`).
- There was no premine: the genesis block pays nothing, so no team or investor allocation exists to exclude.
- Two balances are held by the project, not by holders: the dev fund and the liquidity-pool (LP) fund, each receiving 0.5% of every block reward, fee and staking reward at an address fixed in consensus.
- The Staking Reserve is budget not yet issued. It never counts as issued, under any definition.

## Options considered

- (a) Coins issued, less the dev fund's and the LP fund's balances.
- (b) Every coin issued.
- (c) Coins issued, less the dev fund only, counting the LP fund as market liquidity.

## Decision

**(a).** `circulating = total issued − dev fund balance − LP fund balance`, where:
- `total issued` is the node's minted coins (`getblockchaininfo.minted_units`): block and staking rewards paid out, never the Staking Reserve;
- each fund's balance is the node's `getfundinfo` total for the fund's consensus-fixed address, checked against this network's parameters.

Coins the funds spend (dev work paid, LP tranches deposited into the market's pools by a public multisig decision) become circulating as they leave the funds' addresses. If the funds ever held more than was issued, the API answers 503 rather than a negative or wrapped figure.

## Consequences

- `CIRCULATING_EXCLUDES_FUNDS` (`crates/explorer/src/api.rs`) is `true`, and the `provisional` marker comes off the API's answers and the docs page (`keysteadcoin.com/api`).
- The definition is published next to the number in every `/v1/supply` answer (`definitions.circulating`), and the funds' addresses stay public (`/v1/funds`).
- Revisit if the market opens with protocol-owned liquidity large enough that listing sites would reasonably count LP coins held in pools as circulating; that would be a second rule, not a change to this one.
