#!/usr/bin/env bash
# Runs a merged-mining parent node on the pool server: Bitcoin Core on
# testnet4 (the SHA-256 ASIC lane's parent) or Litecoin Core on testnet (the
# Scrypt lane's parent, with MWEB). `kstd-pool` takes its block templates
# from it, submits parent blocks to it and pays parent coins through it
# (docs/plans/asic-lanes.md, part B). Run as root, once per coin:
#
#   sudo bash parents.sh btc [bitcoin-core-version]
#   sudo bash parents.sh ltc [litecoin-core-version]
#
# What it does:
#   - downloads the official release and checks it: Bitcoin Core's
#     SHA256SUMS against at least three builder signatures from
#     bitcoin-core/guix.sigs; Litecoin Core's SHA256SUMS against its release
#     key, pinned here by fingerprint (the key served beside the download is
#     only used if its fingerprint matches)
#   - runs the node as the unprivileged `bitcoin` / `litecoin` user under
#     systemd, data in /var/lib/<user>, pruned (~2 GB of blocks), with small
#     caches and a hard memory cap so it can never push kstd-node out of
#     memory on a 4 GB server
#   - RPC stays on 127.0.0.1 with a cookie that the `keystead` group can
#     read (kstd-pool's --btc-cookie / --ltc-cookie); no P2P port is opened
#     (outbound peers are enough to follow the chain and relay blocks)
#
# The first sync takes hours (Litecoin testnet's millions of blocks longer).
# Run it again with another version to update.
set -euo pipefail

COIN="${1:-}"
case "$COIN" in
  btc)
    VERSION="${2:-32.1}"
    SVC_USER=bitcoin
    UNIT_NAME=bitcoind-testnet4
    NET_FLAG=testnet4
    NET_SECTION=testnet4
    RPC_PORT=48332
    ;;
  ltc)
    VERSION="${2:-0.21.5.8}"
    SVC_USER=litecoin
    UNIT_NAME=litecoind-testnet
    NET_FLAG=testnet
    NET_SECTION=test
    RPC_PORT=19332
    ;;
  *) printf 'usage: sudo bash parents.sh btc|ltc [version]\n' >&2; exit 1 ;;
esac
DATA_DIR=/var/lib/$SVC_USER
UNIT=/etc/systemd/system/$UNIT_NAME.service
MIN_SIGS=3
# Litecoin Core's release key (David Burkett), checked 2026-11-08 against
# the key served at download.litecoin.org.
LTC_KEY_FPR=D35621D53A1CC6A3456758D03620E9D387E55666

say() { printf '\n==> %s\n' "$*"; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }

[ "$(id -u)" -eq 0 ] || die "run as root (sudo bash parents.sh ...)"
case "$VERSION" in
  ''|*[!0-9.]*) die "the version is a number like 32.1 or 0.21.5.8" ;;
esac
case "$(uname -m)" in
  x86_64) ARCH=x86_64-linux-gnu ;;
  aarch64) ARCH=aarch64-linux-gnu ;;
  *) die "unsupported machine $(uname -m)" ;;
esac

say "Tools"
export DEBIAN_FRONTEND=noninteractive
apt-get update -q
apt-get install -y -q curl ca-certificates gnupg git

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
cd "$WORK"
export GNUPGHOME="$WORK/gnupg"
install -d -m 0700 "$GNUPGHOME"

