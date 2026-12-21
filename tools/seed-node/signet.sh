#!/usr/bin/env bash
# Runs a Bitcoin Core signet node that serves compact block filters
# (BIP157/158) on a seed server, so Keystead wallets on testnet find a
# filter-serving signet peer: few public ones exist, and the wallet's
# light client waits for two that agree. It counts as one of the two, never
# as trusted on its own. Run as root:
#
#   sudo bash signet.sh [bitcoin-core-version]
#
# What it does:
#   - downloads the official Bitcoin Core release and checks it: the
#     archive against SHA256SUMS, and SHA256SUMS against at least three
#     builder signatures from bitcoin-core/guix.sigs
#   - runs bitcoind as the unprivileged `bitcoin` user under systemd, data
#     in /var/lib/bitcoin, signet only, with the filter index on
#   - opens the firewall for the signet P2P port (38333) only; RPC stays on
#     127.0.0.1 with a cookie
#
# The first sync of signet and its filter index takes a few hours. Run it
# again with another version to update.
set -euo pipefail

VERSION="${1:-29.1}"
SVC_USER=bitcoin
DATA_DIR=/var/lib/bitcoin
UNIT=/etc/systemd/system/bitcoind-signet.service
P2P_PORT=38333
MIN_SIGS=3

say() { printf '\n==> %s\n' "$*"; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }

[ "$(id -u)" -eq 0 ] || die "run as root (sudo bash signet.sh ...)"
case "$VERSION" in
  ''|*[!0-9.]*) die "the version is a number like 29.1" ;;
esac
case "$(uname -m)" in
  x86_64) ARCH=x86_64-linux-gnu ;;
  aarch64) ARCH=aarch64-linux-gnu ;;
  *) die "unsupported machine $(uname -m)" ;;
esac

say "Tools"
export DEBIAN_FRONTEND=noninteractive
apt-get update -q
apt-get install -y -q curl ca-certificates gnupg git ufw

say "Download Bitcoin Core $VERSION"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
cd "$WORK"
BASE="https://bitcoincore.org/bin/bitcoin-core-$VERSION"
TARBALL="bitcoin-$VERSION-$ARCH.tar.gz"
curl -fsSLO "$BASE/$TARBALL"
curl -fsSLO "$BASE/SHA256SUMS"
curl -fsSLO "$BASE/SHA256SUMS.asc"

say "Check it"
grep " $TARBALL\$" SHA256SUMS | sha256sum -c - || die "the download doesn't match SHA256SUMS"
git clone -q --depth 1 https://github.com/bitcoin-core/guix.sigs.git
export GNUPGHOME="$WORK/gnupg"
install -d -m 0700 "$GNUPGHOME"
gpg -q --import guix.sigs/builder-keys/*.gpg 2>/dev/null || true
good=$(gpg --status-fd 1 --verify SHA256SUMS.asc SHA256SUMS 2>/dev/null | grep -c '^\[GNUPG:\] GOODSIG' || true)
echo "good builder signatures: $good"
[ "$good" -ge "$MIN_SIGS" ] || die "fewer than $MIN_SIGS good builder signatures on SHA256SUMS"

say "Install"
tar -xzf "$TARBALL"
systemctl stop bitcoind-signet 2>/dev/null || true
install -m 0755 "bitcoin-$VERSION/bin/bitcoind" "bitcoin-$VERSION/bin/bitcoin-cli" /usr/local/bin/
cd /

say "Service user"
if ! id "$SVC_USER" >/dev/null 2>&1; then
  useradd --system --home-dir "$DATA_DIR" --create-home --shell /usr/sbin/nologin "$SVC_USER"
fi
install -d -o "$SVC_USER" -g "$SVC_USER" -m 0700 "$DATA_DIR"

say "Config"
cat > "$DATA_DIR/bitcoin.conf" <<EOF
# Keystead seed: a signet node serving compact block filters.
signet=1
[signet]
listen=1
blockfilterindex=1
peerblockfilters=1
server=1
rpcbind=127.0.0.1
rpcallowip=127.0.0.1
dbcache=300
maxmempool=100
maxconnections=60
EOF
chown "$SVC_USER:$SVC_USER" "$DATA_DIR/bitcoin.conf"
chmod 0600 "$DATA_DIR/bitcoin.conf"

say "systemd service"
cat > "$UNIT" <<EOF
[Unit]
Description=Bitcoin Core signet node with compact filters (Keystead seed)
After=network-online.target
Wants=network-online.target

[Service]
User=$SVC_USER
Group=$SVC_USER
ExecStart=/usr/local/bin/bitcoind -datadir=$DATA_DIR -conf=$DATA_DIR/bitcoin.conf
TimeoutStopSec=300
Restart=on-failure
RestartSec=30
Nice=5
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
PrivateDevices=yes
ProtectKernelTunables=yes
ProtectKernelModules=yes
ProtectControlGroups=yes
RestrictSUIDSGID=yes
ReadWritePaths=$DATA_DIR

[Install]
WantedBy=multi-user.target
EOF
systemctl daemon-reload
systemctl enable bitcoind-signet >/dev/null
systemctl restart bitcoind-signet

say "Operator command"
cat > /usr/local/bin/btc-signet <<EOF
#!/bin/sh
# Talks to this server's signet node: btc-signet getblockchaininfo
exec sudo -u $SVC_USER /usr/local/bin/bitcoin-cli -datadir=$DATA_DIR -signet "\$@"
EOF
chmod 0755 /usr/local/bin/btc-signet

say "Firewall"
ufw allow "$P2P_PORT/tcp" >/dev/null
ufw status | sed 's/^/  /'

say "Status"
sleep 15
systemctl --no-pager --lines=0 status bitcoind-signet || true
btc-signet getblockchaininfo 2>/dev/null | grep -E '"(blocks|headers|verificationprogress)"' \
  || echo "(RPC not up yet: try 'btc-signet getblockchaininfo' in a minute)"
cat <<EOF

Done. The first sync takes a few hours; wallets use this node once it has
caught up and built its filter index. Useful commands:
  btc-signet getblockchaininfo        sync progress
  btc-signet getindexinfo             filter index progress
  btc-signet getnetworkinfo           connections, services (COMPACT_FILTERS)
  journalctl -u bitcoind-signet -f    the log
EOF
