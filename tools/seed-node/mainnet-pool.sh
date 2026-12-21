#!/usr/bin/env bash
# The official MAINNET mining pool's server, from a fresh Ubuntu 24.04 VPS
# (ADR 0105's addendum of 2026-12-16: the official pool runs on mainnet
# from launch, payouts included; owner, 2026-12-20: its own VPS, ASIC lanes
# on a standalone parent paying KSTD only, the API through a Cloudflare
# tunnel). Run as root, one phase at a time, in this order:
#
#   sudo bash mainnet-pool.sh harden <admin user> <ssh public key file> [nopasswd] [open-p2p]
#       then, BEFORE closing this session, log in again from the build PC
#       as <admin user> in a second terminal and run `sudo true`
#       (nopasswd: sudo without a password; open-p2p: the node's P2P port
#       open too. Arguments, because sudo drops environment variables.)
#   sudo bash mainnet-pool.sh build keystead-src.tar.gz
#   sudo bash mainnet-pool.sh keys      # TLS certificate and payout key: prints
#                                       # the fingerprint and address the release needs
#   sudo bash mainnet-pool.sh node      # the mainnet node
#   sudo bash mainnet-pool.sh pool      # kstd-pool (official mode) and the hourly payouts
#   sudo bash mainnet-pool.sh tunnel <API host name>   # the pool's HTTPS API
#   sudo bash mainnet-pool.sh lockdown <admin user>     # BEFORE GENESIS (checklist
#       gate): ends sudo without a password; only the services' restarts
#       and a payout round stay password-free, and the logs are read
#       without sudo (owner 2026-12-20: nopasswd for the setup only)
#   sudo bash mainnet-pool.sh status
#
# Every phase can be run again: it keeps keys, chain data and the ledger,
# and never writes over a key, a certificate or the payout password.
#
# What the server ends up with:
#   - an admin user with sudo, SSH by key only (no passwords, no root login,
#     only that user), and a firewall open for SSH and the pool's four
#     stratum ports only; the node's P2P port stays closed (outbound
#     connections only) unless OPEN_P2P=1; the stats port stays on
#     127.0.0.1, reached only through the tunnel
#   - Ubuntu's security updates installed automatically (no automatic
#     reboot: a reboot is the operator's call), time kept by
#     systemd-timesyncd, core dumps off everywhere
#   - three service accounts, kept apart (review of this script, M2, M3):
#       keystead  the node and the pool server (network-facing); writes only
#                 the node's data folder and the pool's state
#       kpayout   the payout commands; alone can read the payout key, and
#                 alone ever gets its password, only for the commands that sign
#       kbuild    builds from source with the toolchain the source pins;
#                 nothing that runs later can write where it builds
#   - kstd-node on mainnet as `keystead`, over IPv4 and IPv6
#   - kstd-pool in official mode, over IPv4 and IPv6: RandomX and KawPow on 3333 (plain) and
#     3443 (TLS, pinned by the release), SHA-256d on 3334 and Scrypt on 3335
#     with a standalone parent (KSTD only; no BTC or LTC node, key or payout)
#   - payouts every hour at :15 to everyone owed 10 KSTD or more, signed
#     with an encrypted hot key whose password is a root-only systemd
#     credential (payout plan §2.6, options (a) and (b))
#   - cloudflared running the pool API's tunnel as its own user
#
# The payout key is hot by design: it holds what the pool owes its miners
# until the next hourly batch. The encryption protects backups and copies
# of the key file, not a server someone controls.
set -euo pipefail
# With pipefail, a pipe whose reader stops early (head, grep -q, awk's
# exit) fails when its writer is killed by SIGPIPE, and set -e then ends
# the script without a word (found running harden, 2026-12-20: sshd -T |
# awk '...; exit'). Readers here read to the end instead.

PHASE="${1:-}"
NETWORK=mainnet
SVC_USER=keystead
PAY_USER=kpayout
BUILD_USER=kbuild
POOL_GROUP=kstdpool
HOME_DIR=/var/lib/keystead
DATA_DIR="$HOME_DIR/$NETWORK"
BUILD_HOME=/var/lib/keystead-build
SRC_DIR="$BUILD_HOME/src"
POOL_DIR=/var/lib/keystead-pool
# The key and its daily-limit record: outside the pool's folder, so the
# pool server's account can't rename or replace the folder (review of the
# daily cap, M1).
KEY_DIR=/var/lib/keystead-payout
KEY="$KEY_DIR/payout.key"
CRED_DIR=/etc/keystead/credentials
PASSWORD_FILE="$CRED_DIR/payout-key"
# Where payout alerts go (a webhook URL; it can hold a token): root only.
ALERT_URL_FILE="$CRED_DIR/alert-url"
TLS_KEY=/etc/keystead/pool-tls.key
TLS_CRT=/etc/keystead/pool-tls.crt
P2P_PORT=19333
STRATUM_PORT=3333 TLS_PORT=3443 SHA256D_PORT=3334 SCRYPT_PORT=3335 STATS_PORT=3380
CPU_DIFF=1000 GPU_DIFF=1000 SHA256D_DIFF=65536 SCRYPT_DIFF=65536
# 10 KSTD (ADR 0105's addendum, mainnet's minimum payout).
THRESHOLD=1000000000

say() { printf '\n==> %s\n' "$*"; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }

