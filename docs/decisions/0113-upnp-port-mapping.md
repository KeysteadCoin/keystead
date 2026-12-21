# 0113: Automatic port mapping on home routers (UPnP IGD)

Status: built; default confirmed by the owner 2026-11-20 (UPnP starts enabled).
Date: 2026-11-20

## Problem

Nodes accept up to 24 inbound peers (`MAX_INBOUND`) and serve chain data, and the wallet can "let other nodes connect" (ADR 0084). But a wallet behind a home router is unreachable from outside: it only dials out. The network's inbound room is then the publicly reachable nodes × 24, which is about the seeds alone. It should grow with the number of users instead.

## Decision

1. **`crates/node/src/portmap.rs`** asks the router, over UPnP IGD, to forward a TCP port to the node and advertises the port the router gave (`set_advertise`). Peers already learn the external IP from the connection's source address (ADR 0084), so only the port is needed. In detail:
   - discovery uses SSDP on a std UDP socket with a 3 s timeout;
   - it asks for the node's own port first, then (IGD 2) `AddAnyPortMapping`, then up to four other ports. A router that takes only permanent leases gets a lease of 0;
   - the lease is an hour, renewed at half. A failed renewal falls back to the listener's own port and is retried every 10 minutes;
   - the mapping is deleted on a clean shutdown: kstd-node after `stop`, the wallet on exit.
2. **It is tried only when it can help:**
   - the node listens beyond this machine, it advertises (`--no-advertise` turns mapping off too), and UPnP is on;
   - it is not on regtest, and its LAN address is RFC 1918 private.
   - A node with a public address (seeds, servers) never tries, nor does loopback or IPv6. `mapping_target` has the gate and its tests.
3. **Quiet failure:** with no router, UPnP off on the router, or the mapping refused, it says so once and the node works as before. It runs on its own thread, so startup never waits, and it never panics.
4. **No new dependency.** The HTTP calls (the device description and the SOAP actions) go through the node's existing `ureq`. The router is treated as untrusted LAN input:
   - replies are size-capped (2 KiB SSDP, 64 KiB description, 16 KiB SOAP);
   - only a private-address router whose own address is in its SSDP `LOCATION` is fetched from;
   - control URLs on another host, names, https, userinfo and redirects are refused.
5. **Switches:**
   - `kstd-node --no-upnp`.
   - In the wallet, the Connection settings show "Open a port on my router automatically (UPnP)" under "Help the network". It is shown only when accepting connections and is checked by default (`ConnectionSettings.upnp_off`, false by default). Turning accepting on says, in the approval, that the router will be asked.
6. NAT-PMP and PCP are deferred; IGD covers most consumer routers.

## Privacy (owner confirmed 2026-11-20: UPnP starts enabled)

A mapped port makes the computer reachable from the internet and its IP known as a peer. That is the point, but for a coin built on privacy it is worth stating. **As built:** off unless the user has turned on "Help the network: let other nodes connect" (which is itself off by default and already says the address becomes public). Once that is on, the router is asked unless the user unticks UPnP. The alternative is UPnP off even when accepting, so the user must tick both. Recommendation: keep as built. Accepting connections from home is useless without a port, and the user has already agreed to a public address.

## Testing

- Unit tests:
  - the gate: RFC 1918 addresses are tried; public addresses, 172.32/100.64, loopback, regtest, `--no-advertise`, `--no-upnp` and IPv6 are skipped;
  - SSDP `LOCATION` checks, finding the service in a description, and reading SOAP tags;
  - no router gives a quiet `NoGateway` within the timeout.
- Mock router (loopback SOAP endpoint):
  - the node's own port is mapped and then released;
  - a taken port (718) moves to another port;
  - permanent-only (725) retries with a lease of 0;
  - refused every time is an error with nothing mapped.
- Manual check before release:

  | Setup | Expect |
  |---|---|
  | Home router with UPnP on, wallet accepting | log "the router forwards port N"; port reachable from outside (e.g. a seed `nc -vz <home ip> N`); the router's UPnP table lists "Keystead node"; gone after quitting |
  | UPnP off on the router | one "port mapping: none" line; wallet works, dials out only |
  | Accepting off, or UPnP unticked | no SSDP traffic at all |
  | Seed or pool server (public IP) | no "port mapping" line in the journal |

## Rollout

