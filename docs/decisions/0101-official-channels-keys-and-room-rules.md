# 0101 — Official channels: the testnet team key, flooding, names, votes, status and unread counts

Date: 2026-11-01 · Status: **decided** (owner, 2026-11-01, answering open questions #56, #58, #59, #63–#65: the recommendations accepted). Builds on the official channels built 2026-11-01 (`crates/wire/src/room.rs`, `crates/chat-sync/src/rooms.rs`, `apps/wallet/app-core/src/channels.rs`). Mainnet's team key (#57) stays open.

## Decisions

1. **The testnet team key (#56): one Ed25519 key, made offline by the owner** with `kstd-keytool team-key new --out team.secret`, its public key compiled into `team_keys(Network::Testnet)`. The list allows a second key during a rotation. Posts and hides are signed offline (`kstd-keytool team-sign`, `team-hide`) and published from an online machine without the key (`kstd-channel-publish`). Never a fund key.
2. **Flooding the open rooms (#58):** accepted as it is for the private testers' run. **Before the public testnet:** a lower per-IP post limit for rooms (about 6 a minute, against the relay's 120 for mailboxes) and more stamp bits for room posts. Never proof of holdings (it would link posts to funds). **Built 2026-11-05:** `RelayConfig::room_posts_per_minute`, 6 by default, counted apart from and on top of the 120 for mailboxes (a block of addresses may post 16 times as many, as for mailboxes); `ROOM_EXTRA_BITS` raised from 2 to 4, so a room post at the default 18 bits takes 22, about 4 million hashes (roughly a second on a slow laptop), never above the 24-bit ceiling. Wallets older than this ask for 2 bits and are refused; they can't reach a public-testnet relay anyway (protocol 29).
3. **Display names (#59): an optional nickname signed into the post**, in a version 2 of the room message format, later. Never the chat name: that would link public posts to DMs. Until then posts show "Member xxxxxx" from the room key.
4. **Votes on Suggestions and Requests (#63): counts stay as they are, labelled honestly** as indicative (room keys cost nothing to make), with the team's own status on each suggestion (decision 5) as the word that counts. No weighting by stamp work or stake.
5. **A team status on suggestions (#64): in a later version (v1.1),** as a new team-signed message kind ("Planned", "Under review", …). The status line is listed for design until then.
6. **Unread counts across restarts (#65): a per-channel last-seen marker saved in the app's data,** low priority. Until then counts are kept in memory, and what a session first reads counts as seen.

## What stays the owner's

Making the team key (the owner is making it offline, 2026-11-01; nothing in the repo creates or holds it) and pasting its public key in, where `DECISION #56` marks the place. Redeploying both seeds so their relays serve the rooms.

## Not built yet

Decisions 2 (before the public testnet), 3, 5 and 6 are later work; they change nothing in today's build.
