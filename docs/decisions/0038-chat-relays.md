# 0038 — Chat relays (phase 7, M2)

Date: 2026-10-17. Status: accepted (owner: "go with your recommendations, start the M2 plan", then "go with your recommendations, start M2a", then "commit M2a then start M2b"). Builds on ADR 0037 (the chat core).

## The goal

Two wallets that are never online at the same time can still connect and chat. A **relay** holds sealed envelopes until their recipient fetches them. Relays can't read messages, and the wallet treats every relay as hostile.

## Decisions

1. **Who runs relays: any node started with `--relay`.**
   - Service-node registration isn't built yet, so for now relays are nodes that opt in.
   - The wallet uses the server list the user already enters for light mode (ADR 0034); any server on it that offers relaying can be used. A built-in seed list stays a launch item.
   - Once registration exists, it only changes how relays are found.
2. **Home relays.** Each person names up to 3 relays, in the signed invite and in the hello. A `Relays` message tells contacts when the list changes.
   - The sender posts each envelope to all of the recipient's home relays, so one relay that is down or drops messages isn't enough to lose it. The recipient fetches only from its own.
   - Rejected: every relay copying every message to every other (storage and spam grow with every relay), and mapping each mailbox to a fixed group of service nodes (the right long-term design, as in Session/Oxen, but it needs an on-chain list of registered nodes).
   - Cost: an invite shows which public relays its maker uses.
3. **Only a mailbox's owner can read or delete it, on each relay separately.** *Changed after the first and second reviews (below).*
   - A mailbox has a **key**, an Ed25519 signing key (`ed25519-dalek`, the same crate vodozemac uses) that only its owner holds, and an **address**, `SHA256("KSTD/chat-mailbox-address/v1" ‖ public key)`, which the owner gives to the people who write to it.
   - Each relay files envelopes under a **relay ID**, `SHA256("KSTD/chat-relay/v1" ‖ salt ‖ address)`. The salt is the relay's own, random, made with its store and published in its terms.
   - **Posting** needs only the relay ID. **Fetching and deleting** need a **proof**: the public key and a signature over `"KSTD/chat-relay-open/v1" ‖ salt ‖ challenge ‖ public key`, where the challenge is random and fresh for each connection (sent with the terms).
   - So the key never leaves its owner, and a proof made for one connection is of no use on another. A sender can post but can't read or delete, and nor can anyone who saw an invite.
   - **A relay can try to pass on another relay's salt and challenge** as its own, to get a proof it can use there (review round 3). Relays have no identity a wallet can check yet, so **the wallet guards against it (M2c):** it asks all of a mailbox's relays for their terms before signing anything, remembers each relay's salt, and never signs for a salt another relay endpoint has shown it. The lasting fix is encrypted connections to relays with keys of their own (Noise), bound into the proof.
   - **The mailbox key is used for nothing else:** never the Olm identity, never a wallet key. Its public key is shown to relays, so reusing a key would link the mailbox to that identity and have one key signing for two protocols.
   - The salt makes the IDs differ between relays, so a relay can't use the IDs it sees posted to to flood the same mailbox on the others. Since proofs carry the mailbox's public key (review round 2), a relay that serves the mailbox's owner could compute the mailbox's address and its ID on every other relay, and keep it full there (pentest 2026-10, F-23). **Closed by a mailbox key per relay (ADR 0086 item 12, built below):** the key a relay sees opens the mailbox on that relay only, and says nothing about it elsewhere. The sender also keeps a message until most of the recipient's relays acknowledge it.
   - The anti-spam stamp covers the relay ID.
   - **Effect on the chat core (M2b):** each person's incoming mailboxes come from keys only they hold. The invite carries the address of the inviter's invite mailbox (not a secret it is derived from), the hello carries the address of the invitee's mailbox for the session, and the welcome the inviter's. This replaces ADR 0037's mailboxes derived from a seed both sides know.