Ships with the next wallet and node release. The servers need nothing new: they have public addresses and skip it.

## Addendum (owner, 2026-11-20): accepting connections on by default

"Help the network: let other nodes connect to this computer" is now **on by default** too, replacing ADR 0084's off, so a new wallet at home listens and asks its router for a port from the start. Each one then counts toward the network's inbound room. The cost is that every wallet's internet address is public unless the user turns it off. The Connection settings say so beside the switch ("Your address becomes public. On unless you turn it off."). `ConnectionSettings::default()` is on, and a settings file saved before the field existed reads as on. A file that saved it off keeps it off: the wallet can't tell a choice from the old default. Regtest still listens on this machine only.

## Addendum (2026-12-15): PCP and NAT-PMP after UPnP

Item 6 above is now built (`crates/node/src/natpmp.rs`), for routers without UPnP IGD: Apple's, many ISP boxes, OpenWrt and pfSense when only miniupnpd's PCP side is on.

1. **Order:** UPnP first, as before. If it finds no router or gets no mapping, PCP (RFC 6887) and then NAT-PMP (RFC 6886) are tried at the default gateway's UDP port 5351. A NAT-PMP-only router answers a PCP request with "unsupported version" and is asked again in NAT-PMP. NAT-PMP is also tried when PCP gets no answer at all.
2. **Where the gateway is:** the OS's default route on Windows (`GetBestRoute`, a feature of the existing `windows-sys`) and Linux (`/proc/net/route`), then `.1` and `.254` on the node's own /24. Only private (RFC 1918) addresses other than the node's own are asked. On macOS only the two guesses are tried for now.
3. **Same gate, same switch:** tried only where UPnP would be (`mapping_target`). `--no-upnp` and the wallet's "Open a port on my router automatically (UPnP)" switch turn off all three. The wallet's label still says UPnP: changing it needs the five-language text pass.
4. **Lease and renewal:** an hour is asked for, renewed at half of what the router grants, never later than our hour; a grant under 120 s is refused, as it would lapse before its renewal. One random PCP nonce is kept for the node's whole run, so a mapping whose renewal was missed is still ours when asked again (RFC 6887 §11.3), and a PCP mapping is renewed in PCP only. A clean shutdown deletes it (lifetime 0), as for UPnP; a mapping granted while shutdown is under way is deleted at once.
5. **Hostile LAN input, as for UPnP:** the UDP socket is connected to the router, so the OS drops anyone else's datagrams. Replies are read into a fixed buffer and parsed at their exact size. A PCP reply must echo this request's nonce, protocol and internal port; a NAT-PMP reply must be the TCP-mapping reply for this port. A grant of port 0 or a lifetime under 120 s is a refusal. A socket error towards a guessed gateway counts as no answer, and the next guess is tried. **Limit:** a host on the same LAN can spoof the router's address. It can then answer for it, push the node to NAT-PMP (which has no nonce), or name a wrong port or a refusal. The harm is a wrong advertised port or no mapping, the same as a hostile UPnP device today; the node's own connections are unaffected. Three sends, 250 ms doubling, so a silent gateway costs under 2 s per protocol, on the background thread.
6. **No new dependency,** as for UPnP: two fixed-size datagrams on `std::net::UdpSocket`, about 300 lines with the gateway lookup, rather than a small, little-used crate that would also handle untrusted LAN input.
7. **Log:** "the router forwards port N to this node (UPnP | PCP | NAT-PMP)", said again only when the port changes. The error with no router at all is now "no UPnP, PCP or NAT-PMP router answered".

**Tests:** a property test feeding any datagram to both parsers (no panic; only an exact-size reply is a grant); request layouts byte for byte against the RFCs; replies with another nonce, port, protocol or size ignored; refusals; a loopback mock router for PCP (map, renew with the same nonce, delete) and for a NAT-PMP-only router (PCP refused as unsupported, then NAT-PMP); silence ends within the resends; gateway candidates private only; `/proc/net/route` parsing.

**Manual check before release:** a router with UPnP off and NAT-PMP or PCP on (an Apple AirPort, or OpenWrt's miniupnpd with `enable_upnp=no`, `enable_natpmp=yes`), wallet accepting connections: the log names NAT-PMP or PCP, the port is reachable from a seed (`nc -vz <home ip> N`), and it's gone after quitting.