[ "$(id -u)" -eq 0 ] || die "run as root: sudo bash mainnet-pool.sh <phase>"
command -v apt-get >/dev/null || die "this script expects Ubuntu (apt-get)"
export DEBIAN_FRONTEND=noninteractive

as_build() { runuser -u "$BUILD_USER" -- env -i HOME="$BUILD_HOME" PATH="$BUILD_HOME/.cargo/bin:/usr/local/bin:/usr/bin:/bin" "$@"; }
need_bin() { [ -x "/usr/local/bin/$1" ] || die "no /usr/local/bin/$1: run the build phase first"; }

# The service accounts and the pool's shared folder (made once, kept).
accounts() {
  getent group "$POOL_GROUP" >/dev/null || groupadd --system "$POOL_GROUP"
  id "$SVC_USER" >/dev/null 2>&1 || \
    useradd --system --home-dir "$HOME_DIR" --create-home --shell /usr/sbin/nologin "$SVC_USER"
  id "$PAY_USER" >/dev/null 2>&1 || \
    useradd --system --no-create-home --home-dir /nonexistent --shell /usr/sbin/nologin "$PAY_USER"
  id "$BUILD_USER" >/dev/null 2>&1 || \
    useradd --system --home-dir "$BUILD_HOME" --create-home --shell /usr/sbin/nologin "$BUILD_USER"
  usermod -aG "$POOL_GROUP" "$SVC_USER"
  usermod -aG "$POOL_GROUP" "$PAY_USER"
  install -d -o "$SVC_USER" -g "$SVC_USER" -m 0700 "$HOME_DIR" "$DATA_DIR"
  install -d -o "$BUILD_USER" -g "$BUILD_USER" -m 0700 "$BUILD_HOME"
  # The ledger: written by the pool (keystead) and the payout commands
  # (kpayout), both with umask 007, in a setgid folder of their group.
  # Owned by root, so neither account can change its mode (re-review).
  install -d -o root -g "$POOL_GROUP" -m 2770 "$POOL_DIR"
  # The key and its send record: kpayout's alone; the pool server never
  # sees them.
  install -d -o "$PAY_USER" -g "$PAY_USER" -m 0700 "$KEY_DIR"
}

harden() {
  local admin="${1:-}" pubkey="${2:-}" nopasswd=0 open_p2p=0 opt
  [ -n "$admin" ] && [ -n "$pubkey" ] || die "usage: sudo bash mainnet-pool.sh harden <admin user> <ssh public key file> [nopasswd] [open-p2p]"
  shift 2
  for opt in "$@"; do
    case "$opt" in
      nopasswd) nopasswd=1 ;;
      open-p2p) open_p2p=1 ;;
      *) die "unknown option $opt (nopasswd, open-p2p)" ;;
    esac
  done
  case "$admin" in *[!a-z0-9_-]*|'') die "the admin user name must be lowercase letters, digits, - or _" ;; esac
  [ -f "$pubkey" ] || die "no file $pubkey"
  local key_line
  key_line=$(grep -m 1 -E '^(ssh-ed25519|ssh-rsa|ecdsa-sha2-nistp(256|384|521)) [A-Za-z0-9+/=]+( .*)?$' "$pubkey") \
    || die "$pubkey holds no SSH public key (ssh-ed25519 ..., ssh-rsa ...)"

  say "Packages"
  apt-get update -q
  apt-get -o Dpkg::Options::=--force-confdef -o Dpkg::Options::=--force-confold upgrade -y -q
  apt-get install -y -q ufw unattended-upgrades openssl curl ca-certificates python3 util-linux

  say "Admin user $admin (sudo, SSH key only)"
  if ! id "$admin" >/dev/null 2>&1; then
    useradd --create-home --shell /bin/bash --groups sudo "$admin"
  else
    usermod -aG sudo "$admin"
  fi
  install -d -o "$admin" -g "$admin" -m 0700 "/home/$admin/.ssh"
  touch "/home/$admin/.ssh/authorized_keys"
  grep -qxF "$key_line" "/home/$admin/.ssh/authorized_keys" || printf '%s\n' "$key_line" >> "/home/$admin/.ssh/authorized_keys"
  chown "$admin:$admin" "/home/$admin/.ssh/authorized_keys"
  chmod 0600 "/home/$admin/.ssh/authorized_keys"
  if [ "$nopasswd" = 1 ]; then
    # Anyone with the SSH key then has root without a further secret.
    printf '%s ALL=(ALL:ALL) NOPASSWD:ALL\n' "$admin" > "/etc/sudoers.d/90-$admin"
    chmod 0440 "/etc/sudoers.d/90-$admin"
    visudo -cf "/etc/sudoers.d/90-$admin" >/dev/null || { rm -f "/etc/sudoers.d/90-$admin"; die "sudoers check failed"; }
    echo "sudo without a password (nopasswd)"
  elif ! passwd -S "$admin" | awk '{s = $2} END {exit !(s == "P")}'; then
    echo "Set $admin's password: sudo asks for it (SSH never does)."
    passwd "$admin"
  fi

  say "SSH: key only, no root, only $admin"
  # sshd takes the FIRST value it reads for most settings, and reads
  # sshd_config.d in name order: 00- comes before the image's own files
  # (50-cloud-init.conf may turn passwords back on).
  cat > /etc/ssh/sshd_config.d/00-keystead.conf <<EOF
