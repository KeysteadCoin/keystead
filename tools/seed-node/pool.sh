#!/usr/bin/env bash
# Runs the official testnet mining pool, `kstd-pool`, on a server set up by
# setup.sh: the CPU and GPU lanes (RandomX, KawPow) on one port, and the
# ASIC lanes (SHA-256d, Scrypt) on a port each, merge-mining BTC testnet4
# and LTC testnet when parents.sh has put their nodes on this server
# (crates/pool/README.md, docs/plans/asic-lanes.md). Testnet only: pool
# balances are custody, so mainnet waits for trigger 2 (ADR 0085, 0105).
#
# Order on a fresh server:
#
#   sudo bash setup.sh keystead-src.tar.gz   # the KSTD node (builds the source)
#   sudo bash parents.sh btc                 # optional: BTC testnet4 parent
#   sudo bash parents.sh ltc                 # optional: LTC testnet parent
#   sudo bash pool.sh keys                   # once: the pool's payout keys
#   sudo bash pool.sh                        # build, install, start the pool
#
# Run `pool.sh` again after updating the source with setup.sh, after adding a
# parent, or after changing /etc/keystead/pool.conf.
#
# `pool.sh keys` makes the three hot payout keys on this machine (KSTD, BTC,
# LTC), each only if its file doesn't exist yet: it never writes over a key.
# The keys stay in /var/lib/keystead-pool/keys, readable by the `keystead`
# user only, and the running pool can't see them (it needs none; only the
# payout commands an operator runs do). Their addresses go to pool.conf.
# Keep only small balances there: what the pool owes miners sits at those
# addresses until it is paid.
#
# What the pool service gets:
#   - it runs as `keystead` (the node's user: it reads the node's RPC cookie,
#     as kstd-public-api does), in a sandbox that sees of /var/lib/keystead
#     only the node's data folder, read-only, with the node key, chain and
#     chat store hidden; it writes only its own state folder
#   - it starts only once the node answers RPC, and stops and starts with it
#     (the node writes a new cookie each start)
#   - the firewall opens the stratum ports and the stats port; the node's
#     RPC and the parents' RPC stay on 127.0.0.1
set -euo pipefail

MODE="${1:-serve}"
NETWORK=testnet
SVC_USER=keystead
HOME_DIR=/var/lib/keystead
DATA_DIR="$HOME_DIR/$NETWORK"
SRC_DIR="$HOME_DIR/src"
POOL_DIR=/var/lib/keystead-pool
KEY_DIR="$POOL_DIR/keys"
CONF=/etc/keystead/pool.conf
UNIT=/etc/systemd/system/kstd-pool.service

say() { printf '\n==> %s\n' "$*"; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }

[ "$(id -u)" -eq 0 ] || die "run as root (sudo bash pool.sh [keys])"
[ -f "$SRC_DIR/Cargo.toml" ] || die "run setup.sh first: no source in $SRC_DIR"
id "$SVC_USER" >/dev/null 2>&1 || die "no $SVC_USER user: run setup.sh first"

as_user() { sudo -u "$SVC_USER" -H env -i HOME="$HOME_DIR" PATH="$HOME_DIR/.cargo/bin:/usr/local/bin:/usr/bin:/bin" "$@"; }

build() {
  say "Build kstd-pool and kstd-keytool"
  mem_kb=$(awk '/MemTotal/ {print $2}' /proc/meminfo)
  jobs=$(nproc)
  [ "$mem_kb" -lt 4000000 ] && jobs=1
  # A RandomX miner on this server and rustc together swap a 4 GB server
  # to a crawl: pause it for the build.
  miner_was_active=0
  if systemctl is-active --quiet kstd-miner; then
    miner_was_active=1
    systemctl stop kstd-miner
  fi
  as_user bash -c "cd '$SRC_DIR' && CXXFLAGS='-include cstdint' cargo build --release --locked -j $jobs -p keystead-pool -p keystead-wallet-core --bin kstd-pool --bin kstd-keytool"
  if [ "$miner_was_active" = 1 ]; then systemctl start kstd-miner; fi
  install -m 0755 "$SRC_DIR/target/release/kstd-pool" "$SRC_DIR/target/release/kstd-keytool" /usr/local/bin/
}

