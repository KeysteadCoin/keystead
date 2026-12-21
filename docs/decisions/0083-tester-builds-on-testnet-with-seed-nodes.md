# 0083 — Release builds of the wallet start on testnet, with built-in seed nodes

Date: 2026-10-24 · Status: **decided** (owner, 2026-10-24: option 1). The seed addresses themselves stay open (`DECISION #20`; filled in by the addendum below): they are the owner's servers.

## Decisions

1. **The network.** A release build of the desktop wallet runs on testnet; a development build (`pnpm tauri dev`) stays on regtest. `KEYSTEAD_NETWORK` still overrides either.
2. **Seed nodes** per network, in the node crate (`keystead_node::seed_nodes`), "host:port" each, on the network's P2P port. Testnet's list is a `// DECISION #20` placeholder, empty until the servers exist; mainnet has none until launch; regtest never has any.
   - A full node dials them at startup: `kstd-node` (unless `--no-seeds`), and the wallet's built-in node, alongside the nodes saved in Settings. Names are looked up off the main thread, and a name that fails is tried again every minute in the wallet.
   - Light mode is offered them as its first nodes: choosing light mode with an empty list fills it in with the seeds, labelled as "Keystead's starting nodes, run by the Keystead project", with a word to add nodes run by other people too. The label goes once the list holds any other node.
3. **DNS seeds** (one name, many nodes) come later, once there are nodes other than the project's (option 3).

## Consequences

- Seed nodes are trusted for nothing: a full node checks every block, and a light wallet checks headers, votes and filters. They are the founder's nodes, so the rule for founder-run service nodes applies to them too: listed publicly, never ranked above others.
- Until the list is filled in, a tester's release build starts on testnet with no peers, as before; the manual test pass waits for the list.
- Tests: `every_seed_is_host_and_port_on_its_networks_port`; the wallet UI test "offers the built-in seed nodes, said to be the project's, when light mode has no nodes".

## Addendum: the addresses (owner, 2026-10-27)

- **Two seeds**, both InterServer VPSs (2 vCPU, 4 GB): `162.35.175.139:29333` in New Jersey (node key `c9401bfd c4d086ad 1729b52a c34a5c14 bca62089 1133687c b0a4f3e4 984af654`) and `162.35.171.77:29333` in Los Angeles (node key `52be2eaa aac8eaed cb7b82dc 86963b26 560b9857 2f89a21a 7337293c 771bda51`). Both on testnet genesis `00000004a250…44fb`, port 29333 reachable from outside. Set up with `tools/seed-node/setup.sh`; root login by SSH key only.
- **Bare IP addresses for the testnet.** Names under a project domain come before mainnet; until then a moved server needs a new release.
- **A third seed at another provider before mainnet.** Both IPs are in one /16, which peer discovery counts as one network group (ADR 0084), and one provider is one point of failure. A node short of peers dials both seeds again, so this weakens rather than breaks discovery on the testnet.

## Second addendum: the project domain (owner, 2026-11-01)

The owner bought the project domain, **keysteadcoin.com**. For regtest and testnet:

- **Seed names next to the IP addresses.** `seed1.keysteadcoin.com` (New Jersey, `162.35.175.139`) and `seed2.keysteadcoin.com` (Los Angeles, `162.35.171.77`), A records with a 300 s TTL, made by the owner (`tools/seed-node/README.md`). `seed_nodes.rs` lists the seeds by IP address (`TESTNET`) and by name (`TESTNET_NAMES`), in the same order.
  - A full node dials both, deduplicated after lookup, so it finds the seeds whether or not DNS answers, and finds a server that moved without a new release. A name that fails to resolve is skipped.
  - Chat's relays and light mode's starting nodes stay on the IP addresses: listing both would connect twice to one server, and each seed lets in only so many app connections from one IP address (8 since ADR 0102; 4 before). They move to the names once the records have answered reliably through a testnet release.
  - DNS is trusted for nothing more than the IP addresses were: seeds are trusted for nothing, and the IP addresses keep a hijacked name from cutting a node off from the real seeds.
  - Mainnet keeps no seeds until launch; its names come with it.
- **Updates and announcements** (keys and hosting settled since in ADR 0100): testnet's update manifest is `https://updates.keysteadcoin.com/testnet/latest.json` and its signed announcements are `https://updates.keysteadcoin.com/testnet/announcements.json` (`update_manifest_url` and `announcements_url` in `apps/wallet/app-core/src/updates.rs`). Mainnet's paths come later; regtest has none. Which server or service answers there is still open (`DECISION #61`), and nothing is fetched until the release key (`DECISION #60`) and the announcement key (`DECISION #62`) are set.
- **Security contact:** `security@keysteadcoin.com` (`SECURITY.md`), and `https://keysteadcoin.com/.well-known/security.txt` (RFC 9116), published from the project site's source, `site/.well-known/security.txt`.
- **The domain itself** is part of the security boundary, since a hijacked domain could hand people a fake wallet: WHOIS privacy, registrar lock, app-based two-factor on the registrar account, DNSSEC if offered, and SPF/DKIM/DMARC on its email.

## Third addendum: mainnet's seeds (owner, 2026-12-21)

Three mainnet seeds, port 19333, listed in `seed_nodes.rs` (`MAINNET`, `MAINNET_NAMES`, `MAINNET_KEYS`) by IPv4 address and by name, in this order:

| Name | IPv4 | IPv6 | Node key |
|---|---|---|---|
| `mainnet-seed1.keysteadcoin.com` (InterServer, New Jersey; also testnet's seed1) | `162.35.175.139` | `2604:a00:50:235:1e::1` | `588f0535 7c19e2d2 02ff3f9f 647a1567 dec59ba9 eda5cec0 2eef682f 32647c4e` |
| `mainnet-seed2.keysteadcoin.com` (InterServer, Los Angeles; also testnet's seed2) | `162.35.171.77` | `2604:a00:101:1c:35::1` | `6cc25060 11d32617 463eaf69 75380f0f 57b685cd 2ba68a1e 38b38fc4 658e375c` |
| `mainnet-seed3.keysteadcoin.com` (OVH; the official pool's server) | `15.204.88.157` | `2604:2dc0:202:300::24f6` | `98ea0631 26f25425 0e8e50f3 63bde1d7 0697d5ed b787a183 574b5844 97001950` |

- The keys were read with `getnodekey` on each server after its mainnet node first started (2026-12-21), from the 1.0.0 release candidate's binaries; a node keeps its key when its binary is replaced.
- The third seed is at another provider and outside 162.35.0.0/16, the first addendum's condition. The two InterServer seeds still share one /16, so a node that keeps one peer per network group usually holds one of them plus the OVH seed: the two pinned seeds the watch needs (ADR 0120, `CONFIRMING_SEEDS`).
- seed1 and seed2 run the mainnet node beside testnet's (`setup.sh --network mainnet`), with the chat relay on, as on testnet; the OVH seed is the pool's node (`mainnet-pool.sh node`), without a relay. Mainnet's chat has no default relays anyway (ADR 0094).
