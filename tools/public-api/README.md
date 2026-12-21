# Public API behind a Cloudflare Tunnel (testnet seed)

How to publish `kstd-public-api` (the read-only API keysteadcoin.com's Explorer and Mining pools pages read; contract in `docs/design/public-api.md`) as `https://api.keysteadcoin.com`, through a **locally managed** Cloudflare Tunnel named `keystead-api`. The files here are written for you to run; nothing in this folder deploys itself.

| File | Goes to | What it is |
|---|---|---|
| `kstd-public-api.service` | `/etc/systemd/system/` | The API, as user `kstd-api`, on 127.0.0.1:3390 only |
| `kstd-public-api-cookie.path`, `kstd-public-api-cookie.service` | `/etc/systemd/system/` | Restart the API when the node writes a new RPC cookie |
| `config.yml` | `/etc/cloudflared/` | The tunnel (`keystead-api`, by its UUID): `api.keysteadcoin.com` → `http://127.0.0.1:3390`, anything else 404 |
| `cloudflared.service` | `/etc/systemd/system/` | cloudflared running that tunnel, as user `cloudflared` |

Assumes a seed set up by `tools/seed-node/setup.sh` on Debian or Ubuntu: `kstd-node` running as `keystead`, data in `/var/lib/keystead/testnet`, source in `/var/lib/keystead/src`.

## Secrets

Two files here are secrets, and neither belongs in this repo, a chat or a ticket:
- `cert.pem`, from `cloudflared tunnel login`: it can create and route tunnels for the whole `keysteadcoin.com` zone. It is only needed for steps 6 and 7; delete it afterwards (step 13).
- `<UUID>.json`, the tunnel's credentials from `cloudflared tunnel create`: it lets anyone run this tunnel. It stays in `/etc/cloudflared/`, readable by `cloudflared` only.

`.gitignore` ignores `tools/public-api/*credentials*.json`, `tools/public-api/*.json` and `cert.pem`, in case one is ever copied here by mistake.

## Before you start: an old tunnel

`tools/seed-node/README.md` ("Public API") set up a **dashboard-managed** tunnel with `cloudflared service install <TOKEN>`, and `tools/seed-node/public-api.sh` wrote a different `kstd-public-api.service` that runs as the node's user. These steps replace both. If either was ever installed on this server:

```bash
sudo cloudflared service uninstall || true
sudo systemctl disable --now kstd-public-api cloudflared 2>/dev/null || true
```

Then, in the Cloudflare dashboard (Zero Trust → Networks → Tunnels), delete the old tunnel (`seed1-api` or similar). Step 7 overwrites the `api` DNS record.

## Commands, in order

Run as an administrator on the seed. Steps 6 and 7 run as root (`sudo -i`), so `cert.pem` and the new credentials go to `/root/.cloudflared/`.

**1. Build and install the API** (as the node's user, from the source `setup.sh` unpacked):

```bash
sudo -u keystead -H bash -c 'cd /var/lib/keystead/src && ~/.cargo/bin/cargo build --release --locked -j 1 -p keystead-explorer'
sudo install -m 0755 /var/lib/keystead/src/target/release/kstd-public-api /usr/local/bin/
```

**2. The API's own user** (no login, no home, no access to `/var/lib/keystead`):

```bash
sudo useradd --system --no-create-home --home-dir /nonexistent --shell /usr/sbin/nologin kstd-api
```

**3. The pools list** (`/pools` shows only the pools in it). Copy the example from the source, check its stratum addresses and stats port, then:

```bash
sudo install -d -m 0755 /etc/keystead
sudo install -m 0644 /var/lib/keystead/src/crates/explorer/pools.example.json /etc/keystead/pools.json
sudoedit /etc/keystead/pools.json
```

The unit passes `--pools /etc/keystead/pools.json`, and the API refuses to start without that file. To list no pools, delete the `--pools` line from the unit in step 4 instead.

**4. Install the API's units**, replacing the placeholder with the node's data folder:

```bash
cd /path/to/Keystead/tools/public-api        # this folder, copied to the seed
NODE_DATADIR=/var/lib/keystead/testnet
for f in kstd-public-api.service kstd-public-api-cookie.path kstd-public-api-cookie.service; do
  sed "s#__NODE_DATADIR__#$NODE_DATADIR#g" "$f" | sudo tee "/etc/systemd/system/$f" >/dev/null
done
grep -l __NODE_DATADIR__ /etc/systemd/system/kstd-public-api* && echo "placeholder left: fix it" || echo ok
sudo systemctl daemon-reload
sudo systemctl enable --now kstd-public-api.service kstd-public-api-cookie.path
systemctl is-enabled kstd-public-api-cookie.path   # must say "enabled"
```

The path unit is what keeps the API working across node restarts: without it the API keeps the token from its own start and answers "node unavailable" (the public URL a 503) after the node restarts. That happened on seed1 on 2026-11-08, where the path unit was installed but not enabled. To check it, restart the node (`sudo systemctl restart kstd-node`): within seconds `journalctl -u kstd-public-api-cookie.service` should show the API restarted, and the summary should answer again.

**5. Local smoke test, before any tunnel:**

```bash
curl -s http://127.0.0.1:3390/testnet/v1/summary; echo
```

Expect JSON with the chain's `height`. `{"error":"node unavailable"}` means the API can't read the node: check `systemctl status kstd-node` and `journalctl -u kstd-public-api -n 20`. On the first start the index (`/var/lib/kstd-public-api/explorer-index.sqlite`) catches up with the whole chain, 500 blocks a round; until it has, a mined transaction or an address answers 404 (`/search`, `/address`), and everything else answers at once.

**6. Install cloudflared** from Cloudflare's package repository:

```bash
sudo mkdir -p --mode=0755 /usr/share/keyrings
curl -fsSL https://pkg.cloudflare.com/cloudflare-main.gpg | sudo tee /usr/share/keyrings/cloudflare-main.gpg >/dev/null
echo 'deb [signed-by=/usr/share/keyrings/cloudflare-main.gpg] https://pkg.cloudflare.com/cloudflared any main' | sudo tee /etc/apt/sources.list.d/cloudflared.list
sudo apt-get update && sudo apt-get install -y cloudflared
cloudflared --version
```

**7. Log in, create the tunnel, route the name** (as root):

```bash
sudo -i
cloudflared tunnel login                                   # opens a URL: pick keysteadcoin.com; writes /root/.cloudflared/cert.pem
cloudflared tunnel create keystead-api                     # prints the tunnel's UUID; writes /root/.cloudflared/<UUID>.json
cloudflared tunnel route dns --overwrite-dns keystead-api api.keysteadcoin.com
exit
```

The last command points `api.keysteadcoin.com` at the tunnel (a proxied CNAME to `<UUID>.cfargotunnel.com`), replacing whatever record was there.

**8. cloudflared's own user, and its credentials:**

```bash
sudo useradd --system --no-create-home --home-dir /nonexistent --shell /usr/sbin/nologin cloudflared
UUID=$(sudo cloudflared tunnel list --output json | python3 -c 'import json,sys; print(next(t["id"] for t in json.load(sys.stdin) if t["name"]=="keystead-api"))')
echo "$UUID"
sudo install -d -m 0750 -o root -g cloudflared /etc/cloudflared
sudo install -m 0640 -o root -g cloudflared "/root/.cloudflared/$UUID.json" "/etc/cloudflared/$UUID.json"
```

(`cloudflared tunnel list` needs `cert.pem`, so run it before step 13.)

**9. Place the config:**

```bash
sed "s#__TUNNEL_UUID__#$UUID#g" config.yml | sudo tee /etc/cloudflared/config.yml >/dev/null
sudo chown root:cloudflared /etc/cloudflared/config.yml && sudo chmod 0640 /etc/cloudflared/config.yml
sudo cloudflared tunnel --config /etc/cloudflared/config.yml ingress validate
sudo cloudflared tunnel --config /etc/cloudflared/config.yml ingress rule https://api.keysteadcoin.com/testnet/v1/summary
```

The last line should name rule 0, `http://127.0.0.1:3390`. The config names the tunnel by its UUID, not `keystead-api`: run by name, cloudflared would need `cert.pem`, which step 13 deletes.

**10. Install and enable cloudflared's unit:**

```bash
sudo install -m 0644 cloudflared.service /etc/systemd/system/cloudflared.service
sudo systemctl daemon-reload
sudo systemctl enable --now cloudflared.service
journalctl -u cloudflared -n 20 --no-pager                 # expect "Registered tunnel connection" (four of them)
```

**11. Check from any PC:**

```bash
curl -si https://api.keysteadcoin.com/testnet/v1/summary | head -20
curl -s  https://api.keysteadcoin.com/testnet/v1/supply/total; echo
curl -s  https://api.keysteadcoin.com/testnet/v1/stats; echo
curl -s  https://api.keysteadcoin.com/mainnet/v1/stats; echo     # "not launched yet"
```

Expect `200`, `Access-Control-Allow-Origin: https://keysteadcoin.com`, and the chain's height.

**12. Check the website:** `https://keysteadcoin.com/explorer` should show blocks instead of "Can't reach the Keystead testnet".

**13. Remove the zone certificate** (it isn't needed to run the tunnel; get a new one with `cloudflared tunnel login` when you next create or route a tunnel):

```bash
sudo shred -u /root/.cloudflared/cert.pem
```

## CORS: expected behaviour, not a bug

The API answers browsers only for `https://keysteadcoin.com` (`--allow-origin`, whose default is that origin). So:
- `curl https://api.keysteadcoin.com/testnet/v1/summary` from anywhere **returns the data**: curl ignores CORS.
- A web page on **any other origin** (another site, `localhost`, a file opened in the browser) can't read the answers: the browser blocks them for lack of a matching `Access-Control-Allow-Origin`. That's intended.

## Day to day

| What | Command |
|---|---|
| API log | `journalctl -u kstd-public-api -f` |
| Tunnel log | `journalctl -u cloudflared -f` |
| Restart the API | `sudo systemctl restart kstd-public-api` |
| Update the API | step 1 again, then `sudo systemctl restart kstd-public-api` |
| Update cloudflared | `sudo apt-get update && sudo apt-get install --only-upgrade cloudflared && sudo systemctl restart cloudflared` |
| Rebuild the index | `sudo systemctl stop kstd-public-api && sudo rm /var/lib/kstd-public-api/explorer-index.sqlite* && sudo systemctl start kstd-public-api` |

## Flags, as the code has them

From `crates/explorer/src/bin/kstd-public-api.rs`:

| Flag | Default | Used here |
|---|---|---|
| `--network` | `testnet` | `testnet` |
| `--datadir <path>` | required | `/run/credentials/kstd-public-api.service`: the folder where the node's cookie is read, not the node's whole data folder (see below) |
| `--rpc-port` | the network's | not set (testnet's default) |
| `--listen <addr:port>` | `127.0.0.1:3390` | `127.0.0.1:3390`, given explicitly |
| `--allow-origin` | `https://keysteadcoin.com` | not set |
| `--cache-secs` | `5` | not set |
| `--stats-cache-secs` | `30` | not set: the listing-site figures (`/stats`, `/supply` and its plain numbers, the compatibility aliases) |
| `--mainnet-not-launched` | off | on: `/mainnet/...` answers "not launched yet" until mainnet's genesis (remove it when mainnet's own API runs) |
| `--rate-per-minute` | `60` | not set |
| `--max-connections` | `64` | not set |
| `--behind-cloudflare` | off | on: takes `CF-Connecting-IP` from the local cloudflared for rate limits |
| `--pools <file>` | none | `/etc/keystead/pools.json` |
| `--index <file>` | none | `/var/lib/kstd-public-api/explorer-index.sqlite` (ADR 0110) |

The API reads only one file from `--datadir`: the node's RPC cookie, `.cookie`. The node keeps it `0600` in a `0700` folder, and writes a new one each start. So that `kstd-api` needn't be able to open the node's folder at all, `LoadCredential=` has systemd (as root) copy that file into the service's private credentials folder at each start, and `--datadir` points there. `kstd-public-api-cookie.path` restarts the API when the node writes a new cookie. If the node isn't running when the API starts, the API's start fails, is retried every 10 seconds, and is restarted once the node writes its cookie.
