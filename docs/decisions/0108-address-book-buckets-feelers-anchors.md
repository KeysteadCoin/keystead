# 0108 — The address book's buckets, feeler connections and anchors

Date: 2026-11-04 · Status: **built** (2026-11-04, a mainnet launch gate). Finishes ADR 0084's "Eclipse (M1, in part) ... Still open, for before mainnet: Bitcoin's secret-keyed new/tried buckets, feeler connections and anchor peers across restarts". Node policy only: no consensus, wire or protocol change.

## Decisions

1. **Two tables of buckets, placed by a secret key** (`crates/node/src/addrbook.rs`), as Bitcoin's address manager does:
   - **new** (heard of, never connected): 256 buckets of 64 places. An address's bucket is one of 32 its **source's** network group can reach, picked by the address's own group: `H(key, "new1", group, source) mod 32`, then `H(key, "new2", source, that) mod 256`. However many attacker addresses honest nodes pass on, each passing node reaches only its 32 buckets.
   - **tried** (connected to at least once): 64 buckets of 64. An address's bucket is one of 8 its own group can reach.
   - The place in a bucket is `H(key, table, bucket, address) mod 64`. A new address whose place is held keeps out unless the holder is *terrible* (unheard of for 30 days, never reached after 3 tries, or 10 failures in a row).
   - The key is 32 random bytes made with the book, saved in `peers.dat` (new header `KAB2` + key), and never sent anywhere, so no outsider can work out where an address lands. Hash: SHA-256 over length-prefixed parts, domain `KSTD/addrbook/v1`.
   - ADR 0084's other caps stay (the book's total is now every place in both tables, 20,480, review H2): 32 per network group, 512 untried per source, the network's port only, no private addresses, relayed times put back 2 hours.
2. **Test-before-evict.** A new address that works but whose tried place is held waits as a *collision* (at most 16). The holder keeps its place if it worked in the last 4 hours; if a test connection to it fails, or it isn't tested within 40 minutes, it goes back to the new table and the newcomer takes the place.
3. **Feeler connections.** Every 2 minutes (5 seconds on regtest), with at least one working outbound peer, the node opens a short connection: first to a collision's holder, otherwise to a random new address ready to be tried. It is closed as soon as the handshake works, which moves the address to tried. Feelers don't count as outbound peers, aren't asked for addresses, and are forgotten after a minute if the handshake never finishes.
4. **Anchors.** The outbound peers seen on the discovery thread's last pass (up to 2) are saved at shutdown to `anchors.dat` beside `peers.dat`, dialled first at the next start, before the book is used, and the file is emptied once read, so a gone anchor isn't dialled forever. (The file is emptied, not deleted.)
5. **Old books** (`peers.dat` from ADR 0084) are read and placed under a new key: tried entries first, each into its tried place if free, the rest into the new table.

## Tests

- Unit (`addrbook::tests`, 13): placement depends on the key; 50 sources passing on 1,000 attacker addresses each in 100 groups leave every tried address the node's own and each source within its 32 buckets, and a pick is still a tried address about half the time; test-before-evict both ways (a holder that worked lately stays; one whose test failed, or that went untested past the window, goes); the feeler tests the holder first; every entry sits in its own place after every operation; save and load keep key and places; an ADR 0084 book is read and placed; anchors are used once; ADR 0084's tests kept.
- Multi-node over TCP (`tests/network.rs`): `a_restarted_node_dials_its_anchors_first` (the book deleted, the restarted node reaches its old peer within 3 seconds, before discovery's first pass; the anchors file is emptied); `a_feeler_moves_an_address_it_heard_of_to_tried`; ADR 0084's `a_node_finds_peers_through_another_node` unchanged.

## Not covered

- Bitcoin also lets an address sit in up to 8 new buckets and weighs picks by recency and failures; here each address has one place and picks are uniform among ready ones, as before.
- No block-relay-only connections: anchors are ordinary outbound peers.
- Seeds stay a trust root (pentest T4): a third seed at another provider and independent operators are a mainnet launch gate.

## Separate review (2026-11-04)

No critical. Fixed:
- **H1:** anchors were saved only when the discovery thread ended, which the wallet never waits for and `kstd-node` rarely does, so restarts mostly had none. They are now written whenever the outbound peers change, on any pass; the test waits for the file before stopping the node.
- **H2:** a full book (4,096) still dropped a random untried address from anywhere, so 8 sybil sources at their 512 each could push out every honest untried address. The global eviction is gone: the book holds up to every place in both tables (20,480; the file limit is now 2 MiB), and a new address only takes its own place from a terrible holder. The flood test now also checks that every honest address heard of survives (it fails with the old eviction).
- **M3:** a holder was judged "tested and failed" the moment a dial started (an attempt counts as a failure until the handshake works), overriding its recent success. Now Bitcoin's order: a holder that worked in the last 4 hours always stays; one tested since the collision is replaced only once the test is a minute old and didn't succeed; one untested is replaced after 40 minutes.
- **M4:** a long-connected peer is never felt, so its last success aged and any collision could replace it. Connected outbound peers now count as working on every pass (`AddrBook::still_connected`, test `a_connected_holder_keeps_its_place`).
- **L6:** the anchors taken at start are not saved again unless they connect.
- Left: **L5** (a feeler is forgotten when its handshake works, a moment before its connection closes, so a discovery pass in that moment can count it as an outbound peer; keeping it listed longer stopped the address being dialled as a peer for a minute, so it was reverted), **L7** (16 attacker collisions can delay honest newcomers by up to 40 minutes each), **L8** (bounded per-message cost), and **L9**, an older bug outside this change: relayed addresses are never passed on, because `add_relayed` returns times set back 2 hours and only those within 10 minutes are relayed (settled since, ADR 0109 #74).
