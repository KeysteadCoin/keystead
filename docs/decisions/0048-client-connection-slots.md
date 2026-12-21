# 0048 — Clients get connection slots of their own

Date: 2026-10-18 · Status: built, independently reviewed, findings fixed. Owner: "go ahead and do the alternatives with it" (the connection class proposed in the F1 plan; ADR 0038's known limit). Not consensus. Wire protocol 6.

## Decision

1. **A client says so in its version message.** Light wallets and chat apps, which both connect through `keystead_light::peer`, set a new `client` flag. Nodes send `false`.
   - The protocol becomes version 6, and peers must match exactly, as before. That is acceptable before launch, since every node and wallet is built from this tree.
2. **A node counts clients apart from its peers:**
   - **Clients:** up to 64 connected, at most 4 from one address group (a household behind one router has a few). An address group is an IPv4 address (IPv4-mapped IPv6 counts as IPv4) or an IPv6 /64, which one host commonly holds all of. The per-address socket limit counts by group too.
   - **Nodes:** keep their limits of 32 peers and 24 inbound.

   A few addresses posing as clients can't take the slots nodes need, and a few posing as nodes can't take the clients'. Inbound sockets, including those still handshaking, may now number 24 + 64 + 16 = 104. The limit of 8 sockets per address is unchanged.
3. **A client is only ever inbound.** A node we dialled that answers as a client is dropped, because we dial nodes only.
   - **No room:** the connection is closed before the handshake ends (no `Verack`), so the other side knows at once it wasn't let in, and tries elsewhere.
4. **Clients cost less:**
   - The node never asks a client for blocks.
   - Of what the node passes on, a client gets only news of blocks (`Inv`), never transactions or votes. Clients ask for what they need (ADR 0034) and ignore the rest anyway.
5. **`getpeerinfo` shows `client`** for each peer, and the Node tab names such a peer "a light wallet or chat app".
6. **A full-node wallet counts only nodes** as connections. A client passes nothing on, so a wallet whose only connections are clients is offline, and doesn't offer to send.

## Review (independent reviewer; all fixed)

- **Medium:** the per-address limit was by exact IP, so one IPv6 /64 could fill every client slot. **Fixed:** address groups.
- **Low**
  - **A full-node wallet counted clients as nodes.** **Fixed.**
  - **A refused client got a good handshake, then a drop.** **Fixed:** closed before `Verack`.
  - **Test gaps (vote relay, the 64 total, a dialled "client").** **Fixed:** the slot rules and what clients are sent are unit-tested, including transactions and votes, the 64 total, IPv6 groups and node limits. A network test drops a dialled peer that answers as a client. The fifth client from one address is shown refused without waiting on a timer.

## Tests

- **wire:** a version message with `client` set and unset reads back as itself.
- **node** (`clients_have_slots_of_their_own_and_get_only_news_of_blocks`):
  - four clients from one address are kept and a fifth isn't;
  - a node from that same address still gets a peer slot;
  - a relayed transaction reaches the node peer, while each client gets no transaction or vote before answering a ping.
- The existing light-wallet, chat-relay and network tests run unchanged over protocol 6.

## Known limits

- **The flag is the client's word.** Someone posing as a client gets only client slots and client service (news of blocks, answers to requests), which is what any client gets.
- **Many addresses** (a botnet) can still fill the 64 client slots. The per-address cap raises the cost; spreading load across several nodes is what light wallets and chat already do.

## Effect on existing data

None stored. Nodes and wallets from before protocol 6 can't talk to these, and the other way round.
