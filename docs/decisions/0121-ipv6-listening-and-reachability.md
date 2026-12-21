# ADR 0121: Listening and reachability over IPv6

**Status:** accepted (owner, 2026-12-10; plan in the peers diagnosis of 2026-12-09). Built on `feat/ipv6` for 0.2.4. Separate review done (two passes, 2026-12-14); the owner approved merging once green (2026-12-14). Node and wallet policy, no wire or consensus change.

## Why

On the testnet, wallets hold only the two seeds as peers, and no user node can be reached (found by the peers review of 2026-12-09). Many home connections sit behind carrier-grade NAT, where no router setting opens an IPv4 port, but the same computer often has a global IPv6 address. Until now the wallet and `kstd-node` listened on IPv4 only, and the reach check was asked over IPv4 only (peers review L2).

## Decision (owner, 2026-12-10)

1. **Listen on both families.**
   - When the IPv4 listener takes every address (`0.0.0.0`), the wallet and `kstd-node` also listen on `[::]`, on the same port.
   - The IPv6 socket is set IPv6-only before binding. Windows does that by default; Linux and macOS would otherwise bind both families on `[::]` and collide with the IPv4 listener. std can't set it before binding, so `socket2` moves from a test-only dependency to a real one (it was already in the lockfile).
   - A computer without IPv6 fails that bind; IPv4 carries on alone.
   - `--listen 0.0.0.0:<port>` gets the IPv6 listener too. Any other `--listen` address is used as given, without one.
2. **Reachability per family.**
   - The seed already dials back the address a connection comes from, so a question asked over an IPv6 connection tests IPv6. The node keeps one answer per family.
   - Over IPv6 the node names its IPv6 listener's port: no router maps ports there. Over IPv4 it names the advertised port, the router's mapping when there is one.
   - With no IPv6 listener, nothing is asked or announced over an IPv6 connection.
   - A new router mapping (a new advertised port) clears only the IPv4 answer. The IPv6 port is the listener's own, so its answer stands; both are cleared when advertising starts or stops (review L3).
   - On a seed, IPv6 dial-backs are limited per /64 (one a minute, as each IPv4 /16), to 2 a minute within one /48, and to 16 a minute within one /32 (review M2 and its re-review). A home line often has a /56, so the /48 cap keeps one customer from taking a /32's whole share. Limiting per /32 alone would let one customer of an ISP keep that ISP's other customers from ever being answered, and over IPv6 an unanswered question never leads to an announcement.
   - "Reachable" on the Connection screen means reachable over either family. Otherwise it shows the IPv4 answer, since most computers without IPv6 never get an IPv6 one.
3. **Announcing over IPv6 only after a yes.**
   - Over IPv4 nothing changes. A node announces itself (`Listening`) unless a seed found it unreachable, and falls back to announcing when a question goes unanswered (peers review M2).
   - Over IPv6 it announces only once a seed answered yes. An unanswered question never leads to an announcement, because a home computer's IPv6 address often has its port closed by the router's firewall.
4. **Seeds over IPv6.**
   - Seed names now give one IPv4 and one IPv6 address each, so a node with IPv6 also connects to the seeds over it and can ask there.
   - The listed IPv4 addresses are unchanged.
   - Owner infrastructure, not code: the seeds' DNS needs AAAA records and their firewalls need the port open over IPv6. Until then a node simply finds no IPv6 seed address and nothing changes.
5. **Dialling IPv6 only where it works.**
   - A node learns that IPv6 works from connections: one made or accepted over IPv6. A dial that fails for want of a route ("network unreachable", "host unreachable", or "address not available" on Linux with a link-local address only) unlearns it. It starts out unknown. The wallet dials the seeds' IPv6 addresses at start, which settles it. `kstd-node` dials them when it falls back to the seeds, and also learns it from an inbound IPv6 connection; and while IPv6 isn't known to work, every node dials one IPv6 seed address an hour to find out again (re-review). A blip, the seeds gaining IPv6 while it runs, or peers found before the seeds were needed therefore can't leave it off for a whole session.
   - Until then discovery, feelers and the daily stats visit dial no IPv6 address. Addresses that others announced over IPv6 stay in the book and are passed on. A failed dial would count against them until they were dropped (review M1).
   - Not a probe: a probe socket can raise a firewall prompt, and a route alone (Teredo, unique-local only) says little (review L4).
6. **Temporary IPv6 addresses (privacy extensions) are accepted for now.**
   - An announced address may change within a day, and the book then holds a stale entry, which ages out as any failed one does.
   - Whether to change the wire for it is decided after the testnet shows whether this matters.

## Consequences

- A node with IPv6 may hold a seed twice, over IPv4 and over IPv6, as two of its outbound peers. They are different network groups, so the Connection screen's peer count can look more varied than it is. Its daily `Stats` reach the seed on both; the count is by the day's ID, so it still counts once.
- **Owner, operations:** once the seeds have AAAA records, `--founder-addrs` on the counting seeds must list their IPv6 addresses too. Otherwise the founder's own nodes, talking over IPv6, are counted as community nodes and in "reachable public nodes".

- The Windows firewall rule the wallet offers already covers both families. UPnP maps IPv4 only, which IPv6 doesn't need.
- Nodes on protocol 31 and older answer IPv6 questions the same way: the dial-back code was already family-neutral.
- **Tests:**
  - `a_node_reachable_over_ipv6_is_told_so_for_ipv6_and_only_then_announced`
  - `a_node_not_listening_over_ipv6_never_asks_or_announces_over_it`: the regression. Before, a node announced its IPv4 port over an IPv6 connection, and the seed paired it with the IPv6 address.
  - `an_unanswered_question_over_ipv6_never_announces`
  - `ipv6_addresses_are_dialled_only_where_ipv6_works`: peers and feelers, and IPv4-mapped addresses.
  - `ipv6_dial_backs_are_limited_per_64_and_capped_per_32`
  - `a_new_mapping_forgets_only_the_ipv4_answer`: also, answers about one family leave the other alone.
  - `a_mapped_address_is_ipv4`
  - `a_name_gives_one_address_of_each_family`
  - The network tests skip themselves on a computer without IPv6 loopback.
