# Testnet seed nodes

How to run Keystead's testnet seed nodes (ADR 0083). A seed is an ordinary full node that is always on and reachable. It is where new nodes and light wallets find their first peers, and with `--relay` it also holds encrypted chat messages for offline wallets. Seeds are trusted for nothing: every node checks every block, and light wallets check headers, votes and filters. The project's seeds are listed publicly with their node keys.

## What to rent

- **Two servers to start, three before the public testnet**, with **different providers or regions** so one outage can't take all of them down.
- Each: Ubuntu 24.04 LTS, **2 vCPU, 4 GB RAM, 40 GB SSD**, a public IPv4 address. (2 GB of RAM works: the script adds swap, and the build is slower.)
- A name for each under the project domain, keysteadcoin.com (ADR 0083, second addendum): `seed1.keysteadcoin.com`, `seed2.keysteadcoin.com`, and so on, so a server can move without a new release.

## Set up a server

On your PC, from the repo in Git Bash (the archive holds only committed files, so nothing private or ignored goes up; the two settings keep Linux line endings, which Windows' Git would otherwise convert):

```
git -c core.autocrlf=false -c core.eol=lf archive --format=tar.gz -o keystead-src.tar.gz HEAD
scp keystead-src.tar.gz tools/seed-node/setup.sh root@SERVER:/root/
```

On the server:

```
sudo bash /root/setup.sh /root/keystead-src.tar.gz
```

It takes 15–40 minutes, mostly building. At the end it prints the node's **node key**: write it down for the seed list. To print it again later, run `kstd getnodekey`.

## DNS

For each server, an **A record** under keysteadcoin.com, with a short TTL (300 s) to begin with. Today's:

| Name | Type | Value | TTL |
|---|---|---|---|
| `seed1` (seed1.keysteadcoin.com) | A | `162.35.175.139` (New Jersey) | 300 |
| `seed2` (seed2.keysteadcoin.com) | A | `162.35.171.77` (Los Angeles) | 300 |

No AAAA record unless the server really answers on IPv6 port 29333: a name with a dead IPv6 address can make a dual-stack machine try that first and give up. Check with `nslookup seed1.keysteadcoin.com` from any PC.

## Put the seeds in the release

`crates/node/src/seed_nodes.rs` lists each seed twice, in the same order: `TESTNET` by IP address and `TESTNET_NAMES` by name. A full node dials both, so it finds the servers whether or not DNS answers, and still finds one that moved. Chat and light mode start on the IP addresses only (listing both would connect twice to one server). A new seed goes in both lists. For a moved one, change its A record and full nodes follow at once; chat and light mode follow with the next release, which updates its IP address in `TESTNET`. The tests there check every entry uses the testnet port and every name is under keysteadcoin.com. Publish the names and node keys with the release notes.

## Check them

From WSL or any Linux machine with `kstd-node` and `kstd-cli` built:

```
KSTD_BIN=~/keystead/target/release bash tools/seed-node/check-seeds.sh seed1.keysteadcoin.com seed2.keysteadcoin.com
```

It starts a throwaway node that connects only to the seeds given, and reports which ones it reached, at what height and with what key. Seeds that are up but can't be reached usually mean the firewall at the provider, not just on the server, is blocking port 29333.

## Day to day

| What | Command (on the server) |
|---|---|
| Height, sync, warnings | `kstd getblockchaininfo` |
| Who is connected | `kstd getpeerinfo` |
| Log | `journalctl -u kstd-node -f` |
| Restart | `systemctl restart kstd-node` |
| Update to a new commit | upload a new archive, run `setup.sh` again (keeps chain data and node key) |
| Finality signing share | `kstd getfinalityinfo` |
| Monitor readings | `kstd-monitor --print` (as root, after `monitor.sh`) |

## Monitor and alerts

`sudo bash monitor.sh [text|discord|slack]` installs a check that runs
every 5 minutes and alerts once when a problem starts and once when it
clears. It asks for the alert URL without showing it, so a webhook token
never lands in shell history (pipe it in from a script). Problems:

- more than 3 of the last 30 blocks carry fewer than 3 votes, counting only
  blocks since voting last switched on;
- the previous epoch's finality signing share is under 75% (two-thirds is
  needed to justify), judged once the tip is halfway into the next epoch,
  when that epoch's last votes are in;
- finality switching off after having been on;
- a mining lane landed none of the last 100 blocks. A lane nobody mines
  (on testnet, SHA-256 without the ASIC) stays alerted until it does: set
  `LANE_MIN=0` to switch the lane check off;
- the node not answering. It leaves the other problems open: nothing was
  read, so nothing is known to be better.

Alerts go to `journalctl -t kstd-monitor`, and to the URL if one is given
(an ntfy topic, a Discord or a Slack webhook). Thresholds are in
`/etc/keystead/monitor.env`. It needs a node with `getfinalityinfo`.
`kstd-monitor --print` by hand uses the default thresholds; to read with
the file's, run `set -a; . /etc/keystead/monitor.env; set +a` first.

