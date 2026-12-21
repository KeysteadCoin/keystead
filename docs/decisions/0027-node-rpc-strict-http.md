# 0027 — The node's RPC server: strict HTTP on the standard library

Date: 2026-10-15 · Status: accepted and built (owner: "go with your recommendations, fix the node RPC"). Follows the finding in ADR 0026.

## Problem

The RPC server used `tiny_http` 0.12. An independent review of the miner's status API (ADR 0026) found two problems in that library:
- It reads any unread request body on the server thread, with no timeout, when the request is dropped.
- It allocates whatever `Content-Length` a client claims.

The node's RPC rejected bad tokens without reading the body, so **a caller without the token** could:
- hang the single RPC thread with a body that never arrives, cutting off `kstd-miner` and `kstd-cli`;
- crash the thread or the node with a huge claimed length.

The RPC listens only on 127.0.0.1, so the exposure was other programs and users on the same machine.

## Decision

`crates/node/src/rpc.rs` now serves HTTP itself, strictly, on the standard library. `tiny_http` is removed from the workspace.

- **Order of checks:** a well-formed request line and headers (at most 8 KiB, within 1 s; a local caller needs microseconds), then `POST`, **then the token**, and only then the body. A caller without the token never makes the node read or store more than the head.
- **The body:**
  - needs `Content-Length` (411 without it);
  - may be at most `MAX_BODY`, a maximum-size block in hex plus JSON (413 above that, refused before reading);
  - must arrive within 30 s.
  - Chunked bodies are refused.
- **Headers:** a second `Authorization` or `Content-Length` header is refused as ambiguous.
- **Concurrency:** each connection gets its own thread, counted in two budgets:
  - up to 64 still sending their head, before the token is known;
  - up to 16 that have shown the token and are being served.
  Connections that never authenticate cannot crowd out real callers, and every connection is cut off by its deadlines. Beyond a budget, the answer is 503 straight away; nothing is queued. A slot is freed even if a request's thread panics, and a failure to start a thread answers 503 instead of stopping the server.
- **Responses:**
  - They are written within a 30 s total deadline, so a client reading slowly cannot hold a slot.
  - The server closes politely: it stops sending, then reads away up to 64 KiB of anything the client was still sending. That way a refused client sees the answer instead of a connection reset.
  - `Expect: 100-continue` (sent by curl) is answered.
  - A call arriving as the node stops is not started.
  - Every response closes the connection. The JSON-RPC format is unchanged: `kstd-cli`, `kstd-miner` and the tests talk to it exactly as before.
- **Shutdown:** the listener is polled, so shutdown is noticed within 20 ms, and every connection ends within its deadlines.

## Independent review (all findings fixed)

The order of checks, size bounds, token comparison, slot release, ureq compatibility and shutdown were all confirmed sound. Fixed:
- **Resets on refusal:** closing on unread data could turn refusals into resets. Now closes politely; the miner's status API got the same fix.
- **Slot starvation:** unauthenticated connections could hold all 16 slots. Now there are separate budgets and a 1 s head deadline.
- **Thread start:** a failure to start a thread could stop the server.
- **Slow writers:** the write timeout was per write instead of total.
- **Head scan:** the scan for the end of the head was quadratic.
- **Smaller items:** `Expect: 100-continue` and calls during shutdown.

## Why not keep a library

- **Needs:** one endpoint, small requests, local callers.
- **Cost:** a strict reader is about 150 lines we can bound and test completely.
- **Libraries:** a general HTTP library brings parsing paths and buffering behaviour we would have to audit anyway, as `tiny_http` showed.

The miner's status API (ADR 0026) uses the same approach. Merging the two into one shared module would be a separate refactor.

## Tests

`crates/node/tests/network.rs` (`rpc_refuses_hostile_requests_without_hanging_or_reading_them`):
- an unauthenticated 1 GB claimed body (401 at once);
- an over-limit body with the token (413);
- chunked (400), no length (411), GET (405), endless headers (431) and doubled headers (400);
- a client stuck mid-body not delaying a normal call;
- 16 unauthenticated connections not locking out a real caller;
- 503 beyond each budget, with recovery after;
- a wrong token followed by a body still being read cleanly;
- a trickled head being cut off at the deadline;
- HTTP/1.0;
- `Expect: 100-continue`;
- `stop`.

## Effect on existing data

None. No consensus change, and no change to the RPC methods or their results.
