# 0084 — Peer discovery: nodes tell each other where other nodes are

Date: 2026-10-24 · Status: **decided** (owner, 2026-10-24: "yes get that built", after the outline: address gossip, a bounded address book, outbound connections chosen from it, anti-eclipse limits, an opt-in switch in the wallet; UPnP later). Not consensus: P2P only.

## Context

Until now a node found peers only from the seed list (ADR 0083), the nodes saved in Settings and `--connect`. Every new node would depend on the founder's seeds for good, and the network would fall apart if they went down.

## Decisions

1. **Messages** (protocol 27): `GetAddr` ("which nodes do you know?", answered once a connection, so a peer can't page through the book), `Addr` (at most 1,000 addresses, each with when it was last known to be there), `Listening(port)` ("I accept connections on this port, at the address you see me from").
2. **Who is passed on.** Only nodes that say so: a node sends `Listening` on the connections it dials, and the node it dialled records the address it came from with that port and passes it on to two random peers. Clients (light wallets, chat) are never passed on. `kstd-node` says so when it listens beyond its own machine (`--no-advertise` to stay quiet); the wallet only when "Help the network: let other nodes connect to this computer" is on (Settings → Connection, full mode; off by default here, **on by default since 2026-11-20**, ADR 0113 addendum), which also makes it listen beyond the machine. Before this the wallet's node listened publicly on testnet; now it doesn't unless asked.
3. **The address book** (`crates/node/src/addrbook.rs`), saved as `peers.dat` in the data folder:
   - at most 4,096 addresses; 32 per network group (IPv4 /16, IPv6 /32); 512 untried ones per source's group; only the network's P2P port; when full, an untried address goes at random, tried ones are kept;
   - private, loopback, link-local, carrier-grade NAT, documentation and multicast addresses refused (allowed on regtest, where tests run on one machine); a time in the future is taken as now, and one older than 30 days ignored;
   - an address that fails 3 times before ever working (10 after) is dropped; each failure waits 10 minutes more before the next try.
4. **Gossip is bounded:** the answer to our `GetAddr` is taken once a connection; otherwise a peer may send `Addr` of at most 10 addresses, within one address a second (100 at once); only newly learned addresses seen in the last 10 minutes are passed on, so news dies out.
5. **Outbound connections:** a discovery thread keeps 8 outbound connections to nodes, each in its own network group, chosen at random from the book (tried and untried about equally often). With no outbound node peer for a minute it looks the seed nodes up and dials them, at most every 5 minutes. Nodes we dial are asked `GetAddr`; only nodes that dialled us are answered.
6. **Later:** UPnP / NAT-PMP (asking the router to forward the port) needs a new dependency and testing with real routers; until then a home node is reachable only with the port forwarded by hand. DNS seeds (ADR 0083 decision 3) and per-group bucketing as fine-grained as Bitcoin's are left for later too.

## After the separate review (2026-10-24)

No high findings. Fixed:
- **Seeds can't be starved (M2):** with no outbound node peer for a minute, the seed nodes are looked up and dialled whatever the book holds, at most every 5 minutes.
- **No fingerprinting by the book (M3):** `GetAddr` is answered only for nodes that dialled us (as Bitcoin does), and the times in an answer are rounded down to 3 hours.
- **No dialling other services (M4):** outside regtest the book takes only addresses on the network's own P2P port.
- **Eclipse (M1, in part):** relayed addresses' times are put back 2 hours (as Bitcoin does); a full book drops an untried address at random, not the one a sender made look oldest. Still open, for before mainnet: Bitcoin's secret-keyed new/tried buckets, feeler connections and anchor peers across restarts, so a gossiping attacker relayed through honest nodes can't get around the per-source cap.
- Lows: group and source counts once per message (L1); addresses not heard of for 30 days forgotten, and a saved book's times clamped (L2); a saved book over 1 MB not read (L3). `kstd-node --no-discovery` for scripted tests. Left: the book is saved under its lock without fsync (it holds only what peers can resend); a slow peer can hold up the relaying peer's loop as other relays already can.

## Consequences

- With a few reachable nodes, the seeds are needed only for a new node's first connection.
- What a hostile peer can do: send addresses of its own nodes. The caps per group and per source, the random choice and the one-per-group outbound rule keep it from filling the book or every outbound slot from one network.
- Tests: the address book's unit tests (routability, caps, eviction, back-off, sampling, saving); `a_node_finds_peers_through_another_node` (a node learns another's address only from gossip and dials it; a node that doesn't advertise isn't passed on); the wire round trip; the wallet setting's default and the UI switch.