## Public API (api.keysteadcoin.com)

The website's Explorer and Mining pools pages read a small read-only API (`kstd-public-api`, contract in `docs/design/public-api.md`) that runs next to the node on one seed. It reads the node over its local RPC, offers only GETs, and listens on 127.0.0.1:3390 only. Cloudflare Tunnel carries `https://api.keysteadcoin.com` to it: `cloudflared` on the server dials out to Cloudflare, so **the firewall needs no new port**, and the node's RPC is never exposed.

1. **Install the API** (after `setup.sh`): `sudo bash public-api.sh`. It ends by fetching `/testnet/v1/supply` locally. To list the official pool on `/pools`, copy `crates/explorer/pools.example.json` to `/etc/keystead/pools.json`, check its stratum addresses and stats port, and run the script again. Only pools in that file are ever listed.
2. **Install cloudflared** from Cloudflare's package repository (Cloudflare's "Downloads" page for cloudflared gives the apt lines for Ubuntu), then `sudo apt-get install cloudflared`.
3. **Create the tunnel** in the Cloudflare dashboard: Zero Trust → Networks → Tunnels → Create a tunnel → Cloudflared, named for the server (e.g. `seed1-api`).
4. **Route the name**: in the tunnel's Public Hostname tab, add `api` under `keysteadcoin.com`, service type **HTTP**, URL `127.0.0.1:3390`. Cloudflare creates the DNS record itself (proxied, orange cloud).
5. **Run it as a service** with the command the dashboard shows: `sudo cloudflared service install <TOKEN>`. The token is a secret: paste it on the server only, never into the repo, a chat or a ticket. To replace it, delete the connector in the dashboard and install with a new one.
6. **Check** from any PC: `curl -i https://api.keysteadcoin.com/testnet/v1/summary`. Expect `200`, `Access-Control-Allow-Origin: https://keysteadcoin.com`, and the chain's height. `curl https://api.keysteadcoin.com/testnet/v1/supply/total` gives the coins issued as a bare number (for listing sites).

Day to day: `journalctl -u kstd-public-api -f` and `journalctl -u cloudflared -f`. Rate limits are per visitor, read from Cloudflare's `CF-Connecting-IP` header (trusted only from the local tunnel: `--behind-cloudflare`).

## What a seed doesn't do

- **It doesn't stake, and mines only if asked.** A testnet with no miner stalls, and wallets then pause sending. To keep blocks coming, `sudo bash miner.sh tkstd1... [threads]` (after `setup.sh`) adds a `kstd-miner` service on one thread at the lowest CPU priority, paying the address given; `systemctl stop kstd-miner` stops it. Check the provider's terms first: many VPS hosts forbid mining.
- **Bitcoin signet, optionally.** Few public signet nodes serve compact filters, and the wallet's Bitcoin light client waits for two that agree. `sudo bash signet.sh` runs a checked Bitcoin Core release (three builder signatures) on signet with the filter index, P2P on 38333; wallets try it first (`SIGNET_SEED_PEERS` in `apps/wallet/app-core/src/btc.rs`), as one of the two. `btc-signet getblockchaininfo` shows its sync. It runs on seed2; the miner runs on seed1.
- **The pool, on its own server.** A fresh VPS becomes a running testnet pool with `setup.sh`, `parents.sh btc` and `ltc`, then `pool.sh keys` and `pool.sh` (`kstd-pool` with the CPU, GPU, SHA-256 and Scrypt lanes, under systemd).
- **Merged-mining parents, on the pool server.** `sudo bash parents.sh btc` runs Bitcoin Core on testnet4 and `sudo bash parents.sh ltc` Litecoin Core on testnet: the ASIC lanes' parents for `kstd-pool` (`docs/plans/asic-lanes.md`, part B). Checked releases (Bitcoin: three builder signatures; Litecoin: its release key, pinned by fingerprint), pruned to about 2 GB, small caches and a 900 MB memory cap so they can't push `kstd-node` out of memory, RPC on 127.0.0.1 only with a cookie the `keystead` group reads, no P2P port opened. `btc-testnet4 getblockchaininfo` / `ltc-testnet getblockchaininfo` show the sync. They run on seed1 (since 2026-11-08).
- **RPC is never exposed.** The node binds RPC to 127.0.0.1 only, and the firewall opens SSH and 29333 alone.
- **No keys of value live here.** The node key only identifies the server on encrypted connections. If a server is lost, set up a new one and publish its new key.

## Notes

- The node has no signal handler: systemd stops it through RPC `stop` (`ExecStop`), which closes the chain store cleanly.
- `setup.sh` builds on the server because binaries built on a newer Ubuntu (such as a current WSL) need a newer C library than a 24.04 server has.
