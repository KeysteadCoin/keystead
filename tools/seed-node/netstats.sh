#!/usr/bin/env bash
# Turns a seed server into one that counts nodes for the network page
# (docs/design/network-stats.md). Run as root on each seed, after setup.sh,
# with a kstd-node that has `--stats-dir` (0.2.4 or later):
#
#   sudo bash netstats.sh "<the API host's ssh public key>" <founder IP>...
#
# The founder IPs are the project's own servers' public addresses (the
# seeds, the pool server): their nodes are counted apart as founder-run and
# never put on the map.
#
# ---- FOUNDER LIST (testnet, owner 2026-12-15: the servers' own addresses,
# read from each server's interface) -------------------------------------
# Give every one of them, IPv4 and IPv6 (ADR 0121), on every seed, or the
# missing ones are counted as community nodes:
#
#   seed1        IPv4 162.35.175.139   IPv6 2604:a00:50:235:1e::1
#   seed2        IPv4 162.35.171.77    IPv6 2604:a00:101:1c:35::1
#   pool server  IPv4 162.35.47.84     IPv6 2604:a00:3:22:216:3eff:fe3a:b416
#
# The pool server's IPv6 is autoconfigured from its network card (SLAAC):
# check it again if the provider moves the server.
#
#   sudo bash netstats.sh "<the API host's ssh public key>" \
#     162.35.175.139 2604:a00:50:235:1e::1 162.35.171.77 2604:a00:101:1c:35::1 \
#     162.35.47.84 2604:a00:3:22:216:3eff:fe3a:b416
# ----------------------------------------------------------------------
#
# It:
#   - downloads DB-IP Lite's country file (CC BY 4.0, no account) now and
#     on the 3rd of every month, to /var/lib/keystead/dbip-country-lite.mmdb,
#     restarting the node to pick it up;
#   - adds `--stats-dir /var/lib/keystead-netstats --country-file ...
#     --no-address-logs` to the node's unit: one file of HyperLogLog
#     sketches per UTC day (no addresses, no IDs), today's and yesterday's
#     only, and no peer addresses in the node's log;
#   - keeps the system journal for 7 days at most;
#   - lets the API host fetch yesterday's file, and only that: a
#     `kstd-netstats` user whose one ssh key can run nothing but
#     /usr/local/bin/kstd-netstats-yesterday.
set -euo pipefail

API_KEY="${1:-}"
shift || true
FOUNDER_FILE=/etc/keystead/founder-nodes
HOME_DIR=/var/lib/keystead
STATS_DIR=/var/lib/keystead-netstats
DBIP="$HOME_DIR/dbip-country-lite.mmdb"
UNIT=/etc/systemd/system/kstd-node.service
SVC_USER=keystead

say() { printf '\n==> %s\n' "$*"; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }

[ "$(id -u)" -eq 0 ] || die "run as root"
[ -f "$UNIT" ] || die "no $UNIT: run setup.sh first"
case "$API_KEY" in
  ssh-ed25519\ *) ;;
  *) die 'usage: sudo bash netstats.sh "ssh-ed25519 AAAA... (the API host key)" <founder IP>...' ;;
esac
[ "$#" -ge 1 ] || die "give the project's own servers' public IPs after the key"
install -d -m 0755 /etc/keystead
: >"$FOUNDER_FILE.new"
for ip in "$@"; do
  [[ "$ip" =~ ^[0-9a-fA-F.:]{3,45}$ ]] || die "not an IP address: $ip"
  printf '%s\n' "$ip" >>"$FOUNDER_FILE.new"
done
mv "$FOUNDER_FILE.new" "$FOUNDER_FILE"
/usr/local/bin/kstd-node --help | grep -q -- '--stats-dir' || die "this kstd-node can't count (0.2.4 or later)"

say "DB-IP Lite country file, monthly"
cat >/usr/local/bin/kstd-dbip-update <<'EOF'
#!/usr/bin/env bash
# The month's DB-IP Lite country file (https://db-ip.com, CC BY 4.0),
# checked by the node's own reader before it replaces the old one.
set -euo pipefail
OUT=/var/lib/keystead/dbip-country-lite.mmdb
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
for month in "$(date -u +%Y-%m)" "$(date -u -d '-1 month' +%Y-%m)"; do
  if curl -fsS --max-time 300 -o "$TMP/db.mmdb.gz" \
      "https://download.db-ip.com/free/dbip-country-lite-$month.mmdb.gz"; then
    gunzip -f "$TMP/db.mmdb.gz"
    break
  fi
