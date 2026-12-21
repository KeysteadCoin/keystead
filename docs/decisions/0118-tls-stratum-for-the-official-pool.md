# ADR 0118: TLS stratum for the official pool

**Status:** accepted (owner, 2026-12-08). Settles the open question on TLS stratum. **Built** on `fix/pool-endpoints` (2026-12-09), separately reviewed; live once the pool server runs it and a release ships the wallet.

## Context

squ11z1 reported that the wallet trusted the official pool's plain-HTTP `/stats`. The owner rated the finding **High** (the pool endpoints review). The core of it is that stratum is plain TCP. Someone on the network path can send miners to their own pool, or rewrite the login's payout address on its way to the real pool. Either way the miner's earnings are taken silently, from the wallet's miner and from `kstd-miner` alike. The `/stats` and `/miner/` parts are fixed on `fix/pool-endpoints`: details are built into the release, and the HTTP side moves to `https://pool.keysteadcoin.com`. Cloudflare's free plan can't carry raw TCP, so stratum's TLS has to end on the pool server.

## Decision

- **Build TLS stratum for the official pool before genesis if it fits; otherwise ship it in the first mainnet update.** Until then, the plaintext-stratum part of the finding stays open in the review record.
- **Shape**, as the open question's recommendation proposed. The owner accepted the build; this shape is confirmed with the implementation's review:
  - **Pool (`crates/pool`):** a TLS listener (rustls) on its own port for the RandomX and KawPow lanes, beside the plain one. Same protocol, limits and fuzzing as the plain listener.
  - **Key:** a long-lived key on the pool server. Its SHA-256 fingerprint is built into the release beside the other official pool details (`OfficialPool`), and clients pin it. No CA renewals, and pinning is stronger than trusting any CA. Replacing the key needs a release, as moving the pool does.
  - **Wallet and `kstd-miner`:** both use the TLS port with the pinned fingerprint by default for the official pool, through `crates/miner`'s stratum client. Neither falls back to plain TCP for the official pool. Advanced mode can still name another pool, including plain `stratum+tcp://` ones.
  - **Other miners:** pool docs give the fingerprint for clients that pin it (XMRig's `--tls-fingerprint`). Check each GPU miner's TLS support against its current docs before listing it.
  - **Mining machines (ASICs):** most firmware has no TLS, so the SHA-256 and Scrypt lanes stay plain. That residual risk is recorded in the review record and decided with how the founder's SHA-256 and Scrypt lanes are mined on mainnet and the official mainnet pool's built-in details (both still open; ADR 0066 is related).
- Separate review, as for any new network listener and hostile input.

## As built

- `kstd-pool serve --tls-listen 0.0.0.0:3443 --tls-cert <PEM> --tls-key <PEM>` (the pool server's key: `/etc/keystead/pool-tls.{key,crt}`, made by `tools/seed-node/pool.sh` if missing and never replaced by it; the pool prints the fingerprint at start). TLS ends in the pool; a relay thread hands the miner's lines to the same handler as a plain connection, with the miner's own address for its limits and strikes. A handshake must finish within 10 s, and a failed one is a strike.
- The wallet's official CPU and GPU lanes are `stratum+ssl://162.35.47.84:3443`, pinned to `0dcea4fb…c9d6` (`TESTNET_POOL.tls`). A `stratum+ssl://` address to any other host or port is refused, and so is the official pool's plain port: no fallback. The client speaks TLS 1.3 only; the pool takes 1.2 and 1.3 for other miners.
- `keystead_common::relay`: a checked loopback pair and a byte relay (std only), so neither side's stratum code changed.
- `kstd-miner` has no pool mode yet; when it gets one, it uses `PoolWork::connect_tls` the same way.

## Consequences

- Effort is about 1–2 days on the pool and about a day on the client, plus tests and review.
- The pool's TLS key becomes an operational secret on the pool server. Back it up offline; a leaked key means a new key and a release.
- Not consensus.
