# 0102 — App connections per IP on the seeds, and reproducible release builds

Date: 2026-11-01 · Status: **decided** (owner, 2026-11-01, answering open questions #66 and #67: the recommendations accepted). Builds on ADR 0083 (tester builds on testnet with seed nodes) and the project's fair-launch promise (reproducible builds before launch; `docs/testing/reproducible-builds.md`).

## Decisions

1. **App connections from one IP address (#66): 8, raised from 4,** for the testers' run (`MAX_CLIENTS_PER_IP`, `crates/node/src/node.rs`). A wallet uses one chat connection per seed, one more while sending to a contact, and one more in light mode, so two wallets behind one router, or two light-mode wallets on one PC, went over 4 and chat said a relay "didn't answer" now and then. The total stays 64 clients per node.
   - **Sockets per IP address follow it:** `MAX_CONNECTIONS_PER_IP` is now the client limit plus 4 (12, from 8), so a node peer and handshakes still fit beside a full set of clients, as they did when clients were 4 of the 8. The node-wide limits that answer pentest F-9 are unchanged: 104 inbound sockets in all, at most 4 still handshaking per network range, with the oldest evicted past 32. One address can now hold 12 of the 104 sockets instead of 8, so filling them takes 9 addresses instead of 13; handshake eviction stays the defence there.
   - It takes effect when both seeds are redeployed with this release.
   - **Before the public testnet:** count chat connections apart from light-mode ones, so one kind can't use up the other's room. **Built 2026-11-06:** `Version`'s client byte now names the role (0 a node, 1 a light client, 2 a chat client; anything else refused), in the one protocol 29 bump for the public testnet. Each kind has its own limit per IP address: 8 chat connections (`MAX_CHAT_CLIENTS_PER_IP`) and 4 light ones (`MAX_LIGHT_CLIENTS_PER_IP`); eviction picks within the same kind, and `getpeerinfo` shows `chat`. Sockets per address follow: `MAX_CONNECTIONS_PER_IP` is the two limits plus 4 (16, from 12). The node-wide limits are unchanged.
2. **Reproducible release builds (#67): before the public testnet,** not for the private testers. Pin the toolchain (`rust-toolchain.toml`); `--remap-path-prefix` for the source and cargo paths; the linker's `/Brepro` on Windows; a fixed `SOURCE_DATE_EPOCH`; then a second machine builds the same commit and compares hashes. Until then a published SHA-256 says only "this is the file I sent".

## Consequences

- Test `clients_and_nodes_have_slots_of_their_own` checks the limit; `clients_have_slots_of_their_own_and_get_only_news_of_blocks` (node network tests) connects that many and refuses one more.
- The manual test pass no longer asks for full-node mode with two wallets on one PC, once the seeds run this release.
