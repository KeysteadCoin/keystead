# 0026 — `kstd-miner` status API, clean stop, and the wallet's config export

Date: 2026-10-14 · Status: accepted and built (owner: "go with your recommendations"). Design: `docs/design/kstd-miner.md` (Monitoring). Builds on ADR 0006; ADR 0016 #7.

## Decisions

1. **Status API (`--api 127.0.0.1:4068`), off unless asked for.**
   - **Read-only endpoints:** `GET /summary`, `/devices`, `/pool`, all JSON. `/summary` includes `fee_percent: 0`. `/pool` reports solo mode and whether the node answers, never the node's address or token.
   - **Control:** `POST /pause` and `/resume` exist only with `--api-token` (16+ characters), sent as `Authorization: Bearer <token>`.
     - The token is compared in constant time.
     - With no token configured, control answers 403 whatever is sent.
   - **Local only by default:** a non-loopback bind is refused unless `--api-allow-remote` is given, and then it prints a warning.
   - **DNS-rebinding guard:** on a loopback bind, requests must carry a local `Host` header (`127.0.0.1`, `localhost`, `[::1]` or the exact bound address, with the right port). A web page therefore cannot reach the API by pointing a domain at 127.0.0.1. Two `Host` headers are refused as ambiguous.
   - **No browser reads across sites:** no CORS headers are sent. `Cache-Control: no-store` and `nosniff` are set.
   - **Pause semantics:** a user pause (new `PauseReason::ByUser` in the shared core) holds mining back whatever the machine reports. Resuming never overrides a battery or heat pause.
   - **The server is a small, strict one on the standard library**, not `tiny_http`.
     - The independent review found that `tiny_http` 0.12 reads unread request bodies on the server thread with no timeout, and allocates whatever `Content-Length` claims. One client could hang shutdown forever or crash the process.
     - The strict server reads only the request line and headers: at most 8 KiB, within 3 seconds.
     - It refuses any request that announces a body (413).
     - It serves one connection at a time and always closes. A hostile client can hold up the status API for a few seconds at most, never the miner or shutdown.
   - **The status port is taken before mining starts**, so a clash is reported at once.
   - **Problems are reported as a fixed category.** The underlying error text can contain the node's address, which the API never repeats.
   - **Pause and resume answer with the real state**, which may still be a battery or heat pause.
2. **Clean stop on Ctrl-C.** `solo` prints a last summary line (text or JSON), stops the API and the miner threads, and exits 0. A second Ctrl-C quits at once (exit 130). This uses the `ctrlc` crate, the one new dependency: cross-platform Ctrl-C handling isn't possible with the standard library alone.
   - `--api-token` given on the command line prints a warning, because process lists show it; `KSTD_API_TOKEN` or the config file is preferred. A remote bind warns that traffic, including the token, is unencrypted.
3. **One config writer for both front ends.** `keystead_miner::ConfigFile::to_toml` writes the commented config that `kstd-miner init` saves. The wallet's Mine tab (Advanced) offers **"Export my settings for kstd-miner"** with the same writer.
   - The export fills in this wallet's current receive address, the network and the chosen threads. It holds no secret.
   - A `kstd-miner` test checks that the export is a valid config.
   - The tab explains that `kstd-miner` mines against a Keystead node, not the wallet app.

## Follow-up for the owner

- **The node's RPC server also used `tiny_http` 0.12**, with the same unread-body hang. Fixed in ADR 0027.

## Not done (unchanged plan)

- The live TUI (`--tui`): it needs a terminal library and is nice-to-have.
- CPU affinity and huge pages: they matter with RandomX (phase 5).
- GPU/KawPow (phase 5) and pool mode/stratum (phase 6).
- HiveOS/mmpOS packaging and signed releases, with release engineering.

## Effect on existing data

None. No consensus change. Existing config files stay valid; the API keys are optional.