PermitRootLogin no
PasswordAuthentication no
KbdInteractiveAuthentication no
PubkeyAuthentication yes
AuthenticationMethods publickey
AllowUsers $admin
X11Forwarding no
AllowAgentForwarding no
MaxAuthTries 3
LoginGraceTime 30
EOF
  sshd -t || { rm -f /etc/ssh/sshd_config.d/00-keystead.conf; die "sshd refused the new settings; nothing changed"; }
  systemctl reload ssh 2>/dev/null || systemctl reload sshd
  echo "reloaded: this session stays open"

  say "Firewall: SSH and the pool's stratum ports only"
  local ssh_port
  # sshd's own word for its port (sudo drops SSH_CONNECTION).
  ssh_port=$(sshd -T 2>/dev/null | awk '$1 == "port" && !p {p = $2} END {print p}')
  case "$ssh_port" in ''|*[!0-9]*) ssh_port=22 ;; esac
  ufw default deny incoming >/dev/null
  ufw default allow outgoing >/dev/null
  ufw limit "$ssh_port/tcp" >/dev/null
  for p in "$STRATUM_PORT" "$TLS_PORT" "$SHA256D_PORT" "$SCRYPT_PORT"; do
    ufw allow "$p/tcp" >/dev/null
  done
  if [ "$open_p2p" = 1 ]; then ufw allow "$P2P_PORT/tcp" >/dev/null; fi
  # ufw's rules for IPv6 too (Ubuntu's default; made sure of here).
  sed -i 's/^IPV6=.*/IPV6=yes/' /etc/default/ufw
  ufw --force enable >/dev/null
  ufw status verbose | sed 's/^/  /'

  say "Automatic security updates (no automatic reboot)"
  cat > /etc/apt/apt.conf.d/20auto-upgrades <<'EOF'
APT::Periodic::Update-Package-Lists "1";
APT::Periodic::Unattended-Upgrade "1";
APT::Periodic::AutocleanInterval "7";
EOF
  cat > /etc/apt/apt.conf.d/52keystead-unattended <<'EOF'
Unattended-Upgrade::Automatic-Reboot "false";
Unattended-Upgrade::Remove-Unused-Dependencies "true";
EOF
  systemctl enable --now unattended-upgrades >/dev/null
  unattended-upgrade --dry-run >/dev/null 2>&1 && echo "on (Ubuntu's security origin)"

  say "Core dumps off (a dump could hold the payout key)"
  cat > /etc/security/limits.d/90-no-core.conf <<'EOF'
* hard core 0
* soft core 0
EOF
  cat > /etc/sysctl.d/90-keystead-no-core.conf <<'EOF'
kernel.core_pattern=|/bin/false
fs.suid_dumpable=0
EOF
  install -d /etc/systemd/coredump.conf.d
  printf '[Coredump]\nStorage=none\nProcessSizeMax=0\n' > /etc/systemd/coredump.conf.d/90-off.conf
  install -d /etc/systemd/system.conf.d
  printf '[Manager]\nDefaultLimitCORE=0\n' > /etc/systemd/system.conf.d/90-no-core.conf
  # Apport would set its own core pattern back.
  systemctl disable --now apport.service >/dev/null 2>&1 || true
  sysctl --system >/dev/null
  systemctl daemon-reexec
  echo "core pattern: $(cat /proc/sys/kernel/core_pattern)"

  say "IPv6: one socket takes both (the pool listens on [::])"
  printf 'net.ipv6.bindv6only=0\n' > /etc/sysctl.d/90-keystead-dual-stack.conf
  sysctl --system >/dev/null
  ip -6 addr show scope global | awk '/inet6/ && n++ < 3 {print "  " $2}'
  ip -6 addr show scope global | grep inet6 >/dev/null || echo "  (no global IPv6 address yet: the AAAA record has nothing to reach)"

  say "Time"
  timedatectl set-ntp true
  systemctl enable --now systemd-timesyncd >/dev/null 2>&1 || true
  sleep 3
  timedatectl show -p NTPSynchronized -p Timezone | sed 's/^/  /'

  cat <<EOF

Hardened. NOW, before closing this session, from the build PC in a second
terminal:
  ssh -i <the key> $admin@<this server>      then: sudo true
Only once that works, close this session. If it doesn't, fix it from here
(this session stays open): /etc/ssh/sshd_config.d/00-keystead.conf.
Next: sudo bash mainnet-pool.sh build keystead-src.tar.gz
EOF
}

