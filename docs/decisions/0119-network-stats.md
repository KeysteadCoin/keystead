# ADR 0119: Network stats without tracking

**Status:** accepted (owner, 2026-12-09). Design: `docs/design/network-stats.md`. Built on `feat/network-page`; not deployed. A post-launch feature the owner chose to start early. Separate review of the privacy handling and the P2P change pending.

## Decision

- **Node identity:** a random 16-byte ID per UTC day, never derived from anything. It is kept in the data folder until the day ends, so a restart the same day counts once (owner, 2026-12-10); the next day's replaces it and turning stats off deletes it. A permanent ID would let anyone a node talks to follow it across addresses.
- **Who is told:** `Stats { day_id, release }`, protocol 31, is sent only to the node's own seed servers, once a day each. A node that told no seed that day makes one short visit, which closes after the seed's `Pong`.
- **Combining:** each seed hashes IDs into HyperLogLog sketches (precision 12, about 1.6% error), one each for the total, per country and per release. The API host pulls each seed's previous-day file and merges them, so a node seen by several seeds counts once. Seeds share nothing with each other.
- **Countries:** looked up in DB-IP Lite (CC BY 4.0, credited on the page) on the seed, with no outside service. Countries under 3 nodes are folded into "other", and nothing finer than a country is shown.
- **Window:** the last complete UTC day. A rolling 24 hours would count nodes online across midnight twice, because their ID changes then.
- **Opt-out:** on by default. In Advanced mode, the Connection settings have "Count this node in Keystead's network stats", and `kstd-node` has `--no-stats`. Turning it off asks nothing; turning it on is approved in the app's own window.
- **Stored:** on each seed, per-day files of sketch registers only, today's and yesterday's. On the API host, three days of pulled files. No addresses or IDs are kept anywhere by this feature.
- **Logs:** seeds run with `--no-address-logs`, so the ban log carries no address, and keep 7 days of journal. The address book (`peers.dat`) stays: discovery needs it.
- **Founder-run nodes (owner, 2026-12-09):** counted apart and labelled "N community, K founder-run". A seed checks the sender against `--founder-addrs`, the project's own servers' public addresses, at the moment of counting. Founder nodes count in release shares, but in no country, so they get no map dot.
- **Which network the page shows (owner, 2026-12-09):** the testnet, clearly labelled, until mainnet's `/network` reports at least 10 community nodes; then mainnet by default. A switch shows either.
- **Disclosure (owner, 2026-12-09):** the wallet's switch, its approval line, the page and `kstd-node --no-stats` all say the same thing. Once a day the node connects to a seed, which sees its address for that moment, records only the country and keeps no address. Turning it off stops the visit as well as the counting.
- **Fuzzing:** `netstats_message` (protocol 31's `Stats` through a seed's recording) and `netstats_counts` (the day files the API host reads) are in the pre-genesis fuzz set.
- **Active addresses:** from chain data only. These are addresses paid or spent in the last 30 days of blocks, skipping cancelled ones, plus unspent stakes, and are labelled as addresses, not people.

## Consequences

- Counts start when nodes run 0.2.4 or later; older nodes are invisible.
- The count is an estimate, and a node can lie. An attacker with many connections to the seeds can inflate it. It is display only, and the page says so.
- "Validators signing" stays "Not yet": no new finality RPC before genesis (owner, 2026-12-09).
- Deploying needs: the seeds on a release with protocol 31, `tools/seed-node/netstats.sh` on each seed, and `tools/public-api/netstats-pull.sh` on the API host.
