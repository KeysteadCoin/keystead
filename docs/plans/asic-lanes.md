# ASIC lanes: SHA-256d and Scrypt through AuxPoW, before the public testnet

Owner's go-ahead 2026-11-08: build all of it before the public testnet restart. The restart waits until it lands, with an independent review (the pool is custody) and its own gate run.

**Consensus is not changed.** Everything here produces proofs that the existing `crates/consensus/src/auxpow.rs` (`AuxPow::check`) accepts, and blocks the node accepts as they are. Nothing in `crates/consensus` changes. If a step would need a consensus change, it stops for sign-off.

## Parts

### 1. The node's aux-mining RPC for external pools

The node already has `createauxblock <address> [algo]` and `submitauxblock <hash> <auxpow>`. Added:

- **HTTP Basic auth** (what NOMP, yiimp and MiningCore send), next to Bearer. The password is the cookie token or the `--rpc-password-file` password; any user name. Still localhost only.
- **`--rpc-password-file`**: a fixed password (at least 32 characters) so pool software keeps working across node restarts. The cookie stays random per start.
- **`--auxpow-algo sha256d|scrypt`**: the algorithm `createauxblock <address>` and `getauxblock` use when not given one. Dogecoin's `createauxblock` takes only an address, so a Scrypt pool would otherwise get SHA-256d blocks.
- **`getauxblock`** (Namecoin's form): no arguments creates a block paying `--aux-address`; `<hash> <auxpow>` submits. The node holds no key.
- **Templates kept per payout address**: each address keeps its own few templates, so one pool's polling can't push out another's (a block found on an evicted template would be lost). Bounded in total.
- `submitauxblock` says why a proof was refused.

### 2. Stratum for ASICs in `kstd-pool`

Stratum v1 in Bitcoin's form, one port per lane: `mining.subscribe` (extranonce1, extranonce2 size), `mining.authorize` (`<KSTD address>.<worker>`), `mining.configure` (BIP310 version rolling), `mining.set_difficulty`, `mining.notify`, `mining.submit`. Scrypt pools use the same messages, with difficulty scaled by 65,536. Every line is hostile input (bounded, typed, fuzzed: a new fuzz target).

### 3. Jobs: standalone parent (A) and real parent (B)

- **A, standalone:** the pool builds a Bitcoin-format coinbase and header carrying only KSTD's commitment. `auxpow.rs` doesn't look at the parent chain, so these proofs are valid. ASICs earn KSTD only.
- **B, real parent:** SHA-256d on **BTC testnet4**, Scrypt on **LTC testnet**, from each parent node's `getblocktemplate` (segwit, and MWEB on Litecoin). One share can make a KSTD block, a parent block, both or neither. Each is submitted to its own chain, and a parent block is never withheld (`docs/design/merged-mining-pool.md` §2.4).
- Both: a chain tree of 8 slots, with KSTD in `expected_slot(nonce, 0x4B53, 3)` (ADR 0055). The commitment in the coinbase script is: height push, marker, the reversed root, the tree size, the nonce, then the extranonces, then a 4-byte tag of its own for each sending of a job to a machine (every byte under 0x40, so it can never spell the marker; the ASIC hour of 2026-12-20: a job re-sent under a new id must be new work, or machines send the same shares twice), then the pool tag `/kstd-pool/`.

### 4. Shares, vardiff, proofs

The pool rebuilds the coinbase, merkle root and 80-byte header, then hashes it (SHA-256d or scrypt). Duplicates, stale jobs, ntime outside its window and version bits outside the mask are refused. Vardiff runs per session, aiming at one share every 10 to 15 seconds within bounds. The pool builds `auxpow::AuxPow`, runs `AuxPow::check` before submitting, then calls `submitauxblock`.

### 5. Parent coins (B; the official pool's fee and payouts in full, `docs/design/merged-mining-pool.md` §3–§4, ADR 0099)

A PPLNS window per coin. Maturity is read from each chain. The 1% split goes to each chain's fund addresses, which are multisig or cold addresses made by the owner (`// DECISION` placeholders until given). Payouts are signed with a BTC or LTC testnet hot key made by the owner on the pool machine, through `crates/btc`. `reconcile` runs per chain. Startup and runtime safety checks: a parent that fails is dropped from jobs; KSTD never is.

### 6. Parent nodes

`bitcoind -testnet4` and `litecoind -testnet` run on **seed1** with `kstd-pool` (owner, 2026-11-08). They use release binaries with checked signatures, are pruned, have RPC on localhost only, and run as systemd units.

### 7. Wallet

Mine → Join a pool gets a collapsed Simple-mode section, "Have a mining machine (ASIC)?". It shows the SHA-256 and Scrypt stratum addresses, the user name (your KSTD address `.worker`), the password `x`, the difficulty and the lane's pool stats, with the jargon explained inline. Advanced mode shows the full config. ASICs are other hardware: the wallet shows how to connect them and never drives them. Parent-coin balances and payout addresses show on the pool screen.

### 8. Tests

- **AuxPoW round trip:** pool-built proofs, A and B, both algorithms, trees of 1 and 8, version-rolled, go through Namecoin's encoding, KSTD's encoding and `check`. Includes a proptest.
- **Regtest end to end:** a simulated ASIC on Bitcoin stratum produces a share, the node accepts the KSTD block, for both algorithms, then with all four lanes on one pool. B adds real `bitcoind`/`litecoind` in regtest: one share, both blocks.
- **Negative cases:** stale job, duplicate, bad version bits, wrong extranonce2 size, evicted template.
- **Payouts and reconcile** across all lanes and coins: on-chain balance == ledger.
- **By hand:** `cpuminer-multi` as a stand-in ASIC against the testnet pool.

## Estimate

A: 10 to 12 working days. B on top of it: 18 to 22. Overlap: about 2. **Total about 26 to 32 working days, about 6 weeks**, plus the gate run. The biggest risk is Litecoin's MWEB in parent blocks.

## Known effects, not consensus changes

- One real ASIC is far above testnet's SHA-256 limit. LWMA climbs over a few dozen blocks, so expect a burst. The 40% cap refuses the extra blocks once it is on, and the 600-second escape covers the ASIC leaving.
- Pool software that uses the old commitment without a marker, a coinbase not at index 0, or a chain tree deeper than 30 levels won't validate. That's documented, not changed.

## Status

- **Part 1 (node RPC): done** (`f2b9327`).
- **Parts 2 to 4, A (standalone parent): done** (`a5ddb5f`, `f381099`). `tests/asic.rs` runs against a real regtest node: a simulated machine finds SHA-256d and Scrypt blocks the node accepts, and vardiff moves a fast machine up.
- **Part 7 (wallet): done for A.** Mine → Join a pool → "Have a mining machine (ASIC)?" is collapsed. It shows each lane's address, the worker (this wallet's address plus a machine name), the password, the starting difficulty and the pool power, each explained in place. Advanced mode adds the machine name, the protocol, version rolling, the lowest difficulty and vardiff's aim. **Not in the prototype** (ADR 0094): built to `ux-guide.md`, for the owner to check.
- **Fuzzing:** `pool_asic_stratum` added.
- **For the owner:** the slot numbers in the original merged-mining design notes didn't match Namecoin's formula. In 8 slots at nonce 0: KSTD 5, DOGE 0, PEP 1, BELLS 6, ELA 6, FB 2 (as ADR 0055 gives them). No two coins in one lane collide. Corrected: `docs/design/merged-mining-pool.md` §2.3 gives these figures.
- **B1, real parent templates and blocks: done** (`3b3f470`).
- **B2, real parents in the lanes and a parent ledger: done** (`e2f348e`).
- **B3, payouts in BTC and LTC: done** (`1bcfc7b`). The fund addresses on each chain: one per chain on testnet (owner, 2026-11-19); mainnet's are still open.
- **Proven against real nodes** (`tests/asic_parents.rs`, Bitcoin Core 32.1 and Litecoin Core 0.21.5.8 on regtest): one share is a parent block the parent node accepts and a KSTD block `kstd-node` accepts. For Litecoin that includes the first MWEB block. The reward is credited after 100 parent blocks, and the pool's payout is accepted by the parent node, with the miner receiving exactly what the batch paid.
- **For the owner:** BTC testnet4 payouts won't show in the Keystead wallet, because its BTC on testnet is signet, and signet can't be a merged-mining parent (its blocks need the signet operator's signature). LTC testnet payouts will show: the wallet's LTC testnet is the same network.
- **Parent nodes on seed1 (2026-11-08/09 UTC):** `tools/seed-node/parents.sh` runs Bitcoin Core 32.1 on testnet4 and Litecoin Core 0.21.5.8 on testnet, pruned, capped at 900 MB each. Measured first: 4 GB, 1 CPU, about 1.1 GB free with the RandomX miner (2.1 GB) running; the miner keeps running at idle priority. Both started syncing.
- **Wallet, B (2026-11-08):** the ASIC password is filled with the wallet's Bitcoin and Litecoin addresses (`btc=…,ltc=…`, each only when that coin is on), each lane says which test coin it also mines, and Mine shows "Held for you by the pool" (KSTD and the parent coins: maturing, owed, being paid), from the pool's new `GET /miner/<address>`, never added to the balance. It asks about the wallet's 4 newest receive addresses, since the address a machine was set up with moves on once it is paid.
- **Independent review of part B (2026-11-09) and fixes:**
  - **High:** a mining login's password could set anyone's BTC/LTC payout address. Now addresses come only in a message signed by the KSTD key (`POST /miner/<address>/addresses`, time strictly increasing). The wallet links them after the user approves the text, and the machine password is unused.
  - **Medium:** `/miner/` amounts let anyone tie a KSTD address to a BTC/LTC one. Parent figures now need the miner's read token.
  - **Medium:** `unsend` then `pay` could pay a plan twice. A resend now spends the first send's coins, and a sent plan can't be released.
  - **Lows:** dust change, fund parts under dust, unchecked ledger load and plan-number wrap, one-way reconcile, the found-block cap, and Windows key-file permissions.
  - **Left as notes:** `base_units` reads RPC amounts as doubles (exact for any real coin amount, not provably so above about 33.5M coins); `paid` accepts one confirmation; credit is never revisited after a reorg deeper than 100 blocks; stats requests are single-threaded.
- **Re-review of the fixes (2026-11-09) and fixes:**
  - **M1:** a plan set aside by `unsend` and then mined was stuck. Earlier txids are now kept, and `paid` accepts the plan once its coins are spent.
  - **M2:** the registration endpoint could be flooded. It now takes known miners only, with per-miner and global rate limits, and a registration that can't be saved is undone.
  - **L1:** a quiet pool refused payouts over dust change. Dust now goes to the fee from the LP fund's part.
  - **L2:** the dialog's privacy text was too strong for plain HTTP. It now says the link travels unencrypted.
  - **L3:** links are bound to the pool by its KSTD address.
  - **Info:** an unrecorded found block is logged; `pool-links.json` is written atomically and owner-only; "Linked" is checked with the pool.
  - **Still open:** TLS for the pool's stats port before mainnet.
- **Second re-review (2026-11-09):** M1, M2, L1, L2, L3 and the info items confirmed fixed; no High or Medium. Its findings, and what was done:
  1. A replayed message used up the miner's minute: the age check now comes before the rate limit.
  2. One person could hold the whole 30-a-minute limit: limits are now per kind of miner (first-time, registered before, owed something).
  3. `paid`'s logic had no test that always runs: it is now `parent_payout::paid_ready`, unit-tested.
  4. Dust is taken from the LP fund rather than paid to it: kept (the alternative stalls quiet pools' payouts), wording corrected; the owner confirmed it (ADR 0111).
  5. A plan resent with extra coins by the old build could stick: `paid` and `owed_on_chain` now go by the coins every send shares.
  6. `paid` took one confirmation: it now needs the mined send 6 blocks deep.
  7. An uppercase pool address would block linking: the pool refuses to start with one.
  8. A failed save in the wallet after the pool took the link: the message now says to link again in a minute.
- **Full gate passed 2026-11-11 on `4968506`** (needed because the pool is custody and B3 handles keys): every fuzz target (29, 10 minutes each in WSL, no crashes), the sanitizers (ASan+UBSan and TSan, no reports) and the pentest features (node, light, relay, chat-sync, sol).

## Notes for B: Litecoin's MWEB (read from Litecoin Core's source, 2026-11-08)

- `getblocktemplate` must be called with `"rules": ["segwit", "mweb"]`; it refuses otherwise. When the template has an MWEB block, the result's `mweb` field is that block's own serialization, in hex (`rpc/mining.cpp`).
- The `transactions` array is the block's `vtx` without the coinbase, so the HogEx transaction (always last when there is MWEB data) comes with it, and goes into the Merkle tree by its txid like any other transaction.
- A block for `submitblock`: the header, the transactions (coinbase first, HogEx last), then, because the last transaction is HogEx, `MWEB::Block` written through `OptionalPtr`: a `0x01` byte, then the MWEB block, which is the template's `mweb` hex (`primitives/block.h`, `mweb/mweb_models.h`, `serialize.h`). **Confirmed 2026-11-08** by `litecoind` 0.21.5.8 itself: `crates/pool/tests/asic_parents.rs` has the pool mine Litecoin regtest's first MWEB block (HogEx with a peg-in, the `0x01` and MWEB tail), and `litecoind` accepts it.
- None of this touches KSTD: `auxpow.rs` sees only the parent coinbase (non-witness), its branch and the 80-byte header. A mistake here loses an LTC block, never a KSTD one.