build() {
  local archive="${1:-}"
  [ -n "$archive" ] && [ -f "$archive" ] || die "usage: sudo bash mainnet-pool.sh build keystead-src.tar.gz"
  archive="$(readlink -f "$archive")"
  say "Build tools"
  apt-get update -q
  apt-get install -y -q build-essential clang libclang-dev cmake pkg-config curl ca-certificates
  say "Accounts"
  accounts
  say "Rust (rustup only: the toolchain is the one the source pins, rust-toolchain.toml)"
  if [ ! -x "$BUILD_HOME/.cargo/bin/rustup" ]; then
    as_build bash -c 'curl --proto "=https" --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain none'
  fi
  say "Source"
  rm -rf "$SRC_DIR"
  install -d -o "$BUILD_USER" -g "$BUILD_USER" -m 0700 "$SRC_DIR"
  tar -xzf "$archive" -C "$SRC_DIR"
  grep -q $'\r' "$SRC_DIR/Cargo.toml" && die "the archive has Windows line endings: make it with
  git -c core.autocrlf=false -c core.eol=lf archive --format=tar.gz -o keystead-src.tar.gz <commit>"
  [ -f "$SRC_DIR/rust-toolchain.toml" ] || die "the source pins no toolchain (rust-toolchain.toml)"
  chown -R "$BUILD_USER:$BUILD_USER" "$SRC_DIR"
  say "Build (20-40 minutes)"
  local mem_kb jobs
  mem_kb=$(awk '/MemTotal/ {print $2}' /proc/meminfo)
  # About 2 GB per rustc job; RocksDB's bundled header needs <cstdint> on
  # GCC 15 (as setup.sh).
  jobs=$(( mem_kb / 2000000 )); [ "$jobs" -lt 1 ] && jobs=1; [ "$jobs" -gt "$(nproc)" ] && jobs=$(nproc)
  as_build bash -c "cd '$SRC_DIR' && rustc --version && CXXFLAGS='-include cstdint' cargo build --release --locked -j $jobs \
    -p keystead-node -p keystead-pool --bin kstd-node --bin kstd-cli --bin kstd-pool --bin kstd-payout"
  install -m 0755 "$SRC_DIR"/target/release/{kstd-node,kstd-cli,kstd-pool,kstd-payout} /usr/local/bin/
  sha256sum /usr/local/bin/{kstd-node,kstd-cli,kstd-pool,kstd-payout} | sed 's/^/  /'
}

keys() {
  need_bin kstd-payout
  accounts
  install -d -m 0755 /etc/keystead

  say "TLS certificate for stratum (ADR 0118): long-lived, pinned by the release"
  if [ ! -e "$TLS_KEY" ] && [ ! -e "$TLS_CRT" ]; then
    ( umask 077; openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -days 36500 -nodes \
        -subj "/CN=keystead $NETWORK pool" -keyout "$TLS_KEY" -out "$TLS_CRT" 2>/dev/null )
    chown root:"$SVC_USER" "$TLS_KEY" "$TLS_CRT"; chmod 0640 "$TLS_KEY"; chmod 0644 "$TLS_CRT"
    echo "made (never replaced by this script: a new one needs a new release)"
  else
    echo "kept"
  fi
  local fp
  fp=$(openssl x509 -in "$TLS_CRT" -outform der | sha256sum | cut -d' ' -f1)

  say "Payout key (encrypted; its password a root-only credential for the hourly payouts)"
  if [ -e "$KEY" ]; then
    echo "kept: $KEY"
    [ -s "$PASSWORD_FILE" ] || die "$KEY exists but $PASSWORD_FILE doesn't: put the key's password there (root, 0600)"
  else
    [ ! -e "$PASSWORD_FILE" ] || die "$PASSWORD_FILE exists without a key: remove it yourself after checking, then run again"
    local pw pw2
    while :; do
      read -r -s -p "New password for the payout key (12+ characters): " pw; echo
      read -r -s -p "Again: " pw2; echo
      [ "$pw" = "$pw2" ] && [ ${#pw} -ge 12 ] && break
      echo "They differ, or are shorter than 12 characters. Again."
    done
    install -d -m 0700 "$CRED_DIR"
    ( umask 077; printf '%s' "$pw" > "$PASSWORD_FILE" )
    chmod 0600 "$PASSWORD_FILE"
    # The password reaches kstd-payout through its environment, never its
    # command line (which any user can read in /proc).
    local out new_addr
    out=$(cd "$KEY_DIR" && KSTD_PAYOUT_KEY_PASSWORD="$pw" setpriv --reuid="$PAY_USER" --regid="$PAY_USER" \
      --init-groups -- /usr/local/bin/kstd-payout init --network "$NETWORK" --key "$KEY")
    unset pw pw2
    printf '%s\n' "$out" | sed 's/^/  /'
    chmod 0600 "$KEY"
    new_addr=$(printf '%s\n' "$out" | sed -n 's/^its address (pay your pool.s blocks here): //p' | tr -d '[:space:]')
    case "$new_addr" in kstd1*) ;; *) die "kstd-payout init printed no kstd1 address" ;; esac
    case "$new_addr" in *[!a-z0-9]*) die "unexpected address text: $new_addr" ;; esac
    printf 'POOL_ADDRESS=%s\n' "$new_addr" > /etc/keystead/pool.conf
    chmod 0644 /etc/keystead/pool.conf
    echo "Keep the password somewhere safe too: without it the key file is useless."
  fi
  local addr
  addr=$(sed -n 's/^POOL_ADDRESS=//p' /etc/keystead/pool.conf 2>/dev/null | tail -1)
  cat <<EOF

For the release (MAINNET_POOL and official_pool::MAINNET), send these to Claude:
  TLS certificate SHA-256: $fp
  pool address:            ${addr:-(see the 'its address' line above; put it in /etc/keystead/pool.conf as POOL_ADDRESS=...)}
Neither is secret. Next: sudo bash mainnet-pool.sh node
EOF
}

