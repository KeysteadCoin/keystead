# ADR 0126: Block 1 carries the drand signature for the genesis time

**Status:** decided (owner, 2026-12-20). Consensus change: the owner's final sign-off follows a clean separate review. Mainnet only; testnet and regtest are unchanged.

## Context

- The genesis block (hash, and its time, 2026-12-24 17:00:00 UTC) is public days before launch: the release that carries it is published in advance, as the fair-launch proof requires.
- The pre-mine simulation of 2026-12-20 (real consensus code, mainnet parameters) showed that anyone can mine a private chain on it in those days, stamp every block just after 17:00:00 (honest nodes accept blocks up to 360 s ahead of their clock, and over 2,000 blocks fit), and release it at 17:00. Every honest node switches to it:
  - early on every block adds the same work in fork choice, so the longest such chain wins;
  - the attacker takes every early block (about 50 to 300), and leaves each lane's difficulty hundreds to hundreds of thousands of times its start;
  - nothing lowers difficulty as time passes, so honest miners then wait hours (an attacker with 1% to 10% of the expected launch hashrate) to months (one consumer rig per lane: Scrypt about 66 days);
  - nothing else stops it: stake votes and the timed-out-block rule start at block 20,160, there is no checkpoint, and the 40% cap is never broken by an attacker spreading blocks over the four lanes.

## Decision

Block 1's coinbase ends with one Data output holding the drand **quicknet** signature for **round 35109412**, published at 1798131600 = 2026-12-24 17:00:00 UTC, mainnet's genesis time (`docs/spec/consensus.md` §7 rule 8). Block 2 onward build on block 1, so no chain from this genesis can exist before 17:00:00. Fork choice, difficulty, the header and every other rule are unchanged; so are the genesis block, its hash and the fund locks.

- **Verification:** BLS12-381 with blst's `min_sig` (signatures on G1, keys on G2; the same audited library and version finality uses through `min_pk`), the drand chain's group key and round fixed in `Params::launch_beacon` (`crates/consensus/src/beacon.rs`). Deterministic and offline: no node needs the network or its clock to check block 1.
- **Hard-coded drand values**, from `https://api.drand.sh/52db9ba70e0cc0f6eaf7803dd07447a1f5477735fd3f661792ba94600c84e971/info` (checked 2026-12-20): chain hash `52db9ba70e0cc0f6eaf7803dd07447a1f5477735fd3f661792ba94600c84e971`, group key `83cf0f2896adee7eb8b5f01fcad3912212c437e0073e911fb90022d3e760183c8c4b450b6a0a6c3ac6a5776a2d1064510d1fec758c921cc22b0e17e63aaf4bcb5ed66304de9cf809bd274ca73bab4af5a6e9c76a4bc09e76eae8991ef5ece45a`, genesis 1692803367, period 3 s, scheme `bls-unchained-g1-rfc9380`. Round `r` is published at `1692803367 + (r − 1) × 3`; 35109412 falls exactly at 1798131600.
- **Getting the signature (node, not consensus):** a node asked for block 1's template (a miner, a pool's node) fetches the round from the drand mirrors once it is due (every 3 s for the first two minutes, then every 10 s); a node that doesn't mine never contacts drand (`api.drand.sh`, `api2.drand.sh`, `api3.drand.sh`, `drand.cloudflare.com`), keeping it only if it verifies; `setlaunchbeacon <hex>` gives it by hand, and `getlaunchbeacon` says where it stands. Until a node has it, block 1's template refuses with "waiting for the launch beacon", which every miner treats as a wait: the wallet's built-in miner, `getblocktemplate` (the official pool's CPU and GPU lanes, `kstd-miner`) and `createauxblock` (the ASIC lanes). Every other node only receives block 1 and checks it.
- **Light clients (review M1):** a light wallet follows headers, so it checks block 1 itself before following any branch: it fetches the branch's block 1 from its servers (checked against its header), runs the same check (`validate::block_one_carries_launch_beacon`) and marks block 1 invalid if it fails, so a pre-mined header chain is never followed, however much work it has. A branch through a header marked invalid is no longer kept as the most-work header either, so a lighter honest chain is synced and followed instead of the client waiting at genesis.
- **The explorer** shows the beacon in block 1 as "launch beacon" with its drand round and signature, not as a payout.

## Consequences

- **The pre-mine is impossible:** block 1 can't be made before 17:00:00. It also shows the public that nobody, the founder included, mined before launch.
- **Launch depends on drand at 17:00:** if no mirror answers, block 1 waits; a round, once produced, is the same from any mirror and can be pasted in from anywhere (`setlaunchbeacon`), and drand fills in missed rounds after an outage, so an outage delays the start, no more. Only quicknet ending for good would need an emergency release.
- **What remains:** a miner with more hashrate than everyone else from 17:00 on can still race the honest chain (a majority-hashrate attack). Founder and pool hashrate at launch is the practical defence. Lanes with no difficulty easing when hashrate leaves are post-launch design work (mainnet checklist 8.12).
- **Format:** no change to the block, header or transaction formats: the Data output already exists (at most 80 bytes; this one is 48). No existing chain data changes: mainnet has none yet.
- **Tests:** a real quicknet round as the vector (`crates/consensus/src/beacon.rs`); block 1 with the beacon, without it, wrong, misplaced, paid, locked, and in other blocks (`crates/consensus/tests/chain.rs`); every miner's path waiting and then mining block 1, the signature fetched from the real mirrors (ignored without the internet) or pasted by hand, and an offline node verifying block 1 and refusing it without the beacon (`crates/node/tests/launch_beacon.rs`); the official pool's ASIC lane finding block 1 (`crates/pool/tests/asic.rs`); a light wallet following the honest chain with the beacon and never a heavier chain without it (`crates/light/tests/light.rs`).