# Reads pool.conf; every value in it has a default but the addresses.
load_conf() {
  POOL_ADDRESS="" BTC_ADDRESS="" LTC_ADDRESS=""
  SHA256D_PORT=3334 SCRYPT_PORT=3335 STRATUM_PORT=3333 STATS_PORT=3380 TLS_PORT=3443
  SHA256D_DIFF=65536 SCRYPT_DIFF=65536 CPU_DIFF=1000 GPU_DIFF=1000
  # shellcheck disable=SC1090
  [ -f "$CONF" ] && . "$CONF"
  return 0
}

# Sets KEY=VALUE in pool.conf, keeping its other lines.
set_conf() {
  install -d -m 0755 /etc/keystead
  touch "$CONF"
  chmod 0644 "$CONF"
  sed -i "/^$1=/d" "$CONF"
  printf '%s=%s\n' "$1" "$2" >> "$CONF"
}

check_address() {
  # A pasted address with odd characters would end up in a shell file.
  case "$2" in
    *[!a-z0-9]*) die "$1 in $CONF must be a lowercase address (got '$2')" ;;
  esac
}

if [ "$MODE" = keys ]; then
  build
  say "Payout keys (in $KEY_DIR, never over an existing file)"
  install -d -o "$SVC_USER" -g "$SVC_USER" -m 0700 "$POOL_DIR" "$KEY_DIR"
  if [ -e "$KEY_DIR/payout.secret" ]; then
    echo "KSTD: $KEY_DIR/payout.secret exists, kept (its address is POOL_ADDRESS in $CONF)"
  else
    out=$(as_user /usr/local/bin/kstd-keytool new-key --network "$NETWORK" --out "$KEY_DIR/payout.secret")
    addr=$(printf '%s\n' "$out" | awk '/^address:/ {print $2}')
    [ -n "$addr" ] || die "kstd-keytool printed no address"
    set_conf POOL_ADDRESS "$addr"
    echo "KSTD payout key made; address $addr"
  fi
  for coin in btc ltc; do
    file="$KEY_DIR/$coin-payout.secret"
    var="$(printf '%s' "$coin" | tr a-z A-Z)_ADDRESS"
    if [ -e "$file" ]; then
      echo "$coin: $file exists, kept (its address is $var in $CONF)"
      continue
    fi
    out=$(as_user /usr/local/bin/kstd-pool parent key --coin "$coin" --network "$NETWORK" --out "$file")
    addr=$(printf '%s\n' "$out" | tail -n 1 | tr -d '[:space:]')
    [ -n "$addr" ] || die "kstd-pool parent key printed no address"
    set_conf "$var" "$addr"
    echo "$coin payout key made; address $addr"
  done
  cat <<EOF

Done. The keys never leave this server: back them up only if you mean to
(they hold the pool's testnet float). The addresses are in $CONF.
Next: sudo bash pool.sh
EOF
  exit 0
fi

[ "$MODE" = serve ] || die "usage: sudo bash pool.sh [keys]"
systemctl is-active --quiet kstd-node || die "the node isn't running (systemctl status kstd-node)"
load_conf
[ -n "$POOL_ADDRESS" ] || die "no POOL_ADDRESS in $CONF: run 'sudo bash pool.sh keys' first"
check_address POOL_ADDRESS "$POOL_ADDRESS"
for v in SHA256D_PORT SCRYPT_PORT STRATUM_PORT STATS_PORT SHA256D_DIFF SCRYPT_DIFF CPU_DIFF GPU_DIFF; do
  case "${!v}" in ''|*[!0-9]*) die "$v in $CONF must be a number" ;; esac
done

build
install -d -o "$SVC_USER" -g "$SVC_USER" -m 0700 "$POOL_DIR"