node() {
  need_bin kstd-node
  say "kstd-node on $NETWORK"
  cat > /usr/local/bin/kstd <<EOF
#!/bin/sh
# This server's mainnet node: kstd getblockchaininfo, kstd getpeerinfo
exec runuser -u $SVC_USER -- /usr/local/bin/kstd-cli --network $NETWORK --datadir $DATA_DIR "\$@"
EOF
  chmod 0755 /usr/local/bin/kstd
  cat > /etc/systemd/system/kstd-node.service <<EOF
[Unit]
Description=Keystead $NETWORK node (for the official pool)
After=network-online.target time-sync.target
Wants=network-online.target

[Service]
User=$SVC_USER
Group=$SVC_USER
ExecStart=/usr/local/bin/kstd-node --network $NETWORK --datadir $DATA_DIR
# The node stops cleanly on its RPC "stop"; it has no signal handler.
ExecStop=/usr/local/bin/kstd-cli --network $NETWORK --datadir $DATA_DIR stop
TimeoutStopSec=60
Restart=on-failure
RestartSec=10
LimitNOFILE=65536
LimitCORE=0
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
PrivateDevices=yes
ProtectKernelTunables=yes
ProtectKernelModules=yes
ProtectControlGroups=yes
RestrictSUIDSGID=yes
# Only its data folder (review of this script, M3); other processes'
# /proc entries hidden (M2).
ReadWritePaths=$DATA_DIR
InaccessiblePaths=-$POOL_DIR -$KEY_DIR -$CRED_DIR -$BUILD_HOME
ProtectProc=invisible

[Install]
WantedBy=multi-user.target
EOF
  systemctl daemon-reload
  systemctl enable kstd-node >/dev/null
  systemctl restart kstd-node
  sleep 5
  kstd getblockchaininfo || echo "(RPC not up yet: try 'kstd getblockchaininfo' in a minute)"
}

pool() {
  need_bin kstd-pool
  systemctl is-active --quiet kstd-node || die "the node isn't running: run the node phase"
  [ -e "$KEY" ] && [ -s "$PASSWORD_FILE" ] && [ -e "$TLS_CRT" ] || die "run the keys phase first"
  # shellcheck disable=SC1091
  . /etc/keystead/pool.conf 2>/dev/null || true
  [ -n "${POOL_ADDRESS:-}" ] || die "no POOL_ADDRESS in /etc/keystead/pool.conf (the keys phase prints it)"
  case "$POOL_ADDRESS" in *[!a-z0-9]*) die "POOL_ADDRESS must be a lowercase address" ;; esac

  say "Where payout alerts go (review of the daily cap, M2)"
  # Daily-limit warnings and refusals, and any stopped round, are posted
  # here as well as logged. Typed or pasted, not shown, never an argument
  # (it can carry a token); from a script: printf '%s\n' "$URL" | sudo bash
  # mainnet-pool.sh pool. To change it later: edit $ALERT_URL_FILE (one
  # line, root only) and run this phase again, which posts a test.
  install -m 0755 "$SRC_DIR/tools/seed-node/alert-post.py" /usr/local/bin/kstd-alert-post
  if [ ! -e "$ALERT_URL_FILE" ]; then
    local url=""
    if [ -t 0 ]; then
      read -r -s -p "Alert webhook URL (Discord, Slack or any https URL; Enter for none): " url || url=""
      echo
    else
      read -r url || url=""
    fi
    install -d -m 0700 "$CRED_DIR"
    ( umask 077; printf '%s' "$url" > "$ALERT_URL_FILE" )
  else
    echo "kept: $ALERT_URL_FILE"
  fi
  if [ -s "$ALERT_URL_FILE" ]; then
    # A test now, so a mistyped URL is found today, not at the first alert.
    { head -n 1 "$ALERT_URL_FILE"; echo; echo "[kstd-payout $NETWORK] test: the pool's payout alerts arrive here"; } \
      | /usr/local/bin/kstd-alert-post || die "the test alert wasn't posted: fix $ALERT_URL_FILE (or empty it for none) and run this phase again"
    echo "test alert posted: check it arrived"
  else
    echo "none: alerts only in journalctl -u kstd-payout (grep ALERT)"
  fi

  say "kstd-pool, official mode"
  cat > /etc/systemd/system/kstd-pool.service <<EOF
[Unit]
Description=Keystead $NETWORK official mining pool (CPU, GPU and ASIC stratum)
After=kstd-node.service
BindsTo=kstd-node.service

[Service]
User=$SVC_USER
Group=$SVC_USER
SupplementaryGroups=$POOL_GROUP
# The ledger's files stay writable by the payout commands' account.
UMask=0007
WorkingDirectory=$POOL_DIR
# The node writes a new RPC cookie on each start; the pool reads it once.
ExecStartPre=/bin/sh -c 'for i in \$(seq 90); do /usr/local/bin/kstd-cli --network $NETWORK --datadir $DATA_DIR getblockchaininfo >/dev/null 2>&1 && exit 0; sleep 2; done; echo "the node does not answer RPC" >&2; exit 1'
# ASIC lanes: no --btc-*/--ltc-* option, so a standalone parent, KSTD only
# (mainnet refuses those options anyway).
ExecStart=/usr/local/bin/kstd-pool serve --network $NETWORK --mode official --address $POOL_ADDRESS \\
  --lane randomx:$CPU_DIFF --lane kawpow:$GPU_DIFF --listen [::]:$STRATUM_PORT \\
  --tls-listen [::]:$TLS_PORT --tls-cert $TLS_CRT --tls-key $TLS_KEY \\
  --asic-lane sha256d:$SHA256D_PORT:$SHA256D_DIFF --asic-lane scrypt:$SCRYPT_PORT:$SCRYPT_DIFF --asic-host [::] \\
  --stats 127.0.0.1:$STATS_PORT --cookie $DATA_DIR/.cookie --ledger $POOL_DIR/pool-ledger.json \\
  --threshold $THRESHOLD
