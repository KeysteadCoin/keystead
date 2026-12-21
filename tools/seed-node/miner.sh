#!/usr/bin/env bash
# Adds a small testnet miner to a seed node set up by setup.sh, so the
# testnet keeps making blocks when nobody else mines (a quiet testnet
# stalls, and every wallet then pauses sending). Run as root after
# setup.sh, with the address the rewards go to:
#
#   sudo bash miner.sh tkstd1... [threads]
#
# Run it again to change the address or the threads. Testnet only.
#
# What it does:
#   - builds kstd-miner from the source setup.sh unpacked, installs it in
#     /usr/local/bin
#   - runs it as the `keystead` user under systemd, mining RandomX against
#     this server's own node (its RPC token read from the node's data
#     folder), at the lowest CPU priority, so the node always comes first
#   - holds no key: rewards go straight to the address given
set -euo pipefail

ADDRESS="${1:-}"
THREADS="${2:-1}"
NETWORK=testnet
SVC_USER=keystead
HOME_DIR=/var/lib/keystead
DATA_DIR="$HOME_DIR/$NETWORK"
SRC_DIR="$HOME_DIR/src"
UNIT=/etc/systemd/system/kstd-miner.service

say() { printf '\n==> %s\n' "$*"; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }

[ "$(id -u)" -eq 0 ] || die "run as root (sudo bash miner.sh ...)"
case "$ADDRESS" in
  tkstd1*) ;;
  *) die "usage: sudo bash miner.sh tkstd1... [threads] (a testnet address)" ;;
esac
case "$THREADS" in
  ''|*[!0-9]*) die "threads must be a number" ;;
esac
[ -f "$SRC_DIR/Cargo.toml" ] || die "run setup.sh first: no source in $SRC_DIR"
systemctl is-active --quiet kstd-node || die "the node isn't running (systemctl status kstd-node)"

as_user() { sudo -u "$SVC_USER" -H env -i HOME="$HOME_DIR" PATH="$HOME_DIR/.cargo/bin:/usr/local/bin:/usr/bin:/bin" "$@"; }

say "Build kstd-miner"
mem_kb=$(awk '/MemTotal/ {print $2}' /proc/meminfo)
jobs=$(nproc)
[ "$mem_kb" -lt 4000000 ] && jobs=1
as_user bash -c "cd '$SRC_DIR' && cargo build --release --locked -j $jobs -p kstd-miner"
systemctl stop kstd-miner 2>/dev/null || true
install -m 0755 "$SRC_DIR/target/release/kstd-miner" /usr/local/bin/

say "systemd service"
cat > "$UNIT" <<EOF
[Unit]
Description=Keystead $NETWORK miner (keeps the test network making blocks)
After=kstd-node.service
Requires=kstd-node.service

[Service]
User=$SVC_USER
Group=$SVC_USER
ExecStart=/usr/local/bin/kstd-miner solo --network $NETWORK --datadir $DATA_DIR --address $ADDRESS --threads $THREADS --no-large-pages --no-battery-pause
Restart=always
RestartSec=30
Nice=19
CPUSchedulingPolicy=idle
IOSchedulingClass=idle
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
PrivateDevices=yes
ProtectKernelTunables=yes
ProtectKernelModules=yes
ProtectControlGroups=yes
RestrictSUIDSGID=yes
ReadOnlyPaths=$HOME_DIR

[Install]
WantedBy=multi-user.target
EOF
systemctl daemon-reload
systemctl enable kstd-miner >/dev/null
systemctl restart kstd-miner

say "Status"
sleep 10
systemctl --no-pager --lines=0 status kstd-miner || true
journalctl -u kstd-miner --no-pager -n 15 || true
cat <<EOF

Done: mining to $ADDRESS on $THREADS thread(s). Useful commands:
  journalctl -u kstd-miner -f    the miner's log (blocks found)
  systemctl stop kstd-miner      stop mining (the node keeps running)
  kstd getblockchaininfo         the chain's height
EOF
