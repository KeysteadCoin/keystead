# 0040 — Encrypted P2P connections (phase 7, M4)

Date: 2026-10-18 · Status: M4a, M4b and M4c built. Owner: "go with your recommendations, start M4a" on the M4 plan.

## The goal

Close ADR 0038's first known limit: "the P2P protocol has no transport encryption". Today anyone on the network path between a wallet and a node can:
- see which mailboxes it fetches, plus sizes and timing;
- see what a light wallet asks for;
- inject requests into a connection, reusing that connection's mailbox proofs.

Every P2P connection (node to node, light wallet to node, chat client to relay) becomes encrypted and authenticated. Nothing in consensus changes.

## Decisions

1. **The Noise framework, `Noise_XX_25519_ChaChaPoly_BLAKE2s`, from the `snow` crate.**
   - Noise is what WireGuard and Lightning use; `snow` is the widely used Rust implementation. No handshake or framing of our own design.
   - XX because neither side needs to know the other's key beforehand. Both prove a static key.
   - `snow` 0.9.6 (past the 0.9.5 fix for RUSTSEC-2024-0011). It shares `curve25519-dalek` 4.1.3 with `x25519-dalek`, which turns a node's saved key back into its public half.
2. **The handshake comes first,** right after TCP connect and before `Version`. Its prologue (`KSTD/p2p/noise/v1`, the network magic, the P2P protocol version) must match on both sides, so a connection never crosses networks or versions.
3. **No plaintext fallback.** The P2P protocol version goes up, and an old node is refused at its first bytes: its plaintext `Version` reads as an impossible handshake length.
4. **Keys:**
   - A node keeps a long-term key: its identity. Wallets pin it for their chat home relays (M4b); nothing else is pinned yet (see Known limits). `kstd-node` prints it at start and answers `getnodekey`, so its operator can read it out. It proves that key only to those who connect to it: dialling out, it makes a fresh key each time (M4b review), as nobody pins a dialling node.
   - Wallets, light clients and chat clients make a fresh key for every connection, so a node can't link their connections by key.
   - Our copies of private keys are wiped when dropped and never shown (`Debug` prints the public half only). **`snow` 0.9.6 keeps its own copies**, including one of a node's long-term key for every connection it accepts, (of the static key, and of the session keys) without wiping them; whether 0.10 does better is checked when upgrading.