Restart=always
RestartSec=15
TimeoutStartSec=240
LimitNOFILE=65536
LimitCORE=0
TemporaryFileSystem=$HOME_DIR:ro
BindReadOnlyPaths=$DATA_DIR
InaccessiblePaths=-$DATA_DIR/node_key -$DATA_DIR/chain -$DATA_DIR/relay.db -$DATA_DIR/relay.db-wal -$DATA_DIR/relay.db-shm -$DATA_DIR/peers.dat -$KEY_DIR -$CRED_DIR -$BUILD_HOME
ProtectProc=invisible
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
MemoryMax=3G
OOMScoreAdjust=300
TasksMax=512

[Install]
WantedBy=multi-user.target kstd-node.service
EOF

  say "Operator command kpool (as $SVC_USER, mainnet, official mode)"
  cat > /usr/local/bin/kpool <<EOF
#!/bin/sh
# Runs kstd-pool as the payout account ($PAY_USER), official mode, e.g.
#   sudo kpool plan --network $NETWORK --ledger $POOL_DIR/pool-ledger.json
# A command that needs the key asks for its password: type it at the prompt,
# never on a command line. Commands that change the ledger refuse while the
# pool runs. setpriv, not runuser: no PAM session to reset the umask.
cd $POOL_DIR && umask 007 && exec setpriv --reuid=$PAY_USER --regid=$PAY_USER --init-groups -- /usr/local/bin/kstd-pool "\$@" --mode official
EOF
  chmod 0755 /usr/local/bin/kpool
  install -m 0755 "$SRC_DIR/tools/seed-node/payout-auto.sh" /usr/local/bin/kstd-payout-auto
  install -m 0755 "$SRC_DIR/tools/seed-node/payout-failed.sh" /usr/local/bin/kstd-payout-failed

  say "Hourly payouts (at :15)"
  cat > /etc/systemd/system/kstd-payout.service <<EOF
[Unit]
Description=Keystead $NETWORK pool: one payout round (KSTD)
After=kstd-node.service kstd-pool.service
# A round failing without its own alert is posted anyway (owner 2026-12-20:
# a silent payout failure is the one to hear about).
OnFailure=kstd-payout-failed.service

[Service]
Type=oneshot
Environment=NETWORK=$NETWORK LEDGER=$POOL_DIR/pool-ledger.json KEY=$KEY
# No parent coins on mainnet: an empty list, not the testnet default.
Environment=PARENTS=
# The payout key's password, handed to this unit only (payout plan §2.6),
# and the node's RPC cookie (readable by the node's account alone): the
# round gives $PAY_USER a private copy in its runtime folder.
LoadCredential=payout-key:$PASSWORD_FILE
LoadCredential=node-cookie:$DATA_DIR/.cookie
LoadCredential=alert-url:$ALERT_URL_FILE
RuntimeDirectory=kstd-payout
RuntimeDirectoryMode=0711
ExecStart=/usr/local/bin/kstd-payout-auto
LimitCORE=0
# Root, for systemctl stop/start of the pool; little else (review, L8).
NoNewPrivileges=yes
ProtectSystem=strict
ReadWritePaths=$POOL_DIR $KEY_DIR /run
ProtectHome=yes
PrivateTmp=yes
PrivateDevices=yes
ProtectKernelTunables=yes
ProtectKernelModules=yes
ProtectKernelLogs=yes
ProtectClock=yes
ProtectHostname=yes
RestrictRealtime=yes
LockPersonality=yes
SystemCallArchitectures=native
EOF
  cat > /etc/systemd/system/kstd-payout-failed.service <<EOF
[Unit]
Description=Keystead $NETWORK pool: alert that a payout round failed

[Service]
Type=oneshot
Environment=NETWORK=$NETWORK
# Root, for the root-only alert URL; reads, posts, writes nothing.
ExecStart=/usr/local/bin/kstd-payout-failed
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
PrivateDevices=yes
ProtectKernelTunables=yes
ProtectKernelModules=yes
ProtectControlGroups=yes
EOF
  cat > /etc/systemd/system/kstd-payout.timer <<'EOF'
[Unit]
Description=Keystead mainnet pool: payouts every hour (ADR 0105's addendum)

[Timer]
OnCalendar=*:15
Persistent=true

[Install]
WantedBy=timers.target
EOF
  systemctl daemon-reload
  systemctl enable kstd-pool kstd-payout.timer >/dev/null
  systemctl restart kstd-pool
  systemctl restart kstd-payout.timer
  sleep 8
  systemctl --no-pager --lines=0 status kstd-pool || true
  journalctl -u kstd-pool --no-pager -n 15 || true
  local fp
  fp=$(openssl x509 -in "$TLS_CRT" -outform der | sha256sum | cut -d' ' -f1)
  cat <<EOF

The pool runs. Stratum (mainnet-pool.keysteadcoin.com):
  CPU / GPU      stratum+tcp://<host>:$STRATUM_PORT   and   stratum+ssl://<host>:$TLS_PORT (SHA-256 $fp)
  SHA-256 ASICs  stratum+tcp://<host>:$SHA256D_PORT   (KSTD only)
  Scrypt ASICs   stratum+tcp://<host>:$SCRYPT_PORT   (KSTD only)
Payouts: systemctl list-timers kstd-payout.timer; journalctl -u kstd-payout
Next: sudo bash mainnet-pool.sh tunnel <API host name>
EOF
}