if [ "$COIN" = btc ]; then
  say "Download Bitcoin Core $VERSION"
  BASE="https://bitcoincore.org/bin/bitcoin-core-$VERSION"
  TARBALL="bitcoin-$VERSION-$ARCH.tar.gz"
  curl -fsSLO "$BASE/$TARBALL"
  curl -fsSLO "$BASE/SHA256SUMS"
  curl -fsSLO "$BASE/SHA256SUMS.asc"
  say "Check it"
  grep " $TARBALL\$" SHA256SUMS | sha256sum -c - || die "the download doesn't match SHA256SUMS"
  git clone -q --depth 1 https://github.com/bitcoin-core/guix.sigs.git
  gpg -q --import guix.sigs/builder-keys/*.gpg 2>/dev/null || true
  good=$(gpg --status-fd 1 --verify SHA256SUMS.asc SHA256SUMS 2>/dev/null | grep -c '^\[GNUPG:\] GOODSIG' || true)
  echo "good builder signatures: $good"
  [ "$good" -ge "$MIN_SIGS" ] || die "fewer than $MIN_SIGS good builder signatures on SHA256SUMS"
  tar -xzf "$TARBALL"
  BIN="bitcoin-$VERSION/bin"
  DAEMON=bitcoind
  CLI=bitcoin-cli
else
  say "Download Litecoin Core $VERSION"
  BASE="https://download.litecoin.org/litecoin-$VERSION"
  TARBALL="litecoin-$VERSION-$ARCH.tar.gz"
  curl -fsSLO "$BASE/linux/$TARBALL"
  curl -fsSLO "$BASE/SHA256SUMS.asc"
  curl -fsSL "$BASE/davidburkett38-key.pgp" -o key.pgp
  say "Check it"
  fpr=$(gpg -q --show-keys --with-colons key.pgp | awk -F: '/^fpr/ {print $10; exit}')
  [ "$fpr" = "$LTC_KEY_FPR" ] || die "the served release key is $fpr, not the pinned $LTC_KEY_FPR"
  gpg -q --import key.pgp
  # Only a good signature by the pinned key counts, and only the signed text.
  gpg --status-fd 1 --output SHA256SUMS --decrypt SHA256SUMS.asc 2>/dev/null \
    | grep -q "^\[GNUPG:\] VALIDSIG $LTC_KEY_FPR " || die "SHA256SUMS.asc isn't signed by the release key"
  grep " $TARBALL\$" SHA256SUMS | sha256sum -c - || die "the download doesn't match SHA256SUMS"
  tar -xzf "$TARBALL"
  BIN="litecoin-$VERSION/bin"
  DAEMON=litecoind
  CLI=litecoin-cli
fi

say "Install"
systemctl stop "$UNIT_NAME" 2>/dev/null || true
install -m 0755 "$BIN/$DAEMON" "$BIN/$CLI" /usr/local/bin/
cd /

say "Service user"
if ! id "$SVC_USER" >/dev/null 2>&1; then
  useradd --system --home-dir "$DATA_DIR" --create-home --shell /usr/sbin/nologin "$SVC_USER"
fi
install -d -o "$SVC_USER" -g "$SVC_USER" -m 0750 "$DATA_DIR"
# The pool reads the RPC cookie through the keystead group.
getent group keystead >/dev/null || groupadd --system keystead

say "Config"
cat > "$DATA_DIR/$DAEMON.conf" <<EOF
# Keystead pool server: the $COIN merged-mining parent ($NET_FLAG).
$NET_FLAG=1
[$NET_SECTION]
listen=0
prune=2000
server=1
rpcbind=127.0.0.1
rpcallowip=127.0.0.1
rpcport=$RPC_PORT
rpccookieperms=group
dbcache=100
maxmempool=50
maxconnections=12
par=1
EOF
if [ "$COIN" = ltc ]; then
  # Litecoin Core 0.21 has no rpccookieperms; the unit's ExecStartPost
  # opens the cookie to the group instead.
  sed -i '/^rpccookieperms=/d' "$DATA_DIR/$DAEMON.conf"
fi
chown "$SVC_USER:$SVC_USER" "$DATA_DIR/$DAEMON.conf"
chmod 0600 "$DATA_DIR/$DAEMON.conf"

# Both chains keep their data in a `testnet4` folder: Bitcoin's testnet4,
# and Litecoin's current testnet (its fourth).
COOKIE="$DATA_DIR/testnet4/.cookie"

say "systemd service"
cat > "$UNIT" <<EOF
[Unit]
Description=$DAEMON $NET_FLAG, merged-mining parent for kstd-pool (Keystead)
After=network-online.target
Wants=network-online.target

[Service]
User=$SVC_USER
Group=keystead
UMask=0027
ExecStart=/usr/local/bin/$DAEMON -datadir=$DATA_DIR -conf=$DATA_DIR/$DAEMON.conf
# Bitcoin Core makes the network folder owner-only (0700): open it to the
# group too, or the pool can't reach the cookie inside.
ExecStartPost=/bin/sh -c 'for i in \$(seq 120); do [ -f $COOKIE ] && chmod 0750 \$(dirname $COOKIE) && chmod 0640 $COOKIE && exit 0; sleep 1; done; exit 0'
TimeoutStopSec=300
Restart=on-failure
RestartSec=30
Nice=10
# kstd-node comes first: a parent node over its cap is restarted, never
# allowed to push the KSTD node out of memory.
MemoryHigh=700M
MemoryMax=900M
OOMScoreAdjust=600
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
chown -R "$SVC_USER:keystead" "$DATA_DIR"
chmod 0750 "$DATA_DIR"
systemctl daemon-reload
systemctl enable "$UNIT_NAME" >/dev/null
systemctl restart "$UNIT_NAME"

say "Operator command"
cat > "/usr/local/bin/$COIN-$NET_FLAG" <<EOF
#!/bin/sh
# Talks to this server's $COIN parent node: $COIN-$NET_FLAG getblockchaininfo
exec sudo -u $SVC_USER /usr/local/bin/$CLI -datadir=$DATA_DIR -$NET_FLAG "\$@"
EOF
chmod 0755 "/usr/local/bin/$COIN-$NET_FLAG"

say "Status"
sleep 20
systemctl --no-pager --lines=0 status "$UNIT_NAME" || true
"/usr/local/bin/$COIN-$NET_FLAG" getblockchaininfo 2>/dev/null | grep -E '"(chain|blocks|headers|verificationprogress|pruned)"' \
  || echo "(RPC not up yet: try '$COIN-$NET_FLAG getblockchaininfo' in a minute)"
cat <<EOF

Done. The first sync takes hours. kstd-pool connects with
  --$COIN-rpc http://127.0.0.1:$RPC_PORT --$COIN-cookie $COOKIE
Useful commands:
  $COIN-$NET_FLAG getblockchaininfo     sync progress
  journalctl -u $UNIT_NAME -f           the log
EOF
