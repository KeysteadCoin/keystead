# Decisions

Each file here is an ADR: one settled decision, numbered in order. Code and docs also cite decisions by number (`Open Decision #n`, `open decision #n`, `question #n`, or a `// DECISION #n` placeholder in code where a value waits on an answer). This page lists every such number used in the public tree, what it is about, and where it was settled.

Numbers 1 to 18 are the project's standing open decisions. Numbers from 20 up are later questions, asked as work reached them. A number refers to the same question wherever it appears.

## Standing open decisions (1–18)

| # | About | Status | Settled in |
|---|---|---|---|
| 1 | Mining algorithms | Settled: four algorithms, plus stake voting on mined blocks | ADR 0017 |
| 2 | Proof-of-stake inputs | Settled: on-chain inputs only; minimum stake and stake age | ADR 0007, ADR 0049 |
| 3 | Custody model | Settled: hot float and cold reserve. **Open:** the multisig threshold and key holders, and how the XMR and ETH/USDC cold reserves are held | ADR 0010; `docs/design/liquidity-pool-and-market.md` |
| 4 | Holding other chains' coins | Settled: BTC, ETH, XMR, LTC, DOGE, USDC, and SOL | ADR 0011, ADR 0016, ADR 0091 |
| 5 | Market type | Settled: a custodial AMM | ADR 0010 |
| 6 | Unique user identifier | Settled: a dedicated chat identity, never used on-chain | ADR 0037 |
| 7 | Dev fund and LP fund governance (key holders, threshold, LP tranches) | **Open** | – |
| 8 | Service-node parameters | Settled | ADR 0016, ADR 0049, ADR 0057, ADR 0075 |
| 9 | Monero merge-mining parameters | Settled | ADR 0061 |
| 10 | Miner scope | Settled | ADR 0016 |
| 11 | Staking details | Settled | ADR 0007 |
| 12 | Block voting and finality rules | Settled in direction; exact numbers specified with the implementation and reviewed | ADR 0017, ADR 0018, ADR 0077, ADR 0078 |
| 13 | Format-freeze items | Settled in direction; each specified in full and reviewed before the public testnet | ADR 0017, ADR 0053, ADR 0081, ADR 0114 |
| 14 | Wallet safety | Settled | ADR 0016, ADR 0019, ADR 0058, ADR 0085 |
| 15 | Multi-asset details | Settled | ADR 0016, ADR 0059, ADR 0060 |
| 16 | Market numbers | Settled | ADR 0016, ADR 0065, ADR 0089 |
| 17 | Explorer | Settled. **Open:** where the public explorer is hosted, decided near launch | ADR 0016 |
| 18 | The merged-mining pool | Settled. **Open:** when to add Fractal Bitcoin | ADR 0055, ADR 0099; `docs/design/merged-mining-pool.md` |

## Later questions

| # | About | Status | Settled in |
|---|---|---|---|
| 20 | Seed node addresses per network | Testnet's set; mainnet's open | ADR 0083 |
| 29–36 | Trade and market: swap lanes, the test network, the offer board, the KSTD opening window and depositor floors, depositors' fees | Settled | ADR 0089 |
| 37–39 | Sending limits across coins: one wallet-wide limit in US dollars, the price sources, and out-of-date prices (including switching the price feed off) | Settled | ADR 0090 (#11, #12) |
| 40 | SOL: the SLIP-0010 derivation code, and when SOL is built | Settled | ADR 0091 (#2, #7) |
| 43 | Where the swap watcher reads the Bitcoin mempool from | Built with the recommended option behind `DECISION #43`; **awaiting confirmation** | ADR 0117 (swap deadline gap and mempool watch) |
| 46 | The wallet's local history encrypted at rest | Settled | ADR 0122 |
| 47 | How deep a received BTC or LTC payment must be before it can be spent | **Open**; built with proposed values (Bitcoin 3, Litecoin 6) | – |
| 48 | ETH to addresses that hold code; an own account delegated to a contract (EIP-7702) | **Open**; ETH to such addresses is refused for now | – |
| 52–54 | The pool's PPLNS window, payout threshold and schedule, and who pays a payout's fee | Settled | ADR 0099 |
| 55 | Whether Trade shows the test market on test networks | Settled | ADR 0123 |
| 56 | The testnet team key for official channels | Settled | ADR 0101 |
| 57 | Mainnet's team key and relays | **Open** | – |
| 58, 59, 63–65 | Official channels: flooding, display names, votes, status, unread counts | Settled | ADR 0101 |
| 60–62 | The release key, update hosting, and the announcement keys | Settled | ADR 0100 |
| 66, 67 | App connections per IP on the seeds; reproducible release builds | Settled | ADR 0102 |
| 68 | How far back the Ethereum history lists USDC payments | **Open** | – |
| 70–75 | The KSTD opening window, mainnet's genesis time, finality caches, finality's outside review and the burn rule, relayed addresses, the helper node's key file | Settled | ADR 0109 |
| 76 | The dev and LP fund addresses on BTC testnet4 and LTC testnet | Testnet's set (one address per chain); mainnet's **open** | – |
| 77 | Dust change in the pool's BTC and LTC payouts | Settled: the LP fund bears it, up to 999 units per payout | ADR 0111 |
| 78 | Whether a helper node may start on mainnet before delegation opens | Settled: refused until delegation's start height is set | ADR 0105 (addendum, 2026-12-01) |
| 79 | May a swap claim or refund pay more than the fee guard near its deadline? | **Open** | – |
| 80 | How a maker tells a real swap accept from a copy | **Open**; duplicated keys are refused for now | – |
| 81, 82 | Bitcoin restore order; a Litecoin speed-up before mainnet | Settled | ADR 0117 (BTC restore order and LTC speed-up) |
| 87 | How XMR reaches Monero nodes on mainnet | **Open**; the recommended option built behind `DECISION #87`, off on mainnet | – |
| 89 | Pool choice, and the official mainnet pool's built-in details | Settled: a signed pool list in Simple mode; any pool with a pinned fingerprint in Advanced mode and `kstd-miner`; the official pool stays built into each release | ADR 0124 |
| 90 | What "circulating supply" means for listing sites | Settled: coins issued less the dev and LP funds' balances | ADR 0125 |
