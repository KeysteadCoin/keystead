# 0100 — In-app updates: the release key, the announcement keys, and hosting on Cloudflare

Date: 2026-11-01 · Status: **decided** (owner, 2026-11-01, answering open questions #60–#62). Builds on `docs/design/updates-and-vaults.md` Part 1 (the updater, signed announcements, the network-version warning) and ADR 0083's second addendum (the addresses under keysteadcoin.com). Code: `apps/wallet/app-core/src/updates.rs`, `apps/wallet/src-tauri/src/updates.rs`, `crates/wallet-core/src/announcement.rs`.

## Decisions

1. **The release (updater) signing key (#60): one key, made offline by the owner,** kept encrypted (password) on two offline media in separate places; releases are signed on the air-gapped machine. Rotation is a release signed by the old key that carries the new public key. Once there is a second trusted person, the password is split between two people (#60's option (b)), tied to Open Decision #7's holders. Never in the repo or CI.
   - Its public part goes in `UPDATER_PUBKEY` (`updates.rs`); until then the updater is off and not even registered.
2. **Where it is all hosted (#61): Cloudflare, under `updates.keysteadcoin.com`,** not GitHub for now: the update manifest, the announcements and the installers themselves. Testnet's files live under `/testnet/` (`latest.json`, `announcements.json`, the installers); mainnet's paths come later. HTTPS only: the app refuses anything else.
   - **The owner uploads by hand at first,** from a folder kept outside the repo (`tools/updates-site/README.md`, the plan). No Cloudflare token, account ID or key is ever in the repo. Automating it later (`wrangler pages deploy`) takes a scoped API token set in that shell only.
   - The host sees each checking wallet's IP address and version. The manifest is unsigned but every package is signed, so a hijacked host or domain can withhold updates or show an old manifest, never install anything; announcements are signed too.
3. **The announcement keys (#62): a separate ed25519 key per network,** made offline with `kstd-keytool announce-key new --out <offline path>/announce-testnet.secret`, its printed public key (64 hex digits) in `announcement_key()`'s testnet arm (`updates.rs`). Held like the release key but less powerful: text only, no links or addresses, and its only action is Update now. Mainnet's is made with the launch keys, never before. Regtest's stays the public, labelled test key.

## What stays the owner's

Making the two keys (the owner is making them offline, 2026-11-01; nothing in the repo or in any development session creates or holds them), pasting the public parts in, setting up the Cloudflare project and its custom domain, and each upload. `DECISION #60` and `#62` stay in the code as markers until the public keys are in.

## Consequences

- With both public keys in and the files published, a testnet build checks for updates and announcements at the addresses already built in (ADR 0083, second addendum); nothing else changes in the app.
- `"createUpdaterArtifacts": true` goes under `bundle` in `tauri.conf.json` with the first signed release (a build fails without the key), so each installer gets its `.sig`.
- One version number everywhere: the workspace's, `apps/wallet/package.json`'s and `tauri.conf.json`'s must match, since Tauri's updater compares against `tauri.conf.json` and the app against the crate (test `the_version_shown_is_the_one_every_part_of_the_build_uses`).