5. **Framing:** each frame is a 2-byte length and at most 65,535 bytes of ciphertext (Noise's limit), carrying at most 65,519 bytes of the stream. Message size caps stay with the messages (`keystead-wire`). Nothing here allocates more than a frame at a time.
   - Empty frames are refused, so a stream of them can't keep a reader busy.
   - Each frame has its own number (nonce), in order. A frame changed, dropped, repeated or reordered fails to decrypt, and the connection ends.
   - **After any failure partway through a frame, the reader and the writer refuse every later use.** A frame replaces the last one only once it decrypts, so nothing unauthenticated is ever handed on, however the caller retries. A timeout while idle, before a frame's first byte, leaves the connection usable.
6. **Deadlines are the caller's:** one deadline (`DeadlineReader`, M4b) covers the handshake and the version exchange after it. Inbound connections still take a per-IP slot before any key work.

## M4a: the transport (built, `crates/transport`)

- `connect` and `accept` run the handshake over two handles on one socket (a reader and a writer). They return a `Session` with:
  - an encrypted reader and writer, which can live on different threads;
  - the other side's static key;
  - the handshake hash, the same on both sides and different for every connection.
- `StaticKey`: generated, or rebuilt from its private half (for a node's key file); public half; private half for saving only.
- Nothing uses it yet: the node, the light client and chat-sync switch over in M4b.

**Tests** (12, plus a fuzz target):
- both sides agree on the key and hash, and carry P2P messages both ways, small and spanning many frames, plus 300 KB of raw data;
- a wallet's key is new for every connection, while the server's stays the same;
- another network or protocol version never connects;
- a changed handshake message never connects;
- an old node's plaintext `Version` is refused at once;
- a frame changed, dropped, repeated, reordered, too short or cut off ends the connection, and nothing after it is handed on;
- after a bad frame, every later read fails and hands on nothing (the review's case: a shorter forged frame after part of a longer one was read);
- frames at their smallest (1 byte, 17 of ciphertext) and largest (65,535);
- after a failed write, every write and flush fails;
- over real TCP with timeouts;
- a key comes back from its private half, and `Debug` never shows the private half;
- property test: any sequence of writes reads back the same.
- **Fuzz target `transport_frames`:** a hostile handshake, and hostile bytes after a real handshake and one honest frame. Only the honest frame ever comes out, and reading again after an error fails. 94 seconds and about 58,000 runs: no crash.

### Independent review of M4a (fixed)

Nothing critical. Confirmed: the pattern and message order for both roles; the prologue binds the network and protocol version; the handshake message sizes (32, 96, 64), with any payload refused; an old node refused at once (its magic reads as a length far above the cap, so a future network's magic must start with a byte of 1 or more); each direction's nonces start at 0 and move by exactly one, with no way to repeat or skip one; the shared transport state is safe across threads; `x25519-dalek` and `snow` clamp keys the same way; `snow` 0.9.6 has no known advisory after the 0.9.5 fix.

Fixed:
- **(High)** a reader read again after a frame failed to decrypt could hand on the forged bytes, or panic: every error partway through a frame now ends the reader, and a frame's plaintext replaces the last only once it decrypts.
- **(Medium)** the ADR claimed private keys are wiped: `snow`'s own copies aren't, and it now says so.
- **(Low)** the writer now refuses every use after a failed write; tests for the exact frame-size edges; the fuzz target now sends an honest frame first and reads again after an error.

Recorded for M4b (below): an absolute handshake deadline, and tying mailbox proofs to the connection.

## M4b: every connection encrypted (built)

Owner: "go with your recommendations, commit M4a and start M4b".

- **P2P protocol version 5.** The node, the light client and chat sync speak only the encrypted transport. An old node's plaintext `Version` ends the connection at its first bytes, and nothing is written back to it.
- **The node keeps its key** in `node_key` in its data folder (`keystead_node::key::load_or_create`), for `kstd-node` and for the wallet's built-in full node alike.
  - The file is made once and put in place whole: written and synced under a name of its own, then linked in (which never replaces a file), so a crash can't leave half a key. An empty file (a crash before anything was written) is taken as never written. Two starts at once on one folder get the same key.
  - On Unix it is made readable only by the node's user, and a key file others can read is refused (`chmod 600`). On Windows it inherits the data folder's access list: keep the data folder in your own profile. It is never logged or printed.
  - A damaged file (not 32 bytes) is an error and is kept, never replaced: replacing it would change the node's identity under every wallet that pinned it.
  - `Node::new` (tests, throwaway nodes) makes a random key; `Node::with_key` takes a kept one; `Node::public_key` is what wallets pin; `PeerInfo::key` is each peer's key, for the Node tab (M4c).
- **One deadline** (`keystead_transport::DeadlineReader`, 10 s at a node, 5 s at a light client) covers the encrypted handshake and the version exchange after it, re-armed before every read, then cleared.
- **Wallets and light clients make a fresh key for every connection** and drop it once the handshake is done.
- **Relay proofs are bound to the connection.** A relay's per-connection challenge is now its connection's handshake hash, which is unique to that connection (it hashes only what the handshake sends, but no two connections share one, and the two sides of someone in the middle always differ). The wallet refuses terms whose challenge isn't its own connection's hash (and drops the connection), so it never signs a proof that someone in between could forward, and a proof made on one connection is useless on any other. The wire format is unchanged.
- **Relay pins gain the node's key.** Our home relays are read only while they show both the salt and the node key first seen.
  - Kept apart from the salt pins (`Chat::relay_key_pins`, `pin_relay_key`), so a chat store from before encrypted connections needs no change: its relays' keys are pinned when next seen.
  - A relay whose node shows another key (or none, once one is pinned) is not read, and nothing is signed for it: "its server shows a different key than before".
  - Saving the backup checks the key too. A restore, or a fresh start, pins the keys its search saw.
  - Key pins go with their relay when it leaves the list.
  - A key pinned without its salt (a restore that pinned one and not the other) still has to match. A restore or fresh start pins a relay's key only once its salt is pinned.

**Tests:**
- transport (14): a peer trickling its handshake a byte at a time runs out of time well within a second; a cleared deadline never ends a quiet connection later;
- node: the node key is made once and kept, another folder gets another; a damaged key file is refused and kept; an unencrypted peer is refused at once and never becomes a peer; a light client learns the node's kept key; a relay's challenge is each connection's own handshake hash;
- chat sync: a relay is read only while its node shows the key first seen (another key, or none, is refused without signing anything; the right key is read again); a store from before encryption pins keys when next seen; key pins leave with their relay; a restore returns the keys its relays proved, and a later save refuses a relay whose key changed; over real TCP, each home relay's pinned key is its node's kept key;
- a node dialling out shows a fresh key each time, never its kept one, and a node dialling itself is dropped;
- a peer that finishes the handshake and never sends its version is dropped when the one deadline runs out (10 s), not later;
- terms made for another connection (a relay double over real TCP naming another challenge) are refused, the connection dropped, nothing signed or fetched, and the relay never pinned; the same double naming its own connection's hash is read;
- a key pinned without its salt still has to match;
- the key file: an empty one from a crash gets a key; two starts at once get the same key; on Unix one others can read is refused;
- every existing multi-node, light-client and relay test passes over the encrypted transport (their test doubles now do the handshake too).

### Independent review of M4b (fixed)

Nothing critical or high. Confirmed: no plaintext path is left (node both ways, light client, chat sync and the test doubles); the lock order holds, and ending a connection no longer waits on a write in progress; every read before a peer is registered is under the one deadline, with write timeouts set first; the relay challenge binding is sound, and both `find_backup` and backup saving go through the checked terms; old stores' keys are pinned on first use only with a matching salt, mismatches are refused before anything is signed; nothing secret reaches the interface or logs.

Fixed:
- **(Medium)**
  - the wallet's built-in node showed one key on every outbound connection, so the nodes it dialled could follow a laptop from network to network: a node dialling out now uses a fresh key;
  - a crash while first writing the key file left a file the node (and the wallet in full-node mode) refused for ever, and two starts at once could fail: the key is now put in place whole, an empty file counts as never written, and a start that finds the file made meanwhile reads it;
  - the wallet's check of the relay's challenge had no test: a relay double now names another connection's challenge.
- **(Low)** the handshake hash was called secret (it's unique, not secret); a key pinned without its salt could be replaced unchecked; `keystead_relay::new_challenge` is now for tests only, so nobody brings back a challenge apart from the connection; on Unix a key file others can read is refused; a node-level test for the deadline covering the version; a node dialling itself is dropped by key too; this ADR's effect on stored data.

## M4c: what the Node tab shows (built)

Owner: "go with your recommendations, start M4c".

Advanced mode only; Simple mode shows nothing new (encryption is on for every connection, with nothing to choose).

- **This node's key** (full mode): the identity it proves to everyone who connects, as a fingerprint (the public key in hex, eight groups of eight), to read out to someone who wants to pin it. A light wallet has none to show.
- **Each peer's key,** as the connection proved it: a column in full mode, and under each node in light mode.
  - A node we connected to (and every node a light wallet uses) shows its kept identity.
  - A node or wallet that connected to us shows a new key each time (M4b): the tab says so, so nobody takes it for an identity.
- A line says every connection is encrypted, and what a key that doesn't match means: "someone may be in between".
- **Chat relays:** each home relay with the key its node proved when first seen (pinned), or "Not seen yet", to compare with what its operator reads out (`kstd-node` prints it at start; `getnodekey` answers it, and is on the console's read-only list).
- The wording is per mode, and says a key from a node or wallet that connected to us isn't an identity (Keystead makes a new one each time).
- `getpeerinfo` gives each peer's key too.
- Only public keys cross to the interface (`PeerItem::key`, `NodeInfo::own_key`, `NodeInfo::relay_keys`); the private key never leaves the node.

**Tests:**
- app-core: the full-mode tab shows this node's own key, as eight groups of eight hex digits; in light mode each node in use shows the key it keeps, and there is no own key;
- Vitest: the full-mode table shows each peer's key, the tab shows this node's key and says connections are encrypted, and the chat relays' pinned keys (or "Not seen yet"); light mode shows each node's key and no own key;
- node: `getnodekey` answers this node's key, as the Node tab shows it;
- app-core: a fresh start and a restore pin their relays' keys before any round (the hand-off from the search);
- chat sync: two relays showing one node key are neither trusted nor read for a restore;
- the key file: a half-placed key left by a crash is cleared once a minute old (a start in progress keeps its own), and the key returned is always the one on disk.

## Independent review of M4 as a whole (fixed)

Nothing critical or high. Confirmed across the crates: every connection goes through the transport (the node both ways, and every light client, relay, restore and fresh-start search through `keystead_light::Peer`); no proof is signed for a relay whose challenge isn't its connection's handshake hash, including terms asked again after a refused stamp; proofs go only to relays trusted by salt and key; contacts' relays get stamps, never proofs; the self-dial check can't be forged; only public keys cross to the interface.

Fixed:
- **(Medium)**
  - nobody could compare a key out of band, as the Node tab asked them to: `kstd-node` prints its key at start and answers `getnodekey`, `getpeerinfo` gives peers' keys, and the Node tab lists each chat relay's pinned key;
  - this ADR said wallets pin nodes: only chat home relays are pinned (Known limits now says what an attacker in the path still sees);
  - the app's hand-off of pins after a restore or fresh start had no test.
- **(Low)** the Node tab's wording (per mode; a dialling peer's key isn't an identity; P2P, not RPC); two starts after a crash could each place a key (the one on disk is now always the one returned); a half-placed key left by a crash is cleared; two relays showing one node key are refused like two showing one salt; this ADR on the long-term key's copies inside `snow`, Windows folders, and what isn't backed up.
## Known limits

- **A relay or node still sees your IP address.** Only Tor hides that.
- **Only chat home relays are pinned.** A light wallet's nodes and contacts' relays are not: encryption hides their traffic from someone watching, but someone actively in the path (and able to stand in for the node) still sees what a light wallet asks for and which mailboxes it posts to on contacts' relays. What they get back is still checked (headers, filters, sealed envelopes). Pinning the nodes a user names is possible later.
- **The first connection to a node you've never pinned** is trust on first use, and so are the keys of relays pinned before encryption.
- **A node's kept key is shown to everyone who connects to it,** which is what lets wallets pin it. The wallet's built-in full node listens too (on regtest, only on this machine), so it has one; it never shows it when dialling out.
- **Sizes and timing still show.** Messages aren't padded.
- **A connection cut between frames looks like the other side closing.** That is how P2P connections end anyway; nothing is lost that a retry doesn't recover.
- **Each frame costs a small allocation,** and a peer sending 1-byte frames costs a decryption per byte; bandwidth bounds it.

## Effect on existing data

Nothing in consensus or the chain. Stored:
- each node (`kstd-node`, and the wallet's built-in full node) writes `node_key` in its data folder on first start.
  - It isn't in any wallet backup: a reinstall gives the node a new identity, and wallets that pinned it as a relay then refuse it until it is removed and added again.
  - A crash on first start can leave a `node_key.new-*` file, cleared at the next start once a minute old.
  - `kstd-node`'s default data folder is relative to where it is started. On Windows, start it from a folder in your own profile, or pass `--datadir`: the key file takes its folder's access list. *(Since ADR 0086 item 10: the default is this account's application data folder, a new data folder is made user-only, and the key file has its own user-only access list (pentest F-1).)*
- a chat store gains a `relay_key_pins` entry; stores from before pin their relays' keys when next seen.

Every node needs the new version (P2P protocol 5): older ones can't connect, which is fine on regtest and testnet.
