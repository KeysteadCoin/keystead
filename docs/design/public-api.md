# Public read-only API for keysteadcoin.com

Status: **contract for Code to build** (owner, 2026-11-01; strings, `sha256d` and `/supply` added the same day). Built as `kstd-public-api` (`crates/explorer`). Used by the website's Explorer and Mining pools pages (`site/explorer.html`, `site/pools.html`, `site/assets/live.js`). The pages are built against this contract and show "Can't reach the Keystead testnet" until it answers.

## Where it runs

- `https://api.keysteadcoin.com/testnet/v1/…` (mainnet later at `/mainnet/v1/`).
- A small read-only HTTP service next to a full node on a seed server, behind Cloudflare's proxy (orange cloud: it's ordinary HTTPS, unlike the seed P2P port).
- **Never expose the node's RPC.** The service reads the node over the local RPC or the store, and offers only the GETs below. It has no keys, no wallet and no write path.
- Limits: GET only; CORS `Access-Control-Allow-Origin: https://keysteadcoin.com`; responses cached a few seconds; per-IP rate limit; every path parameter validated before use; bounded list sizes.

## Conventions

- JSON. Amounts are **exact decimal strings in KSTD** (`"1234.5"`), never floats. **Hashrates and difficulties are decimal strings too** (owner, 2026-11-01): SHA-256's merge-mined rate (EH/s, about 3×10¹⁸) passes what a JavaScript number holds exactly (about 9×10¹⁵). Hashes are lowercase hex. Times are Unix seconds (block timestamps).
- `algo` is one of `sha256d`, `scrypt`, `randomx`, `kawpow`: the code's own names (owner, 2026-11-01).
- Basis points (`_bp`): 100 = 1%.
- Not found: HTTP 404 with no body needed. Input that isn't a valid height, hash or address: HTTP 400, refused before the node is asked. The node unreachable: HTTP 503 `{ "error": "node unavailable" }`.
- `/tx` and `/search` find transactions waiting to be mined and, on a server started with `--index <file>`, mined transactions; `/address` needs the index too (ADR 0110). Without it, a mined transaction and every address answer 404. The index is a SQLite file next to the API, built from the node's blocks over RPC, followed through reorganisations and cancelled blocks, and rebuilt from the chain if lost. It can be a few seconds behind the node, so a transaction just mined may answer 404 for a moment. A transaction only in a block whose transactions were cancelled did not happen, and isn't found.

## Endpoints