tunnel() {
  local host="${1:-}"
  [ -n "$host" ] || die "usage: sudo bash mainnet-pool.sh tunnel <API host name, e.g. mainnet-pool-api.keysteadcoin.com>"
  case "$host" in *[!a-z0-9.-]*) die "bad host name" ;; esac
  local name=keystead-pool-mainnet
  say "cloudflared from Cloudflare's package repository"
  if ! command -v cloudflared >/dev/null; then
    install -d -m 0755 /usr/share/keyrings
    curl -fsSL https://pkg.cloudflare.com/cloudflare-main.gpg -o /usr/share/keyrings/cloudflare-main.gpg
    echo 'deb [signed-by=/usr/share/keyrings/cloudflare-main.gpg] https://pkg.cloudflare.com/cloudflared any main' \
      > /etc/apt/sources.list.d/cloudflared.list
    apt-get update -q && apt-get install -y -q cloudflared
  fi
  cloudflared --version
  id cloudflared >/dev/null 2>&1 || \
    useradd --system --no-create-home --home-dir /nonexistent --shell /usr/sbin/nologin cloudflared

  say "The tunnel $name -> $host -> http://127.0.0.1:$STATS_PORT"
  if [ ! -e /root/.cloudflared/cert.pem ] && ! ls /etc/cloudflared/*.json >/dev/null 2>&1; then
    echo "cloudflared prints a URL: open it, log in to Cloudflare and pick keysteadcoin.com."
    cloudflared tunnel login
  fi
  if ! ls /etc/cloudflared/*.json >/dev/null 2>&1; then
    cloudflared tunnel list --output json | python3 -c "import json,sys; sys.exit(0 if any(t['name']=='$name' for t in json.load(sys.stdin)) else 1)" \
      || cloudflared tunnel create "$name"
    cloudflared tunnel route dns --overwrite-dns "$name" "$host"
    local uuid
    uuid=$(cloudflared tunnel list --output json | python3 -c "import json,sys; print(next(t['id'] for t in json.load(sys.stdin) if t['name']=='$name'))")
    install -d -m 0750 -o root -g cloudflared /etc/cloudflared
    install -m 0640 -o root -g cloudflared "/root/.cloudflared/$uuid.json" "/etc/cloudflared/$uuid.json"
    cat > /etc/cloudflared/config.yml <<EOF
# The official mainnet pool's API (its /stats and /miner/), by the tunnel's
# UUID: run by name, cloudflared would need the zone certificate.
tunnel: $uuid
credentials-file: /etc/cloudflared/$uuid.json
ingress:
  - hostname: $host
    service: http://127.0.0.1:$STATS_PORT
  - service: http_status:404
EOF
    chown root:cloudflared /etc/cloudflared/config.yml; chmod 0640 /etc/cloudflared/config.yml
  fi
  cloudflared tunnel --config /etc/cloudflared/config.yml ingress validate
  install -m 0644 "$SRC_DIR/tools/public-api/cloudflared.service" /etc/systemd/system/cloudflared.service
  sed -i "s#^Description=.*#Description=Cloudflare Tunnel $name ($host)#" /etc/systemd/system/cloudflared.service
  systemctl daemon-reload
  systemctl enable --now cloudflared >/dev/null
  systemctl restart cloudflared
  # The zone-wide certificate can make and route tunnels for the whole
  # domain; running this one doesn't need it (tools/public-api/reminder.md).
  if [ -e /root/.cloudflared/cert.pem ]; then
    shred -u /root/.cloudflared/cert.pem && echo "removed the zone certificate (cert.pem)"
  fi
  sleep 5
  local answer
  if answer=$(curl -fsS --max-time 15 "https://$host/stats"); then
    printf '%s\n' "${answer:0:300}"
  else
    echo "(not answering yet: try curl https://$host/stats in a minute)"
  fi
}

# Before genesis (owner 2026-12-20): sudo without a password was for the
# setup only. Afterwards the admin needs its password for sudo, except for
# the commands below, which can't give a shell or change what runs: exact
# arguments (sudoers matches them whole), NOEXEC on top. The logs need no
# sudo at all: the systemd-journal group reads them (journalctl as root
# would open a pager that can run a shell).
lockdown() {
  local admin="${1:-}"
  [ -n "$admin" ] || die "usage: sudo bash mainnet-pool.sh lockdown <admin user>"
  case "$admin" in *[!a-z0-9_-]*) die "the admin user name must be lowercase letters, digits, - or _" ;; esac
  id "$admin" >/dev/null 2>&1 || die "no user $admin"
  # Root stays reachable with the password only through the sudo group
  # (re-review, L-5), and the password must never open SSH (L-7).
  id -nG "$admin" | tr ' ' '\n' | grep -x sudo >/dev/null || die "$admin isn't in the sudo group: nothing changed"
  sshd -T 2>/dev/null | grep -ix 'passwordauthentication no' >/dev/null \
    || die "SSH still takes passwords: run the harden phase first; nothing changed"

  say "A password for $admin (sudo asks for it from now on; SSH never does)"
  # Without one, removing the password-free sudo would leave no way to root
  # but the provider's rescue console.
  if ! passwd -S "$admin" | awk '{s = $2} END {exit !(s == "P")}'; then
    passwd "$admin"
  fi
  passwd -S "$admin" | awk '{s = $2} END {exit !(s == "P")}' || die "$admin has no password: nothing changed"

  say "Password-free sudo: only the services' restarts and a payout round"
  local f=/etc/sudoers.d/90-$admin tmp alias
  # One alias per admin: a second admin's file can't clash (re-review, L-6).
  alias="KSTD_OPS_$(printf '%s' "$admin" | tr 'a-z-' 'A-Z_')"
  tmp=$(mktemp)
  {
    printf '# mainnet-pool.sh lockdown: everything else asks for the password.\n'
    printf 'Cmnd_Alias %s = ' "$alias"
    printf '/usr/bin/systemctl restart kstd-node.service, '
    printf '/usr/bin/systemctl restart kstd-pool.service, '
    printf '/usr/bin/systemctl restart kstd-payout.timer, '
    printf '/usr/bin/systemctl start kstd-payout.service, '
    printf '/usr/bin/systemctl restart cloudflared.service\n'
    printf '%s ALL=(root) NOPASSWD:NOEXEC: %s\n' "$admin" "$alias"
  } > "$tmp"
  visudo -cf "$tmp" >/dev/null || { rm -f "$tmp"; die "sudoers check failed: nothing changed"; }
  # The old file kept until the whole configuration checks with the new one.
  install -d -m 0700 /root/sudoers-removed
  [ ! -e "$f" ] || cp -a "$f" "/root/sudoers-removed/90-$admin.before-lockdown"
  install -m 0440 -o root -g root "$tmp" "$f"
  rm -f "$tmp"
  if ! visudo -c >/dev/null; then
    if [ -e "/root/sudoers-removed/90-$admin.before-lockdown" ]; then
      install -m 0440 -o root -g root "/root/sudoers-removed/90-$admin.before-lockdown" "$f"
    else
      rm -f "$f"
    fi
    die "the sudo configuration didn't check with the new rule: $f put back as it was"
  fi
  # The image's own rule (cloud-init: the first user without a password)
  # is moved aside, not deleted.
  # cloud-init writes it again on a new instance (a provider's restore):
  # the status phase then shows sudo is no longer locked down.
  if [ -e /etc/sudoers.d/90-cloud-init-users ]; then
    mv /etc/sudoers.d/90-cloud-init-users /root/sudoers-removed/
    echo "moved /etc/sudoers.d/90-cloud-init-users to /root/sudoers-removed/"
  fi
  visudo -c >/dev/null || die "sudoers no longer checks after moving cloud-init's rule: put /root/sudoers-removed/90-cloud-init-users back from this root session before closing it"

  say "Logs without sudo"
  usermod -aG systemd-journal "$admin"
  echo "$admin is in systemd-journal: journalctl -u kstd-pool (from its next login)"

  say "Check"
  local left
  left=$(grep -rlE 'NOPASSWD: *ALL' /etc/sudoers /etc/sudoers.d 2>/dev/null || true)
  [ -z "$left" ] || die "still a password-free sudo for everything in: $left"
  sudo -l -U "$admin" | sed 's/^/  /'
  cat <<EOF

Locked down. NOW, before closing this session, in a second terminal:
  ssh $admin@<this server>     then: sudo -k; sudo true   (asks for the password)
                                and: sudo -k; sudo systemctl restart kstd-pool.service   (doesn't)
Only once both work, close this session.
EOF
}

status() {
  if grep -rqE 'NOPASSWD: *ALL' /etc/sudoers /etc/sudoers.d 2>/dev/null; then
    echo "  sudo: password-free for everything (run lockdown before genesis)"
  else
    echo "  sudo: locked down"
  fi
  for u in kstd-node kstd-pool kstd-payout.timer cloudflared unattended-upgrades systemd-timesyncd; do
    printf '  %-22s %s\n' "$u" "$(systemctl is-active "$u" 2>/dev/null || true)"
  done
  ufw status | sed 's/^/  /'
  timedatectl show -p NTPSynchronized | sed 's/^/  /'
  echo "  core pattern: $(cat /proc/sys/kernel/core_pattern)"
  local out
  if command -v kstd >/dev/null && out=$(kstd getblockchaininfo 2>/dev/null); then printf '%s\n' "${out:0:400}"; fi
  if out=$(curl -fsS --max-time 10 "http://127.0.0.1:$STATS_PORT/stats" 2>/dev/null); then printf '%s\n' "${out:0:400}"; fi
  systemctl list-timers kstd-payout.timer --no-pager 2>/dev/null | sed -n 1,3p || true
}

case "$PHASE" in
  harden) shift; harden "$@" ;;
  build) shift; build "$@" ;;
  keys) keys ;;
  node) node ;;
  pool) pool ;;
  tunnel) shift; tunnel "$@" ;;
  lockdown) shift; lockdown "$@" ;;
  status) status ;;
  *) die "usage: sudo bash mainnet-pool.sh harden|build|keys|node|pool|tunnel|lockdown|status (see the top of this file)" ;;
esac