done
[ -s "$TMP/db.mmdb" ] || { echo "no DB-IP file this month" >&2; exit 1; }
# Too small to be the country file: keep the old one.
[ "$(stat -c %s "$TMP/db.mmdb")" -gt 1000000 ] || { echo "DB-IP file too small" >&2; exit 1; }
install -m 0644 "$TMP/db.mmdb" "$OUT.new"
mv "$OUT.new" "$OUT"
systemctl try-restart kstd-node.service
EOF
chmod 0755 /usr/local/bin/kstd-dbip-update
cat >/etc/systemd/system/kstd-dbip-update.service <<'EOF'
[Unit]
Description=Keystead: DB-IP Lite country file for the network count
[Service]
Type=oneshot
ExecStart=/usr/local/bin/kstd-dbip-update
EOF
cat >/etc/systemd/system/kstd-dbip-update.timer <<'EOF'
[Unit]
Description=Keystead: DB-IP Lite country file, monthly
[Timer]
OnCalendar=*-*-03 04:30:00 UTC
RandomizedDelaySec=1h
Persistent=true
[Install]
WantedBy=timers.target
EOF
[ -s "$DBIP" ] || /usr/local/bin/kstd-dbip-update || die "couldn't fetch DB-IP Lite"

say "the node counts, and logs no peer addresses"
# Outside the node's own folder: the fetching user reads these files and
# nothing of the node's. Setgid, so each day's file keeps the group.
id kstd-netstats >/dev/null 2>&1 || useradd --system --create-home --home-dir /var/lib/kstd-netstats --shell /bin/sh kstd-netstats
install -d -o "$SVC_USER" -g kstd-netstats -m 2750 "$STATS_DIR"
# The flags go at the end of a one-line ExecStart (review L4): a unit
# edited by hand with a continued line (a trailing backslash), or more
# than one ExecStart, is left alone and reported. A drop-in that sets its
# own ExecStart (the seeds' validator.conf) replaces the unit's, so it gets
# the flags too; the command systemd will run is checked below.
FLAGS="--stats-dir $STATS_DIR --country-file $DBIP --founder-addrs $FOUNDER_FILE --no-address-logs"
for f in "$UNIT" "$UNIT.d"/*.conf; do
  [ -f "$f" ] || continue
  n=$(grep -c '^ExecStart=/usr/local/bin/kstd-node ' "$f" || true)
  [ "$n" -eq 0 ] && continue
  if [ "$n" -ne 1 ] || grep -q '^ExecStart=/usr/local/bin/kstd-node .*\\$' "$f"; then
    die "$f's ExecStart isn't one plain line: add the flags by hand"
  fi
  if ! grep -q -- '--stats-dir' "$f"; then
    cp "$f" "/root/$(basename "$f").bak-pre-netstats"
    sed -i "s#^\(ExecStart=/usr/local/bin/kstd-node .*\)\$#\1 $FLAGS#" "$f"
  fi
  grep -q -- "--stats-dir $STATS_DIR" "$f" || die "couldn't add the flags to $f"
done
# The unit is ProtectSystem=strict: the counts' folder must be writable.
if ! grep -q "^ReadWritePaths=.*$STATS_DIR" "$UNIT"; then
  sed -i "s#^\(ReadWritePaths=.*\)\$#\1 $STATS_DIR#" "$UNIT"
fi
grep -q "^ReadWritePaths=.*$STATS_DIR" "$UNIT" || die "couldn't make $STATS_DIR writable in $UNIT"

say "journal kept 7 days at most"
install -d /etc/systemd/journald.conf.d
cat >/etc/systemd/journald.conf.d/keystead-retention.conf <<'EOF'
# The network count keeps no addresses; neither should old logs.
[Journal]
MaxRetentionSec=7day
EOF
systemctl restart systemd-journald

say "the API host may fetch yesterday's file, and nothing else"
cat >/usr/local/bin/kstd-netstats-yesterday <<EOF
#!/bin/sh
# Prints yesterday's (UTC) node-count file: HyperLogLog sketches only.
day=\$(( \$(date -u +%s) / 86400 - 1 ))
exec cat "$STATS_DIR/day-\$day.counts"
EOF
chmod 0755 /usr/local/bin/kstd-netstats-yesterday
install -d -o kstd-netstats -m 0700 /var/lib/kstd-netstats/.ssh
printf 'restrict,command="/usr/local/bin/kstd-netstats-yesterday" %s\n' "$API_KEY" \
  >/var/lib/kstd-netstats/.ssh/authorized_keys
chown kstd-netstats /var/lib/kstd-netstats/.ssh/authorized_keys
chmod 0600 /var/lib/kstd-netstats/.ssh/authorized_keys

systemctl daemon-reload
systemctl show -p ExecStart kstd-node.service | grep -q -- "--stats-dir $STATS_DIR" \
  || die "systemd's command for kstd-node has no --stats-dir: look for another ExecStart"
systemctl enable --now kstd-dbip-update.timer
systemctl restart kstd-node.service
say "done: counting into $STATS_DIR (check: journalctl -u kstd-node | grep 'counting node notes')"
