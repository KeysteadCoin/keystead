#!/usr/bin/env bash
# Sets up a Keystead testnet seed node on a fresh Ubuntu/Debian server
# (ADR 0083). Run as root, next to the source archive made on
# the developer's machine:
#
#   sudo bash setup.sh keystead-src.tar.gz
#
# Run it again with a newer archive to update: it rebuilds, reinstalls and
# restarts, keeping the chain data and the node key.
#
# What it does:
#   - installs the build tools and Rust (for the build user only)
#   - adds swap if the server has under 4 GB of RAM (the build needs it)
#   - builds kstd-node and kstd-cli from the archive, installs them in
#     /usr/local/bin
#   - runs the node as the unprivileged `keystead` user under systemd, data
#     in /var/lib/keystead/testnet, with the chat relay on
#   - opens the firewall for SSH and the testnet P2P port (29333) only; the
#     RPC port stays on 127.0.0.1, as the node always binds it
set -euo pipefail

ARCHIVE="${1:-}"
NETWORK=testnet
P2P_PORT=29333
SVC_USER=keystead
HOME_DIR=/var/lib/keystead
DATA_DIR="$HOME_DIR/$NETWORK"
SRC_DIR="$HOME_DIR/src"
UNIT=/etc/systemd/system/kstd-node.service

say() { printf '\n==> %s\n' "$*"; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }

[ "$(id -u)" -eq 0 ] || die "run as root (sudo bash setup.sh ...)"
[ -n "$ARCHIVE" ] && [ -f "$ARCHIVE" ] || die "usage: sudo bash setup.sh keystead-src.tar.gz"
command -v apt-get >/dev/null || die "this script expects Ubuntu or Debian (apt-get)"
ARCHIVE="$(readlink -f "$ARCHIVE")"

say "Build tools"
export DEBIAN_FRONTEND=noninteractive
apt-get update -q
apt-get install -y -q build-essential clang libclang-dev cmake pkg-config \
  curl ca-certificates ufw

say "Service user"
if ! id "$SVC_USER" >/dev/null 2>&1; then
  # parents.sh makes the group first when it runs before this script.
  group_arg=""
  getent group "$SVC_USER" >/dev/null && group_arg="-g $SVC_USER"
  # shellcheck disable=SC2086
  useradd --system $group_arg --home-dir "$HOME_DIR" --create-home --shell /usr/sbin/nologin "$SVC_USER"
fi
install -d -o "$SVC_USER" -g "$SVC_USER" -m 0700 "$HOME_DIR" "$DATA_DIR"

say "Swap"
mem_kb=$(awk '/MemTotal/ {print $2}' /proc/meminfo)
if [ "$mem_kb" -lt 4000000 ] && ! swapon --show | grep -q .; then
  fallocate -l 4G /swapfile
  chmod 600 /swapfile
  mkswap /swapfile
  swapon /swapfile
  grep -q '^/swapfile' /etc/fstab || echo '/swapfile none swap sw 0 0' >> /etc/fstab
  echo "added 4 GB of swap"
else
  echo "not needed"
fi

say "Rust"
as_user() { sudo -u "$SVC_USER" -H env -i HOME="$HOME_DIR" PATH="$HOME_DIR/.cargo/bin:/usr/local/bin:/usr/bin:/bin" "$@"; }
if [ ! -x "$HOME_DIR/.cargo/bin/cargo" ]; then
  as_user bash -c 'curl --proto "=https" --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain stable'
fi
as_user rustup update stable

say "Source"
rm -rf "$SRC_DIR"
install -d -o "$SVC_USER" -g "$SVC_USER" -m 0700 "$SRC_DIR"
tar -xzf "$ARCHIVE" -C "$SRC_DIR"
if grep -q $'\r' "$SRC_DIR/Cargo.toml"; then
  die "the archive has Windows line endings: make it with
  git -c core.autocrlf=false -c core.eol=lf archive --format=tar.gz -o keystead-src.tar.gz HEAD"
fi
chown -R "$SVC_USER:$SVC_USER" "$SRC_DIR"

say "Build (takes 15-40 minutes on a small server)"
jobs=$(nproc)
[ "$mem_kb" -lt 4000000 ] && jobs=1
# The RocksDB bundled by the rocksdb crate (8.10) misses <cstdint> in a
# header, which GCC 15 and later no longer pull in for it: forcing the
# include is harmless on older compilers.
as_user bash -c "cd '$SRC_DIR' && CXXFLAGS='-include cstdint' cargo build --release --locked -j $jobs -p keystead-node"
install -m 0755 "$SRC_DIR/target/release/kstd-node" "$SRC_DIR/target/release/kstd-cli" /usr/local/bin/

say "kstd command for the operator"
cat > /usr/local/bin/kstd <<EOF
#!/bin/sh
# Talks to this server's seed node: kstd getblockchaininfo, kstd getpeerinfo
exec sudo -u $SVC_USER /usr/local/bin/kstd-cli --network $NETWORK --datadir $DATA_DIR "\$@"
EOF
chmod 0755 /usr/local/bin/kstd

say "systemd service"
cat > "$UNIT" <<EOF
[Unit]
Description=Keystead $NETWORK seed node
After=network-online.target
Wants=network-online.target

[Service]
User=$SVC_USER
Group=$SVC_USER
ExecStart=/usr/local/bin/kstd-node --network $NETWORK --datadir $DATA_DIR --relay
# The node stops cleanly on its RPC "stop"; it has no signal handler.
ExecStop=/usr/local/bin/kstd-cli --network $NETWORK --datadir $DATA_DIR stop
TimeoutStopSec=60
Restart=on-failure
RestartSec=10
LimitNOFILE=65536
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
PrivateDevices=yes
ProtectKernelTunables=yes
ProtectKernelModules=yes
ProtectControlGroups=yes
RestrictSUIDSGID=yes
ReadWritePaths=$HOME_DIR

[Install]
WantedBy=multi-user.target
EOF
systemctl daemon-reload
systemctl enable kstd-node >/dev/null
systemctl restart kstd-node

say "Firewall"
ssh_port=$(echo "${SSH_CONNECTION:-}" | awk '{print $4}')
ufw allow "${ssh_port:-22}/tcp" >/dev/null
ufw allow OpenSSH >/dev/null 2>&1 || true
ufw allow "$P2P_PORT/tcp" >/dev/null
ufw --force enable >/dev/null
ufw status | sed 's/^/  /'

say "Status"
sleep 5
systemctl --no-pager --lines=0 status kstd-node || true
journalctl -u kstd-node --no-pager -n 20 | grep -E "node key|P2P on|height|relay" || true
kstd getblockchaininfo || echo "(RPC not up yet: try 'kstd getblockchaininfo' in a minute)"
cat <<EOF

Done. Note the "node key" line above: it is this seed's public identity,
published with the seed list. Useful commands:
  kstd getblockchaininfo        height, sync, warnings
  kstd getpeerinfo              who is connected
  journalctl -u kstd-node -f    the node's log
  systemctl restart kstd-node   restart
EOF