say "Parents"
PARENT_ARGS=""
add_parent() { # coin, unit, rpc port, address
  local cookie="/var/lib/$5/testnet4/.cookie"
  if ! systemctl is-enabled --quiet "$2" 2>/dev/null; then
    echo "$1: no $2 on this server, so its lane mines KSTD alone (parents.sh $1 adds it)"
    return
  fi
  if [ -z "$4" ]; then
    echo "$1: $2 runs, but no ${1^^}_ADDRESS in $CONF: run 'pool.sh keys'; its lane mines KSTD alone"
    return
  fi
  check_address "${1^^}_ADDRESS" "$4"
  PARENT_ARGS="$PARENT_ARGS --$1-rpc http://127.0.0.1:$3/ --$1-cookie $cookie --$1-address $4"
  echo "$1: merge-mining through $2 (a lane mines KSTD alone while its parent is syncing or down)"
}
add_parent btc bitcoind-testnet4 48332 "$BTC_ADDRESS" bitcoin
add_parent ltc litecoind-testnet 19332 "$LTC_ADDRESS" litecoin
# The parents' cookies are 0640 to the keystead group (parents.sh), which
# the pool runs in; ProtectSystem=strict leaves them readable.

say "TLS key for stratum (ADR 0118)"
# Long-lived and pinned by the release (TESTNET_POOL's fingerprint in
# apps/wallet/app-core/src/pool_mining.rs): never replaced here. A new key
# means a new fingerprint in a release.
TLS_KEY=/etc/keystead/pool-tls.key TLS_CRT=/etc/keystead/pool-tls.crt
if [ ! -e "$TLS_KEY" ] && [ ! -e "$TLS_CRT" ]; then
  ( umask 077; openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -days 36500 -nodes       -subj "/CN=keystead $NETWORK pool" -keyout "$TLS_KEY" -out "$TLS_CRT" 2>/dev/null )
  chown root:"$SVC_USER" "$TLS_KEY" "$TLS_CRT"; chmod 0640 "$TLS_KEY"; chmod 0644 "$TLS_CRT"
fi
TLS_FINGERPRINT=$(openssl x509 -in "$TLS_CRT" -outform der | sha256sum | cut -d' ' -f1)
TLS_ARGS=" --tls-listen 0.0.0.0:$TLS_PORT --tls-cert $TLS_CRT --tls-key $TLS_KEY"

say "systemd service"
systemctl stop kstd-pool 2>/dev/null || true
cat > "$UNIT" <<EOF
[Unit]
Description=Keystead $NETWORK mining pool (stratum for CPU, GPU and ASIC miners)
After=kstd-node.service bitcoind-testnet4.service litecoind-testnet.service
BindsTo=kstd-node.service

[Service]
User=$SVC_USER
Group=$SVC_USER
WorkingDirectory=$POOL_DIR
# The node writes a new RPC cookie on each start; the pool reads it once, so
# it starts only when the node answers with the current one.
ExecStartPre=/bin/sh -c 'for i in \$(seq 90); do /usr/local/bin/kstd-cli --network $NETWORK --datadir $DATA_DIR getblockchaininfo >/dev/null 2>&1 && exit 0; sleep 2; done; echo "the node does not answer RPC" >&2; exit 1'
ExecStart=/usr/local/bin/kstd-pool serve --network $NETWORK --address $POOL_ADDRESS \\
  --lane randomx:$CPU_DIFF --lane kawpow:$GPU_DIFF --listen 0.0.0.0:$STRATUM_PORT \\
  --asic-lane sha256d:$SHA256D_PORT:$SHA256D_DIFF --asic-lane scrypt:$SCRYPT_PORT:$SCRYPT_DIFF --asic-host 0.0.0.0 \\
  --stats 0.0.0.0:$STATS_PORT --cookie $DATA_DIR/.cookie --ledger $POOL_DIR/pool-ledger.json$PARENT_ARGS$TLS_ARGS
