# ADR 0124: Pool choice: a signed pool list in Simple mode, any pool with a pinned fingerprint in Advanced mode and kstd-miner

**Status:** decided (owner, 2026-12-16). Settles DECISION #89. The details first put as recommendations (the list's key, its lifetime, Simple mode's order, the fingerprint format) were decided the same day with the plan's acceptance (`docs/plans/kstd-payout-service.md` Q14), except two the owner changed: the "Large pool" label became a "Recommended" tag for smaller pools, with Simple mode pre-selecting a Recommended pool on the first start (see "Simple mode" and "The Recommended tag"); and `kstd-miner` now reads the list to print the Recommended pools (see "kstd-miner"). The owner's answers of 2026-12-16 to the points first left open (identifying pools, how many are tagged, cancelled blocks, "online", the first start, `kstd-miner`) are recorded below. Details below marked *proposed* are not the owner's and are settled with the implementation's review. Not consensus. Not built: plan in `docs/plans/kstd-payout-service.md` §5.

## Context

- The wallet and `kstd-miner` mine for **the official pool only**, over stratum TLS pinned to the certificate the release names (ADR 0118; `crates/miner/src/official_pool.rs`, shared by both so they can't pin different keys). The wallet also accepts a plain `stratum+tcp://` pool on test networks; any `stratum+ssl://` address other than the official pool's is refused.
- **On mainnet, pool mining is refused** until DECISION #89 is answered (`app-core` `pool_address`; `kstd-miner pool` says "no official pool"), and `MAINNET_POOL` is `None`. *Update 2026-12-20:* `MAINNET_POOL` and `official_pool::MAINNET` are set (the official pool runs from genesis, ADR 0105's addendum): on mainnet the wallet and `kstd-miner` mine for the official pool only, over its pinned TLS; any other pool, plain or encrypted, is refused there until the signed list and pinned pools below are built.
- The owner decided on 2026-12-16 that third parties may run `kstd-pool` on mainnet (independent mode, `docs/plans/kstd-payout-service.md` §4), and that stock merged-mining pools can pay KSTD through `kstd-payout`. Miners therefore need a safe way to choose pools other than the official one.
- The risk being managed is ADR 0118's: on a plain connection, anyone on the path can redirect a miner to their own pool or rewrite the payout address in the login, and the miner sees nothing wrong. A Simple-mode user can't judge a pool URL or a fingerprint.
- The website's `/pools` page lists community pools by criteria (working on mainnet; fee public; no payment for a listing; a listing is not an endorsement), and the public API's `GET /pools` lists only pools the project has checked, added by a reviewed config change.

## Decision

1. **Simple mode chooses from a signed pool list**: the official pool plus community pools that meet the `/pools` criteria. The list is signed offline and published like announcements, and the wallet shows only pools from a valid list.
2. **Advanced mode and `kstd-miner` accept any pool URL.** An encrypted connection (`stratum+ssl://`) is checked against the fingerprint the pool publishes, given by the user. A plain connection (`stratum+tcp://`) is allowed with a clear warning.
3. **The official pool stays built into each release**, as ADR 0118 has it: its host, ports, address and pin come from the release, never from the list.
4. This lifts the mainnet refusal of pool mining once the code below is in, for list pools and Advanced-mode pools alike.

## The list

### Format and signing

- One file per network: `https://updates.keysteadcoin.com/<network>/pools.json`, beside the announcements (ADR 0100). HTTPS only.
- Shape: `{"body": "<the list, as a JSON text in a string>", "signature": "<128 hex>"}`. The signature is ed25519 (`ed25519-dalek`, as announcements) over a domain tag `KSTD/pool-list/v1` followed by the exact bytes of `body`. The wallet **checks the signature before parsing the body**, so unsigned input never reaches the entry parser, and no canonical JSON encoding is needed.
- Body: `{"network", "sequence", "issued", "expires", "pools": [...]}`.
  - `network` must be the wallet's network.
  - `sequence` rises with each list. The wallet stores the highest it has accepted and refuses a lower or equal one, so an old list (one that still names a pool since removed) can't be replayed.
  - `issued` and `expires` in Unix seconds; at most **45 days** apart; `issued` at most a day ahead of the wallet's clock.
- Bounds: the file at most 64 KiB, at most 50 entries, every string bounded, unknown fields refused.

### The key (decided, owner 2026-12-16)

Options: (a) the announcement key per network; (b) **a separate pool-list key per network**.

**Decided: (b)** (owner, 2026-12-16, as recommended). ADR 0100 limits the announcement key to text only, with no links or addresses, so a stolen announcement key "cannot point anyone to a fake download, a payment address or a website". A pool list names hosts that receive users' hashpower and payout logins: signing it with the announcement key would end that limit. A separate key keeps each key's power narrow.

- Made offline by the owner (`kstd-keytool pool-list new-key --out <offline path>`), held like the announcement keys; the release key and the announcement keys are never used for it.
- Its public part in `app-core` beside the announcement keys: `REGTEST_POOL_LIST_KEY` (a public, labelled test key, as regtest's announcement key), `TESTNET_POOL_LIST_KEY`, and **`MAINNET_POOL_LIST_KEY: Option<&str> = None`**, made with the launch keys, never before. With no key, the wallet shows the built-in official pool only.
- Signing: `kstd-keytool pool-list sign --in pools.body.json --key <offline key>`, which runs the wallet's own checks first and refuses a list the wallet would drop.
- Rotation: a release carrying the new public key, as for announcements.

What a stolen list key can do: list a pool that takes miners' work and doesn't pay. It cannot move anyone's coins, change the official pool, or reach Advanced-mode settings. The `sequence` and expiry limit how long a bad list lasts once a new one is published.

### An entry

| Field | Rule |
|---|---|
| `id` | Stable, `[a-z0-9-]{1,32}`; the wallet remembers the user's choice by it |
| `name` | Plain text, at most 40 characters; may not contain "Keystead official" (any case) |
| `operator` | Who runs it, plain text, at most 60 characters |
| `contact` | Plain text, at most 80 characters, shown as text, never as a link |
| `website` | Plain text, at most 80 characters, shown as text, never as a link |
| `region` | Two-letter country code or `"global"` |
| `lanes` | 1 to 2 of `{"algo": "randomx" \| "kawpow", "url": "stratum+ssl://host:port", "fingerprint": "<64 hex>", "payout_addresses": ["<KSTD address>", ...]}`; host a DNS name or IPv4 address, as the wallet's current address check; `payout_addresses` must list **every** address the pool's blocks on that lane pay their finder share to (owner, 2026-12-16), used to count its blocks from the chain ("The Recommended tag"); at least 1, and at most as many as keep the file within its 64 KiB limit (an implementation bound, not a listing rule) |
| `fee_bp` | 0 to 1,000 |
| `scheme` | `"pplns"`, `"pps"`, `"pps+"`, `"prop"` or `"solo"` |
| `min_payout` | Base units |
| `stats` | Optional `https://` URL of the pool's `/stats`, for display only |
| `listed` | Date added (Unix seconds) |

- **Every lane in the list is TLS with a fingerprint.** A plain-stratum entry is refused by the wallet and by the signing tool. Simple mode never makes a plain connection.
- Only the CPU (RandomX) and GPU (KawPow) lanes: those are what the wallet and `kstd-miner` mine. SHA-256 and Scrypt pools are for mining machines and appear on the website's `/pools` page, not in the wallet.
- An entry may not carry the official pool's host, address or fingerprint; the official pool comes only from the release.
- No payout address may appear in two entries, so every block counts for at most one pool (its lane comes from the block's header). The signing tool refuses such a list, and the wallet drops it.
- All text is rendered as plain text with control and bidirectional characters stripped (engineering rules).

### Listing criteria for the wallet

The `/pools` criteria, plus what the wallet needs to connect safely:
- working on mainnet (testnet lists may list testnet pools for testing);
- its fee shown publicly; no payment asked or taken for a listing;
- a TLS stratum port with a long-lived certificate whose fingerprint it publishes (`kstd-pool serve --tls-listen` prints it);
- it speaks Keystead's stratum on the lanes it lists (`kstd-pool`, or anything that passes the same test against the wallet's miner);
- an operator contact;
- every payout address its blocks pay their finder share to is registered in its entry (owner, 2026-12-16). A pool found paying its blocks to addresses it hasn't registered, so that they don't count toward its share, is delisted.

A listing is not an endorsement: Keystead doesn't check a pool's payouts or how it holds miners' coins. Added and removed by a reviewed change to the list's source file in the repository, never by self-registration. The website's `/pools` table and the public API's `GET /pools` are generated from the same source, so the three never disagree.

### Update cadence and removal

- Reissued at least every **30 days** (before the 45-day expiry), and at once when a pool is added or removed.
- The wallet checks with the announcements (every 12 hours, and at start).
- **Removal** is a new list without the entry. When the user's chosen pool is no longer listed, the wallet stops offering it: mining that is running carries on until it is stopped, and the next Start says "This pool is no longer on Keystead's list" and asks for a pool again, as on a first start (below). A pool removed for cause (for example, it stopped paying) gets a short reason in the list's `removed` array (`id` and plain-text reason, kept for 90 days), shown to its users once.

### An expired or invalid list

- **Invalid** (bad signature, wrong network, malformed, too large, lower `sequence`): ignored. The wallet keeps the last valid list it stored, if that hasn't expired. Nothing is shown unless the user opens the pool picker, which then says "The pool list couldn't be checked. The official pool is available."
- **Expired**: community pools are no longer offered for a new start. The official pool always is. A session already mining carries on until stopped.
- **None yet** (first start offline, or no key on that network): the official pool only.

### Simple mode (owner, 2026-12-16)

- **The pool is asked only on the first mining start.** The picker shows the official pool and every listed community pool, each with its share of its lane's blocks and, where it applies, the "Recommended" tag (below), plus solo mining. It opens **pre-selected on a Recommended pool**, or on the official pool when no pool qualifies (no valid list, or no listed pool is Recommended). The miner can pick any other; nothing is hidden or blocked. After that, Start is one step, with the remembered pool (by `id`); the pool is changed in Settings → Mining. This keeps Simple mode's mining start within 3 steps. (This replaces the earlier recommendation that the official pool be the preselected choice.)
- **Which Recommended pool is pre-selected** (approved by the owner, 2026-12-16): the one with the lowest lane share; ties broken by the per-install shuffle order below. For a machine mining both lanes, each lane's pre-selection is made separately.
- Order: the official pool first, community pools below it in an order shuffled once per install, so the list doesn't steer everyone to the same pool (as first recommended; decided with the plan, Q14; the official pool first confirmed by the owner, 2026-12-16).
- When the selected pool is a community pool, the picker shows under it, before Start: "This pool is run by <operator>, not by Keystead. It holds your mining rewards until it pays you, and Keystead doesn't check its payouts. Its fee is N%." The button reads "Mine with this pool". (Approved by the owner, 2026-12-16: on the picker itself rather than a separate confirm screen, so the first start stays within 3 steps.)
- Mining stays opt-in: choosing a pool never starts mining, and the pre-selection is only a starting point for the first start, which the miner confirms.

### The Recommended tag (owner, 2026-12-16)

Replaces the earlier idea of a "Large pool" label for pools above 25% (taken from the public API).

**What the owner decided:**
- Per lane, the wallet computes each listed pool's share of the blocks found on that lane over the last 24 hours, **from the chain only**, never from hashrate a pool reports and never by contacting pools.
- "Recommended" goes to **up to 3** pools per lane with the lowest shares, among pools that are online; pools tied at the cut-off are all tagged. **No pool above 25% of its lane gets it, the official pool included.**
- **"Online" means the pool found a block on that lane in the window** (below), read from the chain. The wallet never probes pools: the picker never sends the user's IP address to any pool.
- **Pools are identified by payout address only.** Blocks paying an address no entry lists count as solo or unknown. A pool hiding blocks behind unregistered addresses is delisted (Listing criteria).
- **Cancelled blocks don't count** toward any pool's share.
- Every pool's lane share is shown, tagged or not. No pool is hidden or blocked for its share; the miner always chooses. One line in the picker explains: "Recommended pools are smaller, which helps keep Keystead decentralized."
- Solo mining stays an option, never tagged.
- `kstd-miner` prints the Recommended pools at start, from the same logic (see "kstd-miner").

**How it is computed** (the record's reading of the decision; items marked *proposed* are settled with the implementation's review):
- **A pool's blocks.** Each list entry names, per lane, every address its blocks pay their finder share to (`payout_addresses`); the official pool's come from the release, with its other details. A block counts for a pool when its coinbase's finder outputs (the outputs after the fund and vote outputs, `docs/spec/consensus.md` §7 rule 6) pay one of that pool's addresses. A Keystead coinbase carries no free data field for a tag (every coinbase output is a payment, §7 rule 7), and an address is the stronger identifier anyway: anyone can copy a tag, but a block that pays a pool's address gives that pool the reward.
- **The window:** the last **1,440 blocks** of the wallet's best chain up to its tip (all four algorithms; about 24 hours at 60 seconds a block). A lane's blocks are those among them whose header `algo` is that lane's: 2 for the CPU lane (RandomX, a native proof and a Monero merge-mining proof alike), 3 for the GPU lane (KawPow). A block cancelled by the next block's votes is left out (*reading:* out of the lane's total as well as every pool's count, so it neither adds to nor dilutes any share, and it doesn't make a pool online).
- **The share** is a pool's blocks on the lane divided by the lane's blocks in the window, in integer arithmetic; "above 25%" means `pool_blocks × 4 > lane_blocks`. Blocks paying unlisted addresses stay in the lane's total and count for no pool. Shown as a whole percent ("8% of CPU-mining blocks in the last day"). A lane with no blocks in the window shows no shares and tags no pool.
- **Light mode** checks the same thing against the chain: headers give each block's `algo`, and block filters cover every output lock (§4.5), so the wallet tests the listed payout addresses against each block's filter and downloads only the blocks that match, to read their coinbase. It also needs to know which of those blocks were cancelled (from the following block's votes); how it learns that is settled with the implementation. Nothing is taken from a server's word.

## Advanced mode and kstd-miner

### Fingerprint format and pinning (decided, owner 2026-12-16)

- **SHA-256 over the certificate's DER encoding**, 64 hex digits, colons allowed, either case: the format the official pool already uses (`crates/miner/src/tls.rs`) and the one XMRig's `--tls-fingerprint` takes, so a pool publishes one value for every miner.
- Rejected alternative: SHA-256 of the SubjectPublicKeyInfo, which survives a certificate reissued on the same key, but which XMRig and most miners can't check. Pools are asked instead to use a long-lived certificate (as the official pool does) and to announce a new fingerprint before changing it.
- The client trusts exactly the pinned certificate; no certificate authority, names or dates are checked, and rustls still checks the handshake signature against that certificate's key. TLS 1.3 only for pools named by the user, as for the official pool (third-party `kstd-pool` serves 1.2 and 1.3; the client offers 1.3).
- There is no `stratum+ssl://` without a fingerprint: an encrypted connection the client can't authenticate protects nothing against the attack in ADR 0118, and would read as safe.

### Wallet (Advanced mode)

- Settings → Mining → Pool, per lane: a URL field and a fingerprint field. `stratum+ssl://` needs the fingerprint; `stratum+tcp://` needs none and shows the warning below.
- The official pool's addresses keep ADR 0118's rule: its plain port is refused, and its TLS port uses the built-in pin, whatever is typed.
- The same `pool_target` check as today, extended to take a user fingerprint for any host.

### kstd-miner

- `kstd-miner pool --address <addr>` with no `--pool`: the official pool, as today.
- `kstd-miner pool --address <addr> --pool stratum+ssl://host:port --tls-fingerprint <64 hex>` (per lane: `--pool`/`--tls-fingerprint` for the CPU lane, `--gpu-pool`/`--gpu-tls-fingerprint` for the GPU lane), and the same keys in its config file.
- `--pool stratum+tcp://host:port`: accepted with the warning, printed at start and kept in the status line as `UNENCRYPTED`.
- **`kstd-miner` keeps the official pool as its default** (owner, 2026-12-16): with no `--pool` it mines with the official pool, as today. **At start it prints the lane's Recommended pools** (name, operator, fee, lane share, URL and fingerprint, as plain text with control and bidirectional characters stripped) and how to use them: `--pool stratum+ssl://host:port --tls-fingerprint <64 hex>` (or `--gpu-pool`/`--gpu-tls-fingerprint`). It never switches pool by itself. This replaces the earlier recommendation that `kstd-miner` not fetch the list: it now needs the signed list and the lane shares.
- **The list**: fetched and checked exactly as the wallet does (same URL, same keys, verify-then-parse, sequence and expiry), with the same code shared, not a second copy. A failed or missing list only drops the printout; mining starts as usual.
- **The shares** (owner, 2026-12-16): when `kstd-miner` is given a node (`--rpc-url`, as solo mining uses), it counts the window from that node's blocks over RPC, from the chain, as the wallet does. With no node, it takes the figures from the public API and labels them in the printout as "from the Keystead API, not checked against the chain".

### The plain-connection warning

Wallet (shown in the settings and on the Mine screen while mining, not dismissable for that pool):

> This pool connection isn't encrypted. Someone on the network between you and the pool could send your mining elsewhere or change where your rewards are paid, and you wouldn't see it. If the pool offers an encrypted address (stratum+ssl) and a fingerprint, use those.

`kstd-miner`, at start:

> WARNING: unencrypted pool connection. Anyone on the network path can redirect this miner or change its payout address. Use stratum+ssl:// with --tls-fingerprint if the pool offers it.

## What stays the same

- The official pool: built into each release with its pin (ADR 0118), no fallback to plain, the 1% fee split (0.5% dev, 0.5% LP) in every coin it earns. In Simple mode it is pre-selected on the first start only when no pool is Recommended (above); `kstd-miner` keeps it as its default. Its mainnet details (`MAINNET_POOL`, `official_pool::MAINNET`) are filled in like the other launch values. It runs on mainnet at launch, outside miners' balances and payouts included (owner, 2026-12-16; `docs/plans/kstd-payout-service.md` Q10, ADR 0105's addendum of that date).
- Mining is opt-in, never automatic, always visible. `kstd-miner` has no dev fee.
- No key, seed or signature is ever shared with a pool: a pool gets the wallet's receive address as its login.
- Consensus is untouched.

## Consequences

- Miners on mainnet get a real choice of pools from launch of the code, which spreads hashrate; Simple-mode users only ever connect encrypted and authenticated.
- A new offline key per network to make and hold (the pool-list key), with its mainnet slot empty until the launch keys are made.
- The project takes on a light curation duty: reviewing listing requests against the criteria and reissuing the list at least monthly. The list says plainly that a listing is not an endorsement.
- Advanced-mode users can still choose a plain connection; the warning makes the risk plain, and it stays their choice.
- Pools that want Simple-mode users must run TLS with a stable certificate, which raises the bar slightly for small pools.
- The Recommended tag steers new miners toward smaller pools, the official pool included only while it is at or below 25% of its lane. Each list entry must name its payout addresses per lane, and the wallet reads up to 1,440 blocks' coinbases (in light mode, only the blocks whose filters match) to compute shares.
- A Simple-mode user's first mining start includes the pool picker, pre-selected on a Recommended pool; later starts are one step.
- `kstd-miner` now fetches the signed list (and, with a node, reads the window's blocks) to print the Recommended pools: one more piece of remote input for a headless miner to check, which it does with the wallet's own code.
- The wallet never contacts a pool to rank it, so opening the picker reveals nothing to pools.
- Effort: about 5–6 days (plan §5), after third-party `kstd-pool` (plan §4).