4. **Relay limits,** all adjustable:

   | Limit | Default |
   |---|---|
   | Envelope size | 32 bytes to 21 KiB (the chat core's 20 KiB body plus framing) |
   | Per mailbox | 1,000 unread envelopes or 4 MiB; then new posts are refused |
   | Whole store | 1 GiB of envelopes, 4 million records |
   | Kept for | 30 days |
   | Stamp | 18 bits; 20 once the store is half full, 22 at three quarters; one bit more for each doubling of the last 10 minutes' posts over the day's average (counted from 1,000 posts per 10 minutes), at most 4 more; a first message 2 bits more again (ADR 0086 items 13 and 14). Never above 24, which clients refuse to exceed |
   | Per relay ID nobody fetched in 7 days | 1 MiB; past it a post is "mailbox full" (ADR 0086 item 14) |
   | Posts per address | 120 a minute (IPv6 counted by /64); a whole IPv4 /16 or IPv6 /48 at most 16 times that, and an IPv6 /32 at most 4 times a /48 (ADR 0086) |

   - **A full mailbox or store refuses new envelopes. It never pushes out held ones,** so spam can't erase real messages.
   - A relay holds an envelope once per mailbox. A read envelope is deleted but its hash is kept until it would have expired, so a replay or a retry isn't delivered twice.
5. **P2P protocol version 4** (no consensus change). Nodes must match exactly, so development nodes upgrade together, as in ADR 0034.
6. **Chat-core changes (M2b):** mailbox keys and addresses (decision 3), home relays in the invite and hello, `Body::Relays`, copies recognised before decrypting (remembered at least as long as relays keep envelopes), and a sealed outbox written in the same transaction as `send` (so a crash between sending and posting can't silently lose a message).
7. **Sync engine (M2c):**
   - fetch, process conversation mailboxes before invite mailboxes, commit, then acknowledge;
   - copies of a message sent on several sessions go out at random moments 2–30 seconds apart;
   - poll every 30 seconds while the app is open;
   - ask for the terms first on each connection (for the challenge), and ask again after a post refused for its stamp (the stamp rises as a relay fills); retry at the higher of the new terms and two bits above the old, at most 3 times per relay;
   - remember each relay's salt and refuse to sign proofs for a salt another relay endpoint has shown (decision 3), with a test of a relay echoing another's salt and challenge;
   - refuse to connect to loopback, private or link-local addresses named by a contact (only the user's own list may name those, for testing).
   - **A fetch cursor belongs to one set of mailboxes on one relay.** When a mailbox is added to the set (a new invite or session), the next fetch starts from 0, or envelopes it already holds would be skipped.
   - An empty reply marked "more" means the relay is busy: ask again later, not at once.
8. **Chat backup on relays (M2d):** in a mailbox whose key comes from the wallet seed, in chunks, newest wins, at most 256 KiB (built, below).
9. **Deferred:** published one-time keys (reconnecting after a restore without a new invite).

## M2a: the relay (built)

**Messages** (`crates/wire`, commands 22–28):

| Request | Reply | Limits |
|---|---|---|
| `GetRelayTerms` | `RelayTerms`: none (not a relay), or salt, this connection's challenge, stamp bits, largest envelope, retention | |
| `RelayPost { relay_id, envelope, nonce }` | `RelayPosted { relay_id, envelope_hash, result }`, always | envelope 32 bytes to 21 KiB |
| `RelayFetch { proofs, after }` | `RelayItems { items, more }`: each item's relay ID, arrival number, arrival time and envelope, in order of arrival, after the cursor; mailboxes whose proof fails are left out | ≤ 64 proofs; ≤ 500 items and 512 KiB per reply (at least one item) |
| `RelayAck { proof, hashes }` | none | ≤ 500 hashes |

A post's result is one of: stored, already held, mailbox full, relay full, bad stamp, bad size, rate limited, not a relay, or failed (the relay's own error). Every flag and result has exactly one encoding.

**The stamp** moved from `crates/messaging` to `crates/wire` (it is the relay protocol's, and the poster is the sync engine, not the chat core), and now covers the relay ID.

**The store** (`crates/relay`, its own crate so it can be fuzzed without building RocksDB):
- SQLite in `<datadir>/relay.db`, apart from chain data. One node per store (exclusive lock), every change one transaction, `synchronous = FULL` so a post answered "stored" survives a power cut, and `secure_delete` so read envelopes don't linger in free pages. The write-ahead log is cut back to 64 MiB after large clearings.
- The salt is made once, with the store, and kept in it. Proofs are checked (strict Ed25519 verification) before the store is locked.
- **Every operation does bounded work:**
  - a fetch walks each mailbox's unread envelopes in order and merges them, stopping as soon as the reply is full: at most about 565 index entries (plus expired ones not cleared yet), whatever the mailboxes hold;
  - unread envelopes have their own (partial, covering) index, so read ones kept as hashes cost fetches and caps nothing, and those queries never touch the table;
  - expired records are cleared on a timer of their own (every 30 seconds, apart from the keepalive) in batches of at most 1,000 records and 8 MiB, pausing 5 ms between batches so waiting posts and fetches go first, and for at most 100 batches or a second a run; fully on opening.
- Arrival numbers are never reused, so a client's cursor never skips a new envelope.
- An expired copy is no longer served at once, and doesn't make a new post of the same envelope "already held".
- Use is counted in memory, checked against the disk by the tests and the fuzzer. `max_bytes` counts envelope bytes; records, indexes and the log add roughly 100 bytes a record and up to 64 MiB.
- **Rate limits** are counted in fixed memory (count-min sketches with a random hash key, 4 rows of 4,096 counters, conservative update), one for addresses and one for blocks. Nothing can fill them up: a count can only be overstated by collisions, and pushing a newcomer's count to the limit takes about 4,096 × the limit posts a minute (some 490,000 stamped posts at the defaults), where a table of addresses was full after about 8,000. Only posts with a valid stamp count, so the limits can't be filled for free. The window is fixed, so a poster can get up to twice the limit across its edge.

**The node:** `kstd-node --relay` (with `--relay-stamp-bits`, `--relay-max-mib` and `--relay-days`). Each connection to a relay gets its own random challenge (if the system's randomness fails, that connection is not served as a relay). An acknowledgement costs as much as a fetched mailbox, plus 64 bytes a hash, since its proof is checked too. Relay requests are charged to the same per-peer serving budget as light-wallet requests. A fetch costs 16 KiB per mailbox up front (its proof is checked and its index read), plus what is sent, so one peer can make at most a few hundred full fetches a minute; over budget it gets an empty reply marked "more". A post over budget is answered "rate limited". A node that doesn't relay answers terms with "none", posts with "not a relay" and fetches with nothing. The store's lock is a leaf. The keepalive timer runs the relay's clearing.

**Tests:**
- the wire messages round-trip, and oversized or malformed ones are refused (bad flags, unknown results, an envelope one byte over, too many proofs or hashes, trailing bytes); addresses, relay IDs and proof messages are all apart, and differ between salts and challenges;
- the store:
  - held until read, and readable and deletable only by its owner's proof;
  - proofs refused when signed for another connection or another relay, damaged, signed by another key, or naming an address, a relay ID or a non-key; a bad proof among good ones leaves out only its own mailbox;
  - each relay filing a mailbox under its own ID, its salt kept across reopening, a challenge per connection;
  - copies held once, not delivered again after reading, and an expired copy posted again before clearing stored afresh;
  - stamps and sizes (one byte under the minimum, the minimum, the maximum, one byte over), and the stamp rising at half and three quarters full (a stamp for the old terms refused), never above 24;
  - full mailboxes and a full store refusing without pushing anything out;
  - expiry (not served at once, cleared by the timer, freeing room), and clearing in batches by records and by bytes;
  - rate limits (per address, IPv4 written as IPv6, IPv6 by /64, a /48 spread over a thousand /64s capped as a block, a new minute), and a hundred thousand addresses posting without locking out newcomers;
  - paging 64 mailboxes in order of arrival without gaps;
  - reopening (cursor numbers keep rising, expired envelopes cleared), one owner, a store of another layout and bad settings refused;
- a property test of random operation sequences: caps hold, counts match the disk, fetches return only unread, unexpired envelopes of the mailboxes asked for, in order, and **paging to the end returns exactly those, each once**;
- over real TCP: a node that doesn't relay; then a relay with a sender posting by address and salt, the owner fetching and acknowledging with a proof for their connection, the same proof replayed on the sender's connection reading and deleting nothing, a challenge per connection, and a peer fetching too much told to wait while others are still served.

**Fuzz target `relay_store`:** posts, fetches, paging to the end, acknowledgements (sometimes with another connection's proof or a damaged signature, which must delete nothing), clearing and time passing in any order, on a store with small caps that persists across inputs, with the property test's checks after every operation. `wire_message` covers the new messages.

## Independent review of M2a

### Round 1 (fixed)

Nothing critical. Confirmed: decoding is strict and bounded; the largest reply fits a P2P message; nothing can be read or deleted with a relay ID alone; arrival numbers never skip; the counts in memory match the disk on every path; the expiry boundaries agree; the relay's lock is a leaf; there are no panics.

Fixed:
- **(High) Cheap fetches could hold the store for long.** A fetch read up to 501 entries per mailbox for 64 mailboxes, and cost the asker 1 KiB. It now merges the mailboxes' lists and stops when the reply is full, and costs 16 KiB per mailbox.
- **(High) Anyone who knew a relay ID could flood that mailbox, on every relay.** Relay IDs are now salted per relay.
- **(Medium) One stamped envelope reposted from thousands of IPv6 /64s could fill the address table and lock out new posters.** (Reworked again in round 2.)
- **(Medium) Read envelopes kept as hashes slowed fetches and cap checks.** Unread envelopes now have their own index.
- **(Medium) Anyone who knew a mailbox could read and delete it, including the sender and anyone who saw an invite.** Fetching and deleting now need the owner's key (decision 3).
- **(Low)** A fetch over budget got no answer (now an empty reply marked "more"); an expired copy made a new post "already held"; empty envelopes were accepted (minimum 32 bytes); clearing was one unbounded delete; the byte cap's scope and the cursor rule were undocumented; and paging completeness, an expired copy posted again, a fetch over budget and the address table under a /52 were untested.

### Round 2 (fixed)

Nothing critical. Confirmed: each round-1 fix is real and complete; the fetch merge never skips or duplicates and `more` is exact; SQLite uses the partial index for fetches and caps (checked with `EXPLAIN QUERY PLAN`); the expired-copy handling and the counts are right on every path, rollbacks included; the busy reply can't amplify.

Fixed:
- **(High) One mailbox key worked on every relay.** The owner sent the raw key to each home relay, so any one of them (or anyone watching one connection) could read and delete the mailbox on all the others, defeating the three home relays. The key is now a signing key that never leaves its owner; fetching and deleting carry a signature bound to the relay's salt and the connection's challenge (decision 3).
- **(Medium) One clearing batch held the store for over 2 seconds** (10,000 records of 21 KiB with `secure_delete` and full syncs) and left a 221 MB log. Batches are now at most 1,000 records and 8 MiB, run from the node's timer with the store let go between them, and the log is cut back to 64 MiB.
- **(Medium) The address table could still lock out new posters once both levels were full.** Counting is now in fixed-size sketches that never fill (see the store, above).
- **(Medium) An IPv6 attacker with a /52 had 4,096 times one address's rate.** Blocks (IPv4 /16, IPv6 /48) are now limited on every post, and the stamp rises as the store fills.
- **(Low)** The fetch and cap queries read the table for each entry (the index now covers them); the bound on entries read left out expired ones not cleared yet, and the fixed rate window's edge was undocumented (both now documented).

Kept: the 64 statements a full fetch prepares (about a millisecond), and no answer to a fetch the store fails on (the client tries again, or another relay).

### Round 3 (fixed)

Nothing critical. Confirmed: no raw key is sent any more; proofs are checked with strict verification before the store is locked, and every forged or misplaced proof tried is refused; small-order and non-canonical keys and signatures are refused; proofs can't be replayed across connections; the clearing's batches and counts are right; the sketches' conservative update is correct and keyed; the stamp read under the store's lock is consistent; the relay's lock is a leaf everywhere.

Fixed:
- **(High) A relay could pass on another relay's salt and challenge** and use the proof it got there. The wallet's guard is now a requirement of M2c (decision 3), with its test.
- **(Medium) Unstamped posts counted towards the rate limits,** so they could be filled with no work. Only posts with a valid stamp count now.
- **(Medium) An acknowledgement cost 1 KiB for a signature check,** allowing thousands of checks a second per connection. It now costs as much as a fetched mailbox.
- **(Medium) Clearing barely let others in, and ran on the keepalive thread.** A plain unlock and relock usually wins the lock back, and a long clearing delayed pings and vote relaying. It now pauses between batches, stops after a second, and runs on its own timer.
- **(Low)** A challenge was made for every connection, also on nodes that don't relay (now only on relays, and a failure no longer drops the connection); stamps can be made to rise and fall around a threshold, costing honest posters a redo (bounded retries in M2c); the fuzz target stopped stamping once the stamp rose (it now stamps as asked); the mailbox key's single use was undocumented (decision 3).

## M2b: the chat core for relays (built)

`crates/messaging`, store layout 2 (layout-1 stores, which exist only in tests, are refused).

**Mailbox keys (decision 3).** Each of our mailboxes has its own random Ed25519 key, sealed in the store and used for nothing else. Others get only its address.
- **The invite (version 2)** carries the address of the invite's mailbox and the inviter's home relays, both signed. The shared secret is gone, so anyone who sees an invite can post a first message (as before) but can never read the mailbox.
- **The hello** carries the address of the invitee's mailbox for the session and their relays. **The welcome** carries the inviter's.
- Each session keeps our mailbox's key and, once known, their mailbox's address.
- A hello or welcome naming one of our own mailboxes is refused, so our messages can't be made to come back to us.
- No two of our sessions send to one mailbox, and an invite, hello or welcome naming a mailbox one of our sessions already sends to (which a relay could have shown a peer) is refused, so we can't be made to fill someone else's mailbox.
- `inboxes` returns our mailboxes' addresses (sessions first, then invites). `inbox_proofs(salt, challenge, now)` returns each with its proof for one relay connection, so the keys never leave the chat core. `receive` takes the address an envelope was fetched for.

**Messages wait for the welcome.** We learn their mailbox from their welcome. Until it comes, what we send on a session we made is encrypted at once but waits in the outbox, then is released, addressed, when the welcome arrives.
- Before any answer, a message still goes on every pending session (one copy each, as in ADR 0037), and each copy waits for its own session's welcome.
- So an invite's mailbox only ever carries the first message, and its address (which anyone who saw the invite knows) never reaches the conversation.

**The outbox.** Every envelope (hello, welcome, message, relay change) goes into a sealed outbox **in the same transaction as the session it advanced**. A crash before posting loses nothing.
- `outbox` lists what is ready, oldest first, with the address and the recipient's relays; `posted` removes an entry once a relay holds it.
- A first message keeps the relays its invite named. Everything else goes to the contact's relays as they are when it is posted, so a move applies to what is still queued.
- Waiting entries go with their session when it is dropped (a forged code, a cancelled one pruned, an old one past the limit); ready ones stay, since they need no session.
- Messages are capped at 500 per contact and 5,000 in all, so one contact whose relays never take them can't fill the outbox for everyone. First messages and welcomes have 1,000 places of their own above that, so new contacts can still connect. A full outbox refuses with `OutboxFull`, and nothing is sent or kept: it is temporary, and M2c must not acknowledge (delete from a relay) an envelope whose reading failed with it.
- Scanning an invite again returns its first message with the same outbox entry, never a second copy.
- `Contact::waiting` counts messages waiting for a contact's welcome, so the app can say "waiting for them to answer".

**Copies.** Every envelope read is remembered by a blind index for 60 days (longer than relays keep envelopes). A copy from a second relay, or a replay, is a `Duplicate` before anything is decrypted, not an error.

**Home relays.**
- Ours are kept sealed and are in the backup.
- `set_relays` changes them (1 to 3 distinct `host:port` names) and queues a `Relays` message to every contact we have a session with, all in one transaction: everyone is told, or nothing changes.
- **Each list has a version** (the time it was set, or one more than the last), carried in the hello, welcome and `Relays` message and in the backup. A contact's list is replaced only by a newer one, so a message delivered late (Olm reads messages in any order) never brings back relays they left.
- A contact's relays come from their hello, welcome or a `Relays` message (never empty), and are shown in `Contact::relays`. An invite's relays are used only for a contact we know nothing of yet: an invite can be old, and its list has no version.
- A `Relays` message is not kept in the history.

**Tests** (64 in all; the M1 ones updated):
- a message kept in the outbox across a crash, until posted;
- a copy known as one after reopening, then forgotten after 60 days (a replay then fails to decrypt and changes nothing);
- home relays through the invite, hello, welcome and a change, what is queued following the change, the hello keeping its invite's relays, bad lists refused, ours in the backup;
- our mailboxes' proofs made here, matching the addresses and verifying for one relay connection only;
- a hello or welcome naming one of our mailboxes refused;
- the outbox cap;
- what waited on a forged code dropped with it;
- messages sent before the welcome waiting for it, on every pending code, and released on the real one;
- relay lists read out of order (the newer kept), an old invite not bringing back relays, a change of relays telling everyone or no one, new contacts connecting while messages pile up (and a second scan not adding a copy), ready messages surviving their session, no two sessions sending to one mailbox and no invite naming ours, and messages counted as waiting;
- the M1 tests, with copies now `Duplicate`.

### Independent review of M2b (fixed)

Nothing critical or high. Confirmed:
- mailbox keys are random, sealed, wiped from memory, never in debug output or errors, and used only for relay proofs;
- only the real peer can set where our messages go: a hello is protected by Olm and its signature, and a welcome comes once, only on a session we made, and is checked against our own mailboxes;
- the outbox is written atomically with each session change on every path, and a refused send changes nothing;
- the record of envelopes read is checked before decrypting, written only on success and can't be poisoned;
- every M1 guarantee still holds;
- decoding stays bounded.

Fixed:
- **(Medium) An older list of relays could replace a newer one** (Olm reads messages in any order), and an old invite of a contact's could bring back relays they had left. Lists now have versions, and an invite's list is used only for a new contact.
- **(Medium) Changing our relays wasn't atomic:** a failure part-way left some contacts untold. It is now one transaction.
- **(Medium) The outbox could jam:** one contact with unreachable or empty relays could fill it, after which no one could even connect, and a second scan of an invite added a copy each time. Now there is a cap per contact, room reserved for first messages and welcomes, no empty change of relays, no copy on a second scan, and `OutboxFull` is documented as temporary.
- **(Low)** Ready messages were dropped with an evicted session (they now stay); an invite naming one of our mailboxes wasn't refused, and two sessions could send to one mailbox (both refused now); a session whose welcome never came gave no sign (`Contact::waiting`); an empty list doubled as "use the contact's relays" (an explicit flag now); the on-disk test missed invites' mailbox keys; ADR details.
- **(Low, for M2c)** Relays a contact names may be loopback or private addresses: the sync engine must refuse to connect to those when a peer supplied them.

**Fuzz target `chat_receive`** updated: the hostile contact and new people name mailbox addresses in their hellos, and the outbox is drained each round.
## M2c: the sync engine (built)

`crates/chat-sync`, its own crate rather than part of the app's core (as planned), so it builds and is tested and fuzzed without the app; the app wires it in M3.

**A round** (`ChatSync::sync`):
1. Every one of our home relays is asked for its terms: the connection's challenge, and its salt.
2. What our mailboxes hold is fetched from each relay we trust (the guards below), with proofs the chat store signs for that relay and connection (the keys never leave the store): up to 64 mailboxes per request, 20 pages per group of mailboxes on each relay.
   - Every round fetches from the start: acknowledged envelopes are gone from the relay, so what is there is unread, or was left for a local reason. (This replaces the per-relay cursor of decision 7: simpler, and nothing can be skipped.)
   - Items under an ID we didn't ask about are ignored.
3. Everything is read in order (conversations before invites).
   - What was read, was a copy, or can never be read (forged, tampered, for an invite already used, from a changed identity) is **acknowledged**, which deletes it from the relay.
   - What failed for a reason of this device's (a full outbox, a storage error) is not acknowledged, so it is read again next round.
   - If an acknowledgement is lost, the envelope is read again next round as a copy, then deleted.
4. The outbox is posted to each recipient's home relays, at the mailbox's address on each (ADR 0086 item 12), stamped as each asks (a first message two bits more). An entry leaves the outbox once most of those relays hold it, or every one answered and none refused it for now (pentest F-23; *changed from "once any relay holds it"*). **Only a relay's acknowledgement counts** (ADR 0086 item 13): a relay that is down, or whose connection fails, didn't answer, and is tried again on the normal schedule (after its rest), never counted as having answered. After 3 days an entry some relay holds counts as sent.
   - A post refused for its stamp asks for the terms again and retries at least two bits higher, at most 3 tries per relay.
   - A relay that is down, full or refuses is reported, and the others are still tried; an entry no relay took stays for the next round.
   - Between reading and posting, the round runs `Chat::announce_if_due`: sessions still speaking the older form offer our addresses once, and once all our relays are pinned, contacts are told about relays that weren't pinned when our mailboxes were named (below).

**The guards:**
- **One of our relays can't borrow another's identity** (review round 3 of M2a, and the review of M2c).
  - Each of our relays' salt is **pinned in the chat store** the first time it is seen, which survives restarts. The pin is set only in a round where all our relays answered, and only if no other relay showed, or is pinned to, the same salt.
  - Afterwards a relay is read only while it shows its pinned salt. A relay showing a salt pinned to another is never read. A relay whose salt changed is reported ("shows a different identity than before") and not read until the user removes it and adds it again.
  - So a hostile relay can't get a proof for one that is down or not yet seen, and turning on an honest relay later only gets the hostile one refused; the honest one is still read.
  - Pins of relays taken off the list go with them. Only our own relays count: a contact's relays can't make us stop reading ours.
- **A contact can't point the wallet at this machine or its network** (review of M2b).
  - The TCP connector's `PublicOnly` policy refuses relays a contact named at these addresses: loopback, private, link-local, site-local, shared, reserved, benchmarking, documentation, discard, multicast and unspecified. It covers IPv4, IPv6, and IPv6 carrying such an IPv4 inside (IPv4-mapped, IPv4-compatible, NAT64, 6to4).
  - Our own list may name any address; `Any` is for regtest and tests.
  - Names are looked up again on every connection, with a 5-second limit, and at most 4 addresses are tried.
- **Bounded work in every round:**
  - a relay that fails isn't tried again that round, and is left alone a minute, doubling up to an hour;
  - a round spends at most about 33 million proof-of-work hashes (a few seconds), and stamps are remembered rather than worked out again;
  - contacts take turns, one message each per pass, so one whose relays are slow or costly can't hold up the rest;
  - a round fetches at most 32 MiB.
- **Bounded memory.** Each relay connection keeps only the one reply a request waits for, and none it didn't ask for. A relay reply over 512 KiB is refused when decoded.
- **Posting is kept apart from reading.** Posts go over connections of their own, opened for the round and closed at its end, never the connection that carried our mailboxes' proofs. A contact's relays get no long-lived connection.
- **Copies for several mailboxes go out apart.** After the first mailbox a round reached (whatever the relay answered), an entry for another mailbox waits a random 2 to 30 seconds, and the report's `next_post_at` says when to run again. Messages to one mailbox go together.
  - This hides the link from someone watching the network. A relay still sees our address on every post, so it can link the mailboxes we write to; only Tor would hide that (Known limits).
**The report** lists what was read (copies left out), how many envelopes couldn't be read (and how many came from a changed identity, so the app can warn), how many entries were posted or are still unsent, problems by relay (never a key, mailbox or message), and `next_post_at`.

**TCP:** each relay is one P2P connection through the light client's (handshake, deadlines, bounded queues), which now keeps relay replies.

**Tests** (15):
- two people connecting and talking only through relays, everything read acknowledged and deleted, outboxes empty;
- one relay down, then one dropping everything: nothing lost;
- a relay repeating, inventing (under a real mailbox and under an unknown ID) and tampering: read once, the junk dropped, nothing stored;
- a crash before posting (a new engine posts it) and before acknowledging (read again as a copy, then deleted);
- one of our relays passing on another's salt and challenge: no proof signed for either, while someone else's honest relays are read as usual;
- copies for several mailboxes (hellos, welcomes and messages) going out apart, at the right times;
- a stamp that rose met on the next try;
- a new relay trusted only once all have answered (a hostile one showing a relay's identity while that relay is down gets nothing); a relay turning on another later, across reconnects and restarts, refused while the other is still read; pins dropped with a relay;
- a dead relay tried once per round, then left alone and tried again later, while another contact's message still goes;
- posts never over the connection that carried our proofs;
- a message with nowhere to go waiting;
- which addresses count as public, and a contact's relay on this machine refused;
- over real TCP, two wallets talking through two relay nodes, everything deleted after reading, and the strict policy refusing a contact's relay on this machine.

**Fuzz target `chat_sync`:** relays whose every answer comes from the fuzzer: terms (each relay's own salt, or another's), pages of items under real or made-up IDs, post results and failures. A round must never panic and always end. Each outbox entry that leaves must have been held by a relay, and the real conversation must still work afterwards.

### Independent review of M2c (fixed)

Nothing critical. Confirmed:
- proofs go only to our own relays, using each connection's own salt and challenge;
- acknowledgements go only for what was read or can never be read (local errors are never acknowledged), on the same connection as the fetch;
- an entry leaves the outbox only once a relay holds it, and all of a recipient's relays are tried;
- stamp retries are bounded;
- fetch paging is bounded;
- reading order and copies across relays are right;
- spacing's bookkeeping is correct;
- addresses are checked after lookup, on every connection.

Fixed:
- **(High) A proof could be signed for a relay that was down or not yet seen,** because salts were compared only among the relays that answered, in memory. Salts are now pinned in the chat store, and set only once all our relays have answered.
- **(High) One hostile home relay could stop us reading all the others,** because a shared salt refused both relays, for the life of the engine. With pins, only the relay whose salt doesn't match is refused.
- **(High) A round had no work or time budget,** and a relay that was down was tried again for every message (hours with a contact's relays blackholed), at up to 24 bits of stamp each. Now a failed relay is tried once per round with growing waits, lookups have a time limit, a round has a stamp budget, stamps are remembered, and contacts take turns.
- **(High) A contact's relay could make the wallet hold about a gigabyte,** by streaming replies it wasn't asked for into a connection kept forever. Now only the one awaited reply is kept, oversized replies are refused, and contacts' relays get no lasting connection.
- **(Medium)**
  - posts went over the connection that carried our proofs, linking us to the mailboxes we write to: they now have connections of their own;
  - a refused post didn't count as reaching the relay: it now does;
  - a round's fetches had no byte limit: now 32 MiB;
  - the fuzz target rarely reached the reading path and checked delivery by count: each relay now has its own salt, and every entry that left is checked;
  - tests for the guards were missing.
- **(Low)**
  - more address ranges are refused;
  - the spacing delay can no longer overflow;
  - a relay that stopped relaying is reported, not silently dropped;
  - the ADR wording is fixed.
  - The report's debug output was already safe: messages show their type only.

Kept as limits: an envelope a relay keeps returning that fails for a local reason is retried every round; a hostile relay of ours can inflate the "unreadable" count.
## M2d: the chat backup on relays (built)

The backup (ADR 0037: our identity, name, home relays and contacts, sealed under keys from the recovery seed) is kept on our home relays, so the recovery words alone bring chat back on a new device.

- **The backup's mailbox** is a mailbox like any other. Its key comes from the recovery seed (HKDF tag `KSTD/chat-backup/v1/slot`) and **differs from relay to relay**: it is derived again with each relay's salt. So only someone with the recovery words can read it or delete from it, and a relay (or someone watching one) can't find the backup's mailbox on another, nor link the two.
- **In chunks, each authenticated.** A sealed backup is at most 256 KiB, and an envelope at most 21 KiB, so the backup is split into at most 16 chunks of about equal size: `"KSTDBAK" ‖ version ‖ backup ID ‖ index ‖ count ‖ MAC ‖ data`.
  - The MAC is HMAC-SHA256 under a key of its own from the recovery seed (`KSTD/chat-backup/v1/chunk`), over the ID, index, count and data.
  - Chunks that don't check out are ignored before anything is put together, so nothing anyone else posts can spoil a set or crowd it out.
  - A set counts only when every chunk is there and the whole opens under the backup key. At most 32 sets are considered per relay.
- **Newest wins, relay by relay.** Each backup carries a counter inside its sealed part: the time, or one more than the last, which also carries over a restore. Each relay's backup is put together on its own, and a restore takes the highest counter across relays. A relay can withhold the newest backup, but can't forge one or spoil another relay's.
- **Saving** (`ChatSync::save_backup`), on each of our relays we trust (pinned, as for reading), over a connection used for nothing else:
  1. whatever in the backup's mailbox doesn't check out under our keys is deleted, and so is every backup of ours but the newest complete one, which stays until the new one is whole (so junk can't fill the mailbox and block saves);
  2. the new backup is posted, all of it or none: only if that relay's share of the round's proof of work pays for every chunk;
  3. once the relay holds it whole, the older one goes.
  - A backup not yet saved on every relay is posted again as it is (same ID, stamps remembered) on later calls, for up to a day.
  - A backup too large for relays (hundreds of contacts) is reported, not attempted.
  - The app saves after a change worth keeping (a new contact, new relays), and at least weekly, well within what relays keep (30 days by default). That is M3.
- **Finding it** (`find_backup`) on a new device, before there is a chat store, uses the relays the user names (1 to 3).
  - With no pins yet, a proof is signed only when every relay named answered and no two showed the same salt.
  - Nothing is deleted. Reading is capped at 10 MiB per relay.
  - The salts seen are returned, for the app to pin once the store is restored.
- **Limits:**
  - two devices on the same recovery words (an old one still running after a restore) replace each other's backups, and the one whose clock is ahead wins a later restore;
  - the counter of the last backup is kept unsealed in the store (it is a time).

**Tests:**
- the chunk format:
  - chunks split and come back in any order, at every size up to the cap, each fitting an envelope;
  - only authentic, complete sets come back;
  - a chunk changed anywhere (count, index, data, MAC) checks out no more and spoils nothing;
  - nothing checks out under another key;
  - made-up chunks can't crowd out the real set, and authentic sets are bounded too;
- the newest backup restored, with the counter counting on (also after a restore); the older one found when the newest is withheld; someone else's recovery words finding nothing; a tampered or forged newer backup passed over;
- through relays:
  - saved on two relays and restored on a new device, with the salts pinned;
  - a second backup replacing the first on each relay, and finding it deleting nothing;
  - a relay that missed the newest backup outvoted by another;
  - nothing read when a relay named doesn't answer, or shows another's identity;
  - junk posted into the backup's mailbox (claiming the backup's ID) spoiling nothing, and a mailbox filled with junk cleared by the next save;
  - a relay asking too much work skipped whole while the others are saved;
  - a backup finished later as it was;
  - reading messages never touching the backup.

**Fuzz:** `chat_decode` also reads its input as backup chunks, any byte anywhere. Nothing checks out without the key.

### Independent review of M2d (fixed)

Nothing critical. Confirmed:
- the slot key is separate from the other backup keys and is used only for mailbox proofs;
- chunk reading is bounded and can't panic;
- only sets that open count, and the counter is read from inside them;
- saving deletes only in the backup's mailbox, only after the new backup is whole there;
- a restore signs nothing unless all relays named answered with distinct salts, and deletes nothing;
- the counter carries over a restore.

Fixed:
- **(High) One hostile relay could spoil the newest backup everywhere,** by sending (or posting into the others) a chunk under the real ID with another count, since chunks weren't authenticated and all relays' chunks were put together at once. Chunks now carry a MAC, and each relay's are put together apart.
- **(High) Anyone who could post to the backup's mailbox could stop all future saves there,** filling it with junk that was never deleted. Saving now clears whatever isn't ours first, and the mailbox's key differs per relay, so a relay can't even find it on another.
- **(Medium)**
  - one relay asking for costly stamps could use up the whole budget, and partial sets were left behind: each relay now has its own share and gets all of the backup or none, and an unfinished backup is completed later as it was;
  - the cap on sets counted made-up and partial ones across all relays: now only authentic chunks, per relay;
  - the restore advised leaving out relays that are merely unreachable, and threw away the salts it saw: it no longer does, and returns them for pinning.
- **(Low)**
  - the slot key was the same on every relay and for life, and backup posts shared the connection carrying our proofs: now per relay, on a connection of its own;
  - a backup too large is reported;
  - a stamp rising mid-save is retried;
  - reading is capped per relay;
  - the fuzz split could never produce some bytes;
  - test gaps;
  - two devices on one seed, and the unsealed counter, are documented.
## ADR 0086 items 12–14 (built 2026-10-25)

Owner-approved in ADR 0086 after the 2026-10 pentest (F-22, F-23, F-24). Needs an independent review (ADR 0086, Consequences) before it is relied on.

### A mailbox key per relay (item 12)

- **Each of our mailboxes has a key of its own on each relay:** `HKDF(mailbox key ‖ relay's salt, "KSTD/chat-mailbox/v1/on-relay")`, the backup mailbox's derivation (M2d) under a label of its own (`seal::mailbox_key_on_relay`; the backup's slot key now goes through the same function, unchanged). The owner proves that key on that relay; senders post to its address there. A relay seeing the key in our proofs learns nothing of the mailbox on another relay.
- **The mailbox's handle** is still the address of its own key: what the chat core knows it by (sessions, rosters, the outbox, `Chat::receive`), never posted to by a new wallet.
- **Messages naming a mailbox carry one address per home relay** (in the order of the relays named): invite version 3, and new message types for the hello, welcome, relays change, again, group join and roster (types 14–19; a roster entry gains its addresses). A relays change names the addresses of the mailbox of the session it goes on.
- **Where someone's mailbox is** is kept per mailbox (by handle, in `mailbox_book`, with the list's version, so an older list never replaces a newer one). The outbox resolves it when posting; `Outgoing` carries the relays and the address on each.
- **Checks:** an address someone names may not be one of ours (we remember every address we named), one a session of ours sends to, or one of another mailbox of theirs (as for handles, M2b).
- **A mailbox is named on pinned relays only** (changed after the review of this build: it named the handle on relays not pinned yet). Its key on a relay needs that relay's salt, so a message naming it lists only our relays that are pinned, with an address on each; the others are named once they are pinned (`Chat::announce_if_due`, run by every sync round: a relays change with a new version, and our answer again to the admins of our groups). A relay is pinned once all our relays have answered (so a relay that is down can't have its salt shown by another, M2c review), or, over an encrypted connection proving a node key of its own (ADR 0040, whose challenge is that connection's handshake, so it can't be passed on), as soon as it answers: one dead relay doesn't keep the others unpinned. If none answers, the app says so plainly, naming the relays, and to remove or replace them in Settings. With none pinned yet, nothing is named: making an invite, accepting one or joining a group is refused (`RelaysNotReady`), and the app first asks our relays for their terms (pinning those seen afresh, `ChatSync::pin_own_relays`) and tries once more. A home relay that goes quiet so that a new one can't be pinned (pinning waits for all our relays to answer) only delays naming the new one: no mailbox is ever named at its handle for it. A change of relays when none of the new ones is pinned tells nobody until one is. The form is chosen by the session, never by an empty list: a message of the second form is never sent without addresses.

**Older wallets (until the public testnet starts).** A new wallet reads every single-address form: an invite version 2, a hello, welcome or again without addresses, the first message types. A session started that way is marked as speaking the older form: what names a mailbox goes to that contact in the older form (a relays change without addresses, a roster without them, a join without relays). Our mailbox on it is fetched at its handle too, **only on the relays we named to that contact** (moving with a relays change, the ones left read 48 hours more). Messages of the new form use new types, so an older wallet refuses them as unknown rather than misreading them; an older wallet can't read a version-3 invite, so it must update to accept one.

**Moving to addresses.** Each session speaking the older form offers our addresses once (a relays change of the second form, which an older wallet drops as unreadable). When a message of the second form arrives on such a session, the contact's wallet reads it too: the session speaks the second form from then on and **always** sends our addresses again (an offer made while their wallet was older was dropped; second review: contacts updating days apart). Our mailbox is read at its handle only 48 hours more (`HANDLE_GRACE_SECS`), counted from when both are true: they spoke the second form, and ours went after; never before. Rows for a mailbox that goes (a session dropped, an invite expired, a group left) go with it. **A store from before** is opened with every session marked and every mailbox read at its handle on our relays, so both sides of a pair of updated stores offer, answer, and move to addresses within a round each. **The single-address forms (and these marks) are dropped when the public testnet starts.**

Costs:
- a mailbox an older wallet's contact posts to at its handle shows that handle's key to the relays it is read on, so for that contact F-23 is as before, until they update;
- the backup keeps each contact's mailbox address on each relay, so at the very largest (three relays of 100 characters, the longest name) it holds about 190 contacts, not 250; real relay names are far shorter;
- a restore from a backup made before this keeps no addresses: "again" would go to a handle a contact on a newer wallet doesn't read, so nothing is sent and each contact shows as **"Needs a new invite"** (backups now say they keep addresses, `"books": true`). When a backup grows past what relays keep, the app says plainly that the chat backup has too many contacts, and the limit.

### In the same wire version (item 13)

- **A group mailbox moves when someone leaves** (removed, or left): each member's key on each relay then comes from `HKDF(group mailbox key ‖ epoch, "KSTD/chat-group-mailbox/v1/epoch")` (the same derivation, the roster's epoch in the salt's place). The admin moves at once; each member moves as it reads a roster that drops someone, and sends the admin its answer again (a join with a newer version, its relays and the new addresses), which the admin takes and sends everyone with the next roster (at most every 10 minutes). Each member still fetches where its mailbox was for **48 hours**, for what was written before the new roster came. Someone removed gets a roster naming only the admin, without addresses. Links aren't started again (the handle doesn't change).
- **A first message pays 2 more stamp bits** than the relay's terms ask (`keystead_wire::relay::stamp_bits_for`), enforced by relays and paid by the sync engine the first time (limits above).
- **Only a relay's acknowledgement counts** as holding a message (M2c, step 4 above).

### Filling a whole relay (item 14)

- **A relay ID nobody fetched in the last 7 days holds at most 1 MiB** (mailboxes nobody reads any more; see Known limits for what it doesn't stop). A fetch with a proof that holds marks its IDs, **only those holding unread envelopes** (changed after review: anyone can make keys and fetch made-up IDs, so a mark now costs a stamped post first), written at most once an hour per ID, in the store's `fetched` table (layout 2; a layout-1 store gains it on opening). At most `max_rows` marks: past it the oldest goes. A mark that can't be written (a full disk) never fails the read. Marks older than the window are cleared by the timer, not when the store opens.
- **The stamp rises one bit for each doubling** of the last 10 minutes' posts over the day's average for 10 minutes, counted per minute in memory, never below a floor of 1,000 posts per 10 minutes (so a quiet or new relay's first burst costs nothing more), at most 4 more bits. The terms a client asks for include it (as of the relay's latest post or 30-second timer). The IPv6 /32 limit stays.
- New settings (`RelayConfig`): `unfetched_mailbox_bytes`, `fetched_within_secs`, `surge_floor`.

**Tests:**
- relay: an ID nobody fetched holds 1 MiB and a fetched one its full quota, the mark lasting across reopening and lapsing after the window, marks cleared; the stamp rising with the post rate (one bit per doubling, never a fifth, a busy day's own rate adding nothing, back to normal 10 quiet minutes later, never above 24 with the fill); first messages refused at the terms and taken two bits up; a layout-1 store upgraded; bad settings refused;
- chat core: each mailbox's address per relay (invite, hello, messages), none the handle, and a relay unable to compute another's ID from the keys it sees; an address of ours named as theirs refused; an older wallet's invite read and answered in its form both ways, with relays changes in the older form; relays pinned after the invite named again, once; a restore starting again at each relay's address; a group mailbox moving on removal, read at the old address for 48 hours and not after, the removed member told nothing of where anyone is now; a store from before marked and read at its handles; payload forms (types of their own, the first form byte for byte as before, an address short refused, members sharing an address refused); the seal derivations apart, and the backup's slot key as before;
- after the review: fetch marks only for IDs holding envelopes, capped with the oldest dropped, and a mark that can't be written not failing the read; nothing named before a relay is pinned, only pinned relays named, the rest named once pinned, and nothing at a handle on either; a migrated pair offering, answering and moving to addresses, its handles no longer read after the grace; an older wallet's relays change moving where the handle is read; a moved group mailbox not read at its handle past the overlap even with a member on an older wallet; no address two mailboxes' across contacts and groups; a backup from before marking its contacts as needing a new invite; joins and invites refused rather than sent without addresses;
- sync engine: a relay down not counted as answering (tried again after its rest, then sent); first messages never answered "bad stamp"; the pentest checks (behind `pentest`) now assert that a hostile home relay computes none of the mailbox IDs on the other relay, that junk on the IDs it does compute stays within 1 MiB, and that a mailbox someone does know and keeps full still can't make a message vanish.

## Known limits

- **~~The P2P protocol has no transport encryption.~~** Superseded by ADR 0040: connections, relay ones included, are encrypted (Noise), and each relay's node key is pinned with its salt. Someone on the network path still sees sizes and timing, and the relay itself sees everything this ADR says it does.
- **A relay sees one address fetching a set of mailboxes, and posting to others,** so it can link that person's conversations and who they write to. Only Tor or a mixnet hides this.
- **The stamp's rise with the post rate is relay-wide.** One /16 (or several addresses) posting steadily at twice a quiet relay's daily average can hold it at the full 4 extra bits for everyone, 16 times the work of each honest post (a few seconds a message at the defaults), while the floor of 1,000 posts per 10 minutes keeps a quiet relay from rising at all below that. Counting per sender instead would let a flood spread over many senders stay cheap; we take the shared cost, and honest senders meet it with the retries they already make.
- **Stamps and rate limits slow a flood; they don't stop one.** An attacker with many addresses and fast hardware can fill a mailbox they can post to, or a whole relay; the stamp rising with the fill and with the post rate makes it dearer (up to 6 bits, 64 times the work), and an ID nobody reads holds only 1 MiB. A full relay refuses new posts (never dropping held ones), and senders still reach the recipient's other home relays, and try a full one again (pentest 2026-10, F-23). Filling a whole relay is measured in the pentest report (F-24). **The 1 MiB quota limits mailboxes nobody fetches any more; it doesn't raise the cost of a flood:** an attacker can mark an ID of its own for one stamped post (then a fetch with a key it made), and junk spread over many IDs, 1 MiB each, fills the store at the same price per byte. The store's cap, the stamp rising as it fills, and the stamp rising with the post rate set that cost.
- **A relay can't tell a contact's first message from a stranger's.** The 2 extra bits apply to every envelope that starts an Olm session (a hello, the messages an invitee writes before the welcome comes, a group link's first messages, an "again"), seen from the envelope's kind byte. An envelope claiming another kind pays less, but is then read as a normal message, opens on no session and is deleted at once: only real first messages are kept for later (F-22), and only those pay more.
- **The serving budget is per connection, with no node-wide cap.** Some 24 connections fetching their own full mailboxes can keep the relay's store busy about half the time; honest requests are still served between them.
- **Relays share the node's connection slots** (24 inbound, at most 8 per address, ADR 0034), so a few addresses can occupy a relay's slots. A separate, cheaper class of light-wallet and relay connections is a possible later step.
- **A replay after an envelope expired** (30 days) is stored and delivered again. The chat core remembers envelopes for 60 days, so it is a copy, and after that it fails to decrypt (its message key is used up).
- **An invite shows its maker's home relays.** They are public servers, but they say which relays a person uses.
- **A contact's relays from an invite not yet proven** (a forged one) may be wrong until their first answer. That can only misdirect envelopes, which are sealed.
- **A relay is trusted for nothing.** It can drop, delay, reorder, replay or invent envelopes. The chat core already refuses anything it can't decrypt, and M2c's tests run against a relay doing each of these.
