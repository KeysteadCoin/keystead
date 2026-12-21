#!/usr/bin/env bash
# Adds the public read-only API (kstd-public-api, docs/design/public-api.md)
# to a seed node set up by setup.sh: what keysteadcoin.com's Explorer and
# Mining pools pages read, served at https://api.keysteadcoin.com through a
# Cloudflare Tunnel (README.md, "Public API"). Run as root after setup.sh:
#
#   sudo bash public-api.sh
#
# Run it again after setup.sh updates the source, or to pick up a pools
# file. Testnet only.
#
# What it does:
#   - builds kstd-public-api from the source setup.sh unpacked, installs it
#     in /usr/local/bin
#   - runs it under systemd on 127.0.0.1:3390 only, with --behind-cloudflare
#     (the tunnel's cloudflared, on this server, is its only caller); the
#     firewall needs no new port
#   - lists the pools in /etc/keystead/pools.json if that file exists (copy
#     crates/explorer/pools.example.json there and check it first); without
#     it /pools lists none
#
# Why it runs as the node's user: it reads the node's RPC token from the
# node's cookie file, which only that user can read (the data folder is
# 0700 and the cookie 0600). Rather than loosen either, the service runs as
# `keystead` in a sandbox that sees nothing of /var/lib/keystead but the
# node's data folder, read-only, with the node key, the chain and the chat
# store hidden, and that may talk to this computer only.
set -euo pipefail

NETWORK=testnet
SVC_USER=keystead
HOME_DIR=/var/lib/keystead
DATA_DIR="$HOME_DIR/$NETWORK"
SRC_DIR="$HOME_DIR/src"
LISTEN=127.0.0.1:3390
POOLS=/etc/keystead/pools.json
UNIT=/etc/systemd/system/kstd-public-api.service

say() { printf '\n==> %s\n' "$*"; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }

[ "$(id -u)" -eq 0 ] || die "run as root (sudo bash public-api.sh)"
[ -f "$SRC_DIR/Cargo.toml" ] || die "run setup.sh first: no source in $SRC_DIR"
systemctl is-active --quiet kstd-node || die "the node isn't running (systemctl status kstd-node)"

as_user() { sudo -u "$SVC_USER" -H env -i HOME="$HOME_DIR" PATH="$HOME_DIR/.cargo/bin:/usr/local/bin:/usr/bin:/bin" "$@"; }

say "Build kstd-public-api"
mem_kb=$(awk '/MemTotal/ {print $2}' /proc/meminfo)
jobs=$(nproc)
[ "$mem_kb" -lt 4000000 ] && jobs=1
as_user bash -c "cd '$SRC_DIR' && cargo build --release --locked -j $jobs -p keystead-explorer"
systemctl stop kstd-public-api 2>/dev/null || true
install -m 0755 "$SRC_DIR/target/release/kstd-public-api" /usr/local/bin/

say "Pools"
install -d -m 0755 /etc/keystead
POOLS_ARG=""
if [ -f "$POOLS" ]; then
  POOLS_ARG="--pools $POOLS"
  echo "listing the pools in $POOLS"
else
  echo "no $POOLS: /pools lists none (copy crates/explorer/pools.example.json there, check it, run this again)"
fi

say "systemd service"
cat > "$UNIT" <<EOF
[Unit]
Description=Keystead $NETWORK public read-only API (api.keysteadcoin.com)
After=kstd-node.service
Wants=kstd-node.service

[Service]
User=$SVC_USER
Group=$SVC_USER
ExecStart=/usr/local/bin/kstd-public-api --network $NETWORK --datadir $DATA_DIR --listen $LISTEN --behind-cloudflare $POOLS_ARG
Restart=always
RestartSec=10
# Of the node's folders, only its data folder, read-only (the API needs
# its cookie alone), with the node key, the chain and the chat store hidden.
TemporaryFileSystem=$HOME_DIR:ro
BindReadOnlyPaths=$DATA_DIR
InaccessiblePaths=-$DATA_DIR/node_key -$DATA_DIR/chain -$DATA_DIR/relay.db -$DATA_DIR/relay.db-wal -$DATA_DIR/relay.db-shm -$DATA_DIR/peers.dat
# This computer only: the node's RPC, the pool's stats, the tunnel.
RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX
IPAddressDeny=any
IPAddressAllow=localhost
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
MemoryDenyWriteExecute=yes
SystemCallArchitectures=native
SystemCallFilter=@system-service
SystemCallFilter=~@privileged
MemoryMax=256M
TasksMax=128

[Install]
WantedBy=multi-user.target
EOF
systemctl daemon-reload
systemctl enable kstd-public-api >/dev/null
systemctl restart kstd-public-api

say "Status"
sleep 3
systemctl --no-pager --lines=0 status kstd-public-api || true
journalctl -u kstd-public-api --no-pager -n 10 || true
echo
curl -fsS "http://$LISTEN/$NETWORK/v1/supply" && echo || echo "(no answer yet: try 'curl http://$LISTEN/$NETWORK/v1/supply' in a minute)"
cat <<EOF

Done: the API answers on http://$LISTEN/$NETWORK/v1/ on this server only.
To publish it as https://api.keysteadcoin.com, set up the Cloudflare Tunnel
(tools/seed-node/README.md, "Public API"). Useful commands:
  curl http://$LISTEN/$NETWORK/v1/summary    what the Explorer page shows
  journalctl -u kstd-public-api -f           its log
  systemctl restart kstd-public-api          restart
EOF