### `GET /summary`
```json
{ "height": 4321, "time": 1793560000, "finalized_height": 4300,
  "supply": "21579.5", "staked": "6200", "apr_bp": 1240,
  "lanes": [ { "algo": "randomx", "hashrate_hps": "1210000", "difficulty": "3400", "share_bp": 2600 } ] }
```
- `hashrate_hps`: estimated network hashrate per lane (from recent blocks' work and times).
- `share_bp`: the lane's share of the last 100 blocks.
- `staked`, `apr_bp`: omit before staking starts.
- `total_staked`, `stake_count`, `validator_count`: always (as `/stake`), so the stake locked shows before voting starts.
- `supply`: coins issued so far, the same figure as `/supply`'s `total`.

### `GET /supply`
```json
{ "height": 4321, "total": "21579.5", "circulating": "21438.5", "max": "21000000",
  "staking_reserve": "812.25", "dev_fund": "70", "lp_fund": "71",
  "circulating_rule": "total_less_funds",
  "definitions": { "max": "…", "total": "…", "circulating": "…", "staking_reserve": "…", "dev_fund": "…", "lp_fund": "…" } }
```
- `total`: coins issued so far (the node's minted coins). The Staking Reserve is budget not yet issued: shown apart, never in `total` or `circulating`.
- `circulating`: `total` less the dev fund's and LP fund's balances (ADR 0125; `circulating_rule` `"total_less_funds"`, `CIRCULATING_EXCLUDES_FUNDS` in `api.rs`).
- `dev_fund`, `lp_fund`: each fund's balance, from the node's `getfundinfo`, checked against the address this network's parameters fix (else 503), as `/funds` does.
- `definitions`: what each figure means, in plain words, so a listing site needn't guess.
- Funds holding more than `total` can't be right: 503.

### `GET /supply/total` and `GET /supply/circulating`
`total` and `circulating` as a bare decimal in `text/plain` (`21579.5`), for listing sites such as CoinGecko and CoinMarketCap.

### `GET /stats`
The figures coin trackers and listing sites read, in one answer (added 2026-12-17):
```json
{ "network": "testnet", "height": 4321, "best_block_hash": "<64 hex>", "best_block_time": 1793560000,
  "avg_block_secs": "60.25", "avg_block_window": 100, "target_block_secs": 60,
  "lanes": [ { "algo": "sha256d", "difficulty": "<string>", "hashrate_hps": "<string>", "share_bp": 2500 } ],
  "total_staked": "6200", "stake_count": 12, "voting_active": false, "apr_bp": null,
  "finalized_height": 4300 }
```
- `avg_block_secs`: the tip's time less the time of the block `avg_block_window` (100, fewer near genesis) below it, over that count, to two decimals (integer math). `null` at genesis.
- `lanes`: the same figures as `/summary`'s.
- `apr_bp`: null until voting is in force. `finalized_height`: null before finality.
- The node's best block and the walked tip must agree, else 503 (a block arrived between the two calls; the next request asks again).

## Compatibility aliases (added 2026-12-17)

Paths other explorers use, for coin trackers that probe them. They sit under the network's root, not `/v1`: `https://api.keysteadcoin.com/testnet/api/...`. Only these; any other `/api/` or `/ext/` path is 404, so no tool reads a figure we can't give truthfully.

| Path | Style | Answer |
|---|---|---|
| `/api/getblockcount` | Iquidus | the tip's height, bare (`text/plain`) |
| `/api/blocks/tip/height` | Esplora | the same |
| `/api/blocks/tip/hash` | Esplora | the tip's hash, bare lowercase hex |
| `/api/getdifficulty` | Iquidus | JSON object, each lane's difficulty by algorithm (`{"sha256d": "…", "scrypt": "…", "randomx": "…", "kawpow": "…"}`); with `?algo=<name>` that lane's alone, bare |
| `/api/getnetworkhashps` | Iquidus | the same for each lane's estimated hashrate. There is no single network total: the lanes hash different functions, so adding them means nothing |
| `/ext/getmoneysupply` | Iquidus | coins issued (`/supply/total`), bare |

`algo` is the only query parameter, once, and one of the four names; anything else is 400.

## Not launched yet

A testnet server started with `--mainnet-not-launched` also answers mainnet's paths (`/mainnet/v1/...`, `/mainnet/api/...`, `/mainnet/ext/...`) with 404 and, for JSON routes, `{"error": "not launched", "network": "mainnet", "message": "…"}`; for the bare-number routes the text `mainnet not launched yet`, never a number. Malformed input is still 400 and unknown paths still 404. The node is never asked. Remove the flag when mainnet's own API runs at genesis.

## Caching and rate limits

- `Cache-Control: public, max-age=N`, and the server reuses its own answer for the same time: 30 s (`--stats-cache-secs`) for `/stats`, `/supply`, `/supply/total`, `/supply/circulating` and the aliases; 5 s (`--cache-secs`) for everything else. Errors other than 404 are never cached.
- 60 requests a minute per client (an IPv6 client by its /64), in a token bucket; past it, 429 with `Retry-After: 60`.

### `GET /blocks?limit=N&before=H`
Newest first: `[ { "height", "hash", "algo", "tx_count", "time" } ]`. `limit` 1–100 (default 15); `before` lists blocks below height `H` (default: from the tip; `before=0` is an empty list), so history pages back by passing the last height shown.

### `GET /block/{height}` and `GET /block/{64-hex hash}`
```json
{ "kind": "block", "height", "hash", "parent_hash", "time", "algo", "difficulty": "<string>",
  "size": bytes, "confirmations", "final": bool, "cancelled": bool, "votes": 0–5,
  "reward": "<coinbase total>",
  "miner_outputs": [ { "address", "amount", "role": "payout"|"dev_fund"|"lp_fund" } ≤ 200 ],
  "tx_count", "txids": [ … ≤ 200 ],
  "txs": [ { "txid", "kind": "coinbase"|"standard", "amount": "<outputs total>", "fee": "<string>"|null } ≤ 200 ] }
```
- From the block itself (the node's `getblock`), so it needs no index. A hash off the active chain is 404.
- `reward`: everything the coinbase pays (the PoW subsidy, fees and stakers' vote rewards). `miner_outputs` are its outputs; `role` marks the two funds' 0.5% outputs, recognised by the funds' addresses in this network's parameters.
- `cancelled`: the next block's votes cancelled this block's transactions (ADR 0008): they did not happen.
- `fee` of a payment needs the index (what it spent); `null` without it, or while the index is behind.

### `GET /tx/{txid}`
```json
{ "kind": "coinbase"|"standard", "txid", "block_height": number|null, "block_hash": string|null,
  "time": number|null, "confirmations", "final": bool,
  "inputs": [ { "txid", "vout", "address", "amount" } ≤ 200 ] | null, "input_count",
  "outputs": [ { "n", "address", "amount", "kind": "pay"|"stake"|"unbonding"|"data"|"extension" } ≤ 200 ],
  "output_count", "fee", "size": bytes|null }
```
- A mined transaction comes from the index; one waiting to be mined from the node's mempool, with `block_height`, `block_hash`, `time`, `size`, `inputs` and `input_count` null (the mempool entry doesn't give them), and outputs without `kind`. A data output's `address` is null.

### `GET /search/{64-hex}`
A block hash or a transaction ID: the block shape above, else the `/tx` shape. A block has `"kind": "block"`.

### `GET /address/{address}?limit=N&before=C`
```json
{ "kind": "address", "address", "balance", "total_received", "total_sent", "tx_count",
  "txs": [ { "txid", "height", "time", "amount" } ], "next": "<cursor>"|null }
```
- `limit` 1–100 (default 25). `txs` newest first; `next` is the cursor for the following page (`before=next`), null on the last. A cursor is `H` (transactions in blocks below height `H`) or `H-P` (also those before position `P` in block `H`).
- `total_received` and `total_sent` count every coin paid to and spent from the address, change sent back to itself on both sides; `balance` is their difference. Only coins the address holds count (pay, stake and unbonding outputs), as the node counts them: an extension output naming its lock is anyone's to spend (ADR 0047) and a data output pays no one.
- Cost: an address's answer reads its whole history (two sums and a grouped list), so a fund address, paid in every block, costs more as the chain grows. Fine for the testnet; before mainnet, keep per-address totals in the index as blocks are added.
From the index (ADR 0110; 404 without one, or for an address no transaction has touched). `balance` counts every coin the address holds, stakes included; `amount` is the transaction's net change to the address, negative for coins spent (`"-1.5"`). Mined transactions only: one waiting to be mined shows once it is in a block. Known gap: stake burned by finality evidence leaves without a spend, so it still counts in `balance`.

### `GET /pools`
`[ { "name", "official": bool, "fee_bp", "min_payout", "miners", "blocks_24h", "last_block_secs", "hashrate": { "randomx": "<hps string>", "kawpow": "<hps string>" }, "workers": { "randomx": <count>, … }, "stratum": { "randomx": "stratum+tcp://…", "kawpow": "…" } } ]`
- The official pool's figures come from `kstd-pool`'s read-only stats endpoint. `blocks_24h` counts its blocks among the last 1,440 (about a day at 60-second blocks). `last_block_secs` is when it last found a block that wasn't orphaned (Unix seconds; null before its first). `workers` counts distinct `address.worker` logins per lane among the last 10 minutes' shares; `miners` stays the count of distinct payout addresses.
- A pool whose stats can't be read is still listed, with nulls for its figures.
- Only pools the project has checked are listed. A community pool is added by a reviewed config change, never by self-registration.

### `GET /stake`
```json
{ "total_staked", "stake_count", "validator_count", "eligible_staked", "voting_active": bool,
  "apr_bp": number|null, "min_voting_stakes", "voting_starts_height" }
```
- `validator_count`: stakes old enough to be drawn for a block's committee. `apr_bp` is null until voting is in force (at least `min_voting_stakes` eligible stakes, from `voting_starts_height`).

### `GET /funds`
```json
{ "height",
  "dev_fund": { "address", "balance", "spendable", "total_received": string|null },
  "lp_fund":  { "address", "balance", "spendable", "total_received": string|null },
  "block_subsidy", "block_reward", "staking_budget", "fund_share_bp": 50,
  "halving_interval", "next_halving_height", "blocks_to_halving",
  "issued", "max", "issued_pct": "0.0690", "staking_reserve" }
```
- The funds' addresses come from this network's consensus parameters, never from config; the node's `getfundinfo` must name the same addresses or the answer is 503. `total_received` needs the index (null without it).
- `block_subsidy` is the next block's new coins; `block_reward` its 70% paid through the coinbase (before fees, and before any scaling by votes while voting is in force); `staking_budget` the other 30%.
- `issued_pct`: coins issued as a percentage of the maximum supply, to four decimals (integer math).
- `staking_reserve`: the unissued Staking Reserve (yield above the 35% ceiling, kept to top it up to 1%), as `/supply` gives it; not part of `issued`.

### `GET /network` (planned, not built: post-launch, owner spec 2026-12-09)
The Network page (`site/network.html`) reads it already and shows "not published yet" while it answers 404. Totals only:
```json
{ "window_secs": 86400,
  "nodes": { "total": 60, "community": 57, "founder": 3, "reachable": 9, "seeds": 2 },
  "countries": [ { "code": "US", "count": 21 }, { "code": "other", "count": 12 } ],
  "versions": [ { "version": "0.2.3", "share_bp": 6100 }, { "version": "other", "share_bp": 400 } ],
  "active_wallets": { "addresses_30d": 412, "unspent_stakes": 34 },
  "finality": { "signing_bp": 8800 } }
```
- `nodes`: distinct full nodes that told any seed during the UTC day `day`, each counted once (not by IP): `community` (everyone but the project), `founder` (the project's own servers, by their public addresses; in no country), `total` both; `reachable` (community nodes a seed could connect to from outside: its dial-back worked). `seeds`: how many seeds' counts are combined.
- `countries`: community nodes only. ISO 3166-1 alpha-2 codes; any country under 3 nodes is folded into `"other"` by the server (the page folds again). Never anything finer than a country, never an address or a node list.
- `versions`: each release's share of counted nodes; `"other"` for anything unrecognised.
- `active_wallets`: from chain data only (also to be added to `/summary`): addresses with a transaction in the last 30 days, and unspent stakes (the post-launch trigger definition).
- `finality.signing_bp`: share of finality weight that signed the latest checkpoint.
- Open before building (owner): how a node is identified for counting (no stable node identity exists today; a daily-rotating one is proposed), how the seeds combine counts without sharing addresses (HyperLogLog sketches proposed), the GeoIP database, and a "don't count me" setting.

## Tests

Shape tests for every endpoint against a regtest node; hostile path parameters (too long, wrong characters, path traversal) refused before reaching the node; list limits enforced; no endpoint reachable with a method other than GET. The aliases, the mainnet answers, both cache times and the rate limit have their own tests (`crates/explorer/tests/api.rs`); the paths and query parameters are fuzzed (`fuzz/fuzz_targets/public_api_route.rs`, and a small deterministic version with every test run).
