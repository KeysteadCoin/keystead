# Network stats: node counts without tracking

Status: **accepted and built** (ADR 0119; branch `feat/network-page`, not deployed; separate review pending). Was: design, for the owner's review before any backend code (owner spec and choices, 2026-12-09: daily-rotating node IDs, HyperLogLog to combine seeds, DB-IP Lite). Post-launch feature, not a launch gate. Page: `site/network.html` (built, branch `feat/network-page`); API: `GET /v1/network` (planned, `docs/design/public-api.md`).

## Where each number is computed

| Number | Computed where | From |
|---|---|---|
| Nodes online, countries, versions | each seed server's `kstd-node`, combined on the API host | a new `stats` message that full nodes send to seeds |
| Active addresses (30 days) | `kstd-public-api` on the API host | its existing transaction index (chain data only) |
| Validators signing | `kstd-public-api` | the node's finality state over local RPC |
| Hashrate, block share, finality height, staked, APR, blocks per day | already served (`/summary`, `/block`) | chain data |

## 1. What a node sends

- A full node on the new protocol picks a **random 16-byte ID each UTC day** (a fresh one at midnight UTC). It is never derived from keys, addresses or the machine. The day's ID is kept in the data folder (`stats-day.dat`: the day and the ID, nothing else) only so a restart the same day reuses it; the next day's replaces it, a file for any other day is never read back, and turning stats off deletes it. Nothing links one day to the next.
- After the handshake, it sends one `stats` message to each peer that is one of its **configured seed servers**, once a day per seed, and to no one else: `{ day_id, release: "0.2.4" }`.
  - **As built:** nodes dial seeds only when they have no other peers, so a node that told no seed today makes one short visit to a random seed, a random 1 to 30 minutes after start. It sends `stats` and a `Ping`, and closes on the seed's `Pong`, which comes after the seed has read `stats`.
  - Only seeds learn an ID with an address. An ID links nothing across days.
- **Not sent by:**
  - light-mode wallets (they run no full node);
  - nodes with the setting off. Proposed: on by default, with "Count this node in network stats" in Advanced mode and `--no-stats` on `kstd-node`. **Owner to confirm.**
- **Protocol:** a new message type, sent only to peers announcing the new protocol version. ADR 0114's nonce marking already carries the version, so the frozen `Version` message doesn't change. Seeds are upgraded first, and older nodes never see the message.
  - It's a P2P change, not consensus. It needs a mixed-version test and the separate review.

## 2. What a seed does with it

1. Accept at most one `stats` message per connection. Check its size and the release string (`d.d.d`, otherwise "other"). Anything else is ignored.
2. Look up the peer's country in **DB-IP Lite** (an `.mmdb` file on the seed, read with the `maxminddb` crate), with no outside lookup service.
   - The result is an ISO 3166 code, or "unknown".
3. Hash the `day_id` (SHA-256), then add the hash to today's sketches:
   - the total;
   - that country;
   - that release.
4. Keep nothing else. The address is not written anywhere by this feature, and the ID is gone once hashed into the sketch.

**Sketches:** HyperLogLog, precision 12 (4,096 one-byte registers, about 1.6% standard error). Small counts are exact enough through HyperLogLog's linear-counting range.

- About 60 lines in `crates/common`, with tests, rather than a dependency.
- Caps: 300 countries and 64 releases per day; anything past them is counted as "other".

**Stored:** one file per UTC day per seed, holding only those register arrays, in `/var/lib/keystead-netstats`. That folder sits outside the node's data folder and is readable only by the node and the fetching user.

- Today's file, written every 10 minutes so a restart doesn't lose the day, and yesterday's. Older files are deleted.
- No IPs, IDs or lists: a register array can't be turned back into the IDs that set it.

## 3. Combining the seeds

- The API host pulls each seed's **yesterday** file once a day after 00:10 UTC. A timer runs `scp` with a key restricted on the seed to reading that one folder (a forced command).
- Merging HyperLogLog sketches takes the larger of each pair of registers. A node seen by several seeds, or from several addresses, counts once because its ID is the same all day.
  - The seeds never exchange anything with each other.
- **Published, `/v1/network`:**
  - the estimated total;
  - per-country counts, with countries under 3 folded into "other" (the page folds again);
  - each release's share in basis points;
  - `window`: the UTC date the counts cover.
- Cached and recomputed daily. GET only, rate-limited and bounded, like the rest of the API.

**Window: the last complete UTC day, not a rolling 24 hours.** IDs rotate at midnight UTC, so a rolling window would count every node that was online across midnight twice. The page will say "Nodes seen on 9 December (UTC)".

## 4. Active addresses

- **Definition:** distinct addresses in transactions (paying or paid) in blocks stamped within 30 days of the tip, plus unspent stakes. This is the post-launch audit-trigger definition.
- **Source:** computed in `kstd-public-api` from its index and the node's stake count.
- **Labelled "Active addresses"**, with a note that one wallet uses many addresses, so it is more than the number of people.
- **Served in `/summary` and `/network`.**

## 5. What it can't see, or gets wrong (said on the page)

- Light-mode wallets, nodes with stats off, and nodes that never reach a seed aren't counted.
- Tor and VPN users count under the exit's country.
- **The count is an estimate: about ±2%, and a node can lie.**
  - An attacker with many connections to the seeds can add made-up IDs and inflate the totals.
  - Connections per address are already limited, and it is display only, never used for any decision.
  - Reported, not defended against.
- A node restarted during a day keeps its ID and counts once (owner, 2026-12-10). It still counts twice if its data folder is lost or unwritable, or stats are turned off and on again the same day.

## 6. IPs elsewhere on the seeds (outside this feature, for the owner)

The stats path stores no addresses. Two existing parts of `kstd-node` on the seeds do:

- **Ban log lines.** The node writes `banning <addr> …` to the system journal. Proposed: log only that a peer was banned and why, and keep the address out of the journal on seeds (`--quiet-addresses`). Also set journald retention to 7 days.
- **The address book (`peers.dat`).** This holds the public addresses of nodes that advertise themselves, which is what peer discovery needs and passes on to other nodes. It can't be dropped without breaking discovery.

## 7. Tests (from the spec)

- **Counted once:** a node seen through several seeds, or from several addresses, counts once after merging.
- **Folding:** countries under 3 fold into "other".
- **No addresses anywhere:** no IP address appears in any API response, sketch file or log line the feature writes. The check runs a seed with connections from known test addresses, then scans the outputs for each address and for the ID bytes.
- **Active addresses:** the count matches a hand-checked regtest chain.
- **The message itself:** a mixed-version network ignores the `stats` message cleanly, and a hostile one (oversized, repeated, bad release string) is refused.

## Effort and order

1. HyperLogLog in `crates/common`.
2. The `stats` message, node side and seed side, with DB-IP lookup.
3. Sketch files, the pull and merge, and `/v1/network`.
4. Active addresses in `/summary`.
5. The wallet's Explorer panel.
6. Separate review of the privacy handling and the P2P change.

Roughly 4–6 days. Nodes only send once a release carries the new protocol (0.2.4 or later), so the counts start low and grow with adoption.
