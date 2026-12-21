#!/usr/bin/env bash
# On the API host: fetches each seed server's node-count file for the last
# complete UTC day, for /v1/network (docs/design/network-stats.md). Run as
# root, after kstd-public-api is installed:
#
#   sudo bash netstats-pull.sh seed1=162.35.175.139 seed2=162.35.171.77
#
# It:
#   - makes a `kstd-netpull` user with its own ssh key (printed at the end:
#     give it to tools/seed-node/netstats.sh on each seed, which lets that
#     key fetch yesterday's file and nothing else);
#   - fetches every hour at :20 (yesterday's file is final soon after
#     midnight UTC; fetching again changes nothing), into
#     /var/lib/kstd-netstats-pull/<seed>/day-<n>.counts, three days kept;
#   - adds `--stats-from /var/lib/kstd-netstats-pull` to kstd-public-api.
# The files hold HyperLogLog sketches only: no addresses, no IDs. The API
# checks every byte of them before use.
set -euo pipefail

PULL_DIR=/var/lib/kstd-netstats-pull
HOME_DIR=/var/lib/kstd-netpull
KEY="$HOME_DIR/.ssh/id_ed25519"
API_UNIT=/etc/systemd/system/kstd-public-api.service
SEEDS_FILE=/etc/keystead/netstats-seeds

say() { printf '\n==> %s\n' "$*"; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }

[ "$(id -u)" -eq 0 ] || die "run as root"
[ "$#" -ge 1 ] || die "usage: sudo bash netstats-pull.sh name=host [name=host ...]"
[ -f "$API_UNIT" ] || die "no $API_UNIT: install kstd-public-api first"

say "seeds"
install -d -m 0755 /etc/keystead
: >"$SEEDS_FILE.new"
for pair in "$@"; do
  name=${pair%%=*}
  host=${pair#*=}
  [[ "$name" =~ ^[a-z0-9-]{1,32}$ ]] || die "seed name: $name"
  [[ "$host" =~ ^[A-Za-z0-9.:-]{1,253}$ ]] || die "seed host: $host"
  printf '%s %s\n' "$name" "$host" >>"$SEEDS_FILE.new"
done
mv "$SEEDS_FILE.new" "$SEEDS_FILE"

say "the fetching user and its key"
id kstd-netpull >/dev/null 2>&1 || useradd --system --create-home --home-dir "$HOME_DIR" --shell /usr/sbin/nologin kstd-netpull
install -d -o kstd-netpull -m 0700 "$HOME_DIR/.ssh"
[ -f "$KEY" ] || sudo -u kstd-netpull ssh-keygen -q -t ed25519 -N '' -C kstd-netpull -f "$KEY"
install -d -o kstd-netpull -g kstd-netpull -m 0755 "$PULL_DIR"

cat >/usr/local/bin/kstd-netstats-pull <<'EOF'
#!/usr/bin/env bash
# Fetches yesterday's (UTC) node-count file from each seed in
# /etc/keystead/netstats-seeds. A seed that fails is skipped; the API reads
# whatever seeds' files are there.
set -uo pipefail
PULL_DIR=/var/lib/kstd-netstats-pull
day=$(( $(date -u +%s) / 86400 - 1 ))
while read -r name host; do
  [ -n "$name" ] || continue
  mkdir -p "$PULL_DIR/$name"
  tmp=$(mktemp "$PULL_DIR/$name/.fetch.XXXXXX")
  # Capped before it reaches the disk (review L4): one byte over 4 MiB is
  # enough to refuse the file, so a seed can't fill this host.
  ssh -i ~/.ssh/id_ed25519 -o BatchMode=yes -o ConnectTimeout=20 \
      -o StrictHostKeyChecking=accept-new "kstd-netstats@$host" 2>/dev/null \
    | head -c 4194305 >"$tmp"
  if [ "${PIPESTATUS[0]}" -eq 0 ] && [ -s "$tmp" ] && [ "$(stat -c %s "$tmp")" -le 4194304 ]; then
    chmod 0644 "$tmp"
    mv "$tmp" "$PULL_DIR/$name/day-$day.counts"
  else
    rm -f "$tmp"
    echo "kstd-netstats-pull: nothing from $name for day $day" >&2
  fi
  # Three days kept.
  find "$PULL_DIR/$name" -name 'day-*.counts' -mtime +3 -delete
done </etc/keystead/netstats-seeds
EOF
chmod 0755 /usr/local/bin/kstd-netstats-pull

cat >/etc/systemd/system/kstd-netstats-pull.service <<'EOF'
[Unit]
Description=Keystead: fetch the seeds' node counts for /v1/network
After=network-online.target
[Service]
Type=oneshot
User=kstd-netpull
ExecStart=/usr/local/bin/kstd-netstats-pull
NoNewPrivileges=yes
ProtectSystem=strict
ReadWritePaths=/var/lib/kstd-netstats-pull /var/lib/kstd-netpull
PrivateTmp=yes
EOF
cat >/etc/systemd/system/kstd-netstats-pull.timer <<'EOF'
[Unit]
Description=Keystead: fetch the seeds' node counts, hourly
[Timer]
OnCalendar=*-*-* *:20:00 UTC
Persistent=true
[Install]
WantedBy=timers.target
EOF

say "kstd-public-api serves /v1/network from them"
if ! grep -q -- '--stats-from' "$API_UNIT"; then
  cp "$API_UNIT" "$API_UNIT.bak-pre-netstats"
  sed -i "s#^\(    --pools .*\)\$#\1 --stats-from $PULL_DIR#" "$API_UNIT"
fi
grep -q -- "--stats-from $PULL_DIR" "$API_UNIT" || die "couldn't add --stats-from to $API_UNIT"

systemctl daemon-reload
systemctl enable --now kstd-netstats-pull.timer
systemctl restart kstd-public-api.service
say "done. Give each seed this key (sudo bash netstats.sh \"<key>\"):"
cat "$KEY.pub"