Restart=always
RestartSec=15
# Longer than the wait for the node above.
TimeoutStartSec=240
LimitNOFILE=65536
# Of the node's folders, only its data folder, read-only (the cookie), with
# the node key, the chain and the chat store hidden; the payout keys too.
TemporaryFileSystem=$HOME_DIR:ro
BindReadOnlyPaths=$DATA_DIR
InaccessiblePaths=-$DATA_DIR/node_key -$DATA_DIR/chain -$DATA_DIR/relay.db -$DATA_DIR/relay.db-wal -$DATA_DIR/relay.db-shm -$DATA_DIR/peers.dat -$KEY_DIR
ReadWritePaths=$POOL_DIR
NoNewPrivileges=yes
CapabilityBoundingSet=
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
PrivateDevices=yes
ProtectKernelTunables=yes
ProtectKernelModules=yes
ProtectKernelLogs=yes
ProtectControlGroups=yes
ProtectClock=yes
ProtectHostname=yes
RestrictSUIDSGID=yes
RestrictNamespaces=yes
RestrictRealtime=yes
LockPersonality=yes
SystemCallArchitectures=native
# RandomX verification keeps a 256 MB cache per live seed. Over the cap the
# pool restarts (miners reconnect); kstd-node is never the one pushed out.
MemoryMax=2G
OOMScoreAdjust=300
TasksMax=512

[Install]
# Also with the node: starting it again after a stop brings the pool back.
WantedBy=multi-user.target kstd-node.service
EOF
systemctl daemon-reload
systemctl enable kstd-pool >/dev/null
systemctl restart kstd-pool

say "Operator command"
cat > /usr/local/bin/kpool <<EOF
#!/bin/sh
# Runs kstd-pool as the pool's user, for payouts and checks, e.g.
#   kpool reconcile --network $NETWORK --ledger $POOL_DIR/pool-ledger.json --key $KEY_DIR/payout.secret --cookie $DATA_DIR/.cookie
# Commands that change the ledger refuse while the pool runs: stop it first.
cd $POOL_DIR && exec sudo -u $SVC_USER /usr/local/bin/kstd-pool "\$@"
EOF
chmod 0755 /usr/local/bin/kpool

say "Firewall"
for p in "$STRATUM_PORT" "$SHA256D_PORT" "$SCRYPT_PORT" "$STATS_PORT" "$TLS_PORT"; do
  ufw allow "$p/tcp" >/dev/null
done
ufw status | sed 's/^/  /'

say "Status"
sleep 8
systemctl --no-pager --lines=0 status kstd-pool || true
journalctl -u kstd-pool --no-pager -n 20 || true
echo
curl -fsS "http://127.0.0.1:$STATS_PORT/stats" | head -c 600 && echo \
  || echo "(no stats yet: try 'curl http://127.0.0.1:$STATS_PORT/stats' in a minute)"
ip=$(hostname -I | awk '{print $1}')
cat <<EOF

Done. Point the machines at this server ($ip):
  SHA-256 (Antminer S, Bitaxe, ...)  stratum+tcp://$ip:$SHA256D_PORT
  Scrypt  (Antminer L, ...)          stratum+tcp://$ip:$SCRYPT_PORT
  CPU / GPU (kstd-miner, the wallet) stratum+tcp://$ip:$STRATUM_PORT
  CPU / GPU over TLS                 stratum+ssl://$ip:$TLS_PORT
    certificate SHA-256 $TLS_FINGERPRINT (pin it, e.g. XMRig --tls-fingerprint)
  User: your tkstd1... address, optionally .<machine name>    Password: x
A wallet reads this pool with KEYSTEAD_POOL_STATS=http://$ip:$STATS_PORT (the official
  testnet pool's details are built into the release instead: TESTNET_POOL)
Useful commands:
  journalctl -u kstd-pool -f      the pool's log (shares, blocks found)
  curl http://127.0.0.1:$STATS_PORT/stats
  kpool reconcile ...             see /usr/local/bin/kpool and crates/pool/README.md
EOF
