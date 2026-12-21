#!/usr/bin/env bash
# Installs the seed monitor (monitor.py) on a seed server. Run as root, after
# setup.sh, with a kstd-node that has `getfinalityinfo` (0.2.5 or later):
#
#   sudo bash monitor.sh [text|discord|slack]
#
# It asks for the alert URL (typed or pasted, not shown; Enter for none). It
# isn't taken as an argument, so it never lands in shell history or `ps`:
# the URL can carry a secret token. From a script, pipe it in:
#   printf '%s\n' "$URL" | sudo bash monitor.sh discord
# Without a URL, alerts go to the system journal only:
#   journalctl -t kstd-monitor
#
# It checks every 5 minutes: blocks carrying fewer than 3 votes, the
# finality signing share (alert under 75%), and landed blocks per mining
# lane. Thresholds can be changed in /etc/keystead/monitor.env.
set -euo pipefail

FORMAT="${1:-text}"
HERE="$(cd "$(dirname "$0")" && pwd)"
ENV_FILE=/etc/keystead/monitor.env

say() { printf '\n==> %s\n' "$*"; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }

[ "$(id -u)" -eq 0 ] || die "run as root"
[ -x /usr/local/bin/kstd ] || die "no /usr/local/bin/kstd: run setup.sh first"
case "$FORMAT" in text|discord|slack) ;; *) die "format must be text, discord or slack" ;; esac
command -v python3 >/dev/null || die "python3 is needed"
if [ -t 0 ]; then
  read -r -s -p "Alert URL (Enter for none): " URL || URL=""
  echo
else
  read -r URL || true
fi
# Stored in single quotes, which both systemd and the shell read literally.
case "$URL" in *"'"*|*'\'*) die "the alert URL can't contain ' or \\" ;; esac

say "monitor script"
install -m 0755 "$HERE/monitor.py" /usr/local/bin/kstd-monitor
mkdir -p /etc/keystead /var/lib/keystead-monitor
chmod 0700 /var/lib/keystead-monitor

say "settings in $ENV_FILE"
# The settings file is root-only from the start, not chmod'ed afterwards.
umask 077
if [ ! -f "$ENV_FILE" ]; then
  {
    echo "# kstd-monitor settings. The alert URL can hold a secret token: this file"
    echo "# is readable by root only."
    printf "ALERT_URL='%s'\n" "$URL"
    printf "ALERT_FORMAT=%s\n" "$FORMAT"
    cat <<'EOF'
# Alert when more than VOTES_LOW_MAX of the last VOTES_WINDOW blocks carry
# fewer than 3 votes.
VOTES_WINDOW=30
VOTES_LOW_MAX=3
# Alert when the previous epoch's finality signing share is under this many
# basis points (7500 = 75%; two-thirds is needed to justify).
SHARE_MIN_BP=7500
# Alert when a mining lane landed fewer than LANE_MIN of the last
# LANE_WINDOW blocks.
LANE_WINDOW=100
LANE_MIN=1
EOF
  } > "$ENV_FILE"
elif [ -n "$URL" ]; then
  # Replace the two lines without passing the URL through sed (a & or | in
  # it would be mangled); the other settings stay as they are.
  {
    printf "ALERT_URL='%s'\n" "$URL"
    printf "ALERT_FORMAT=%s\n" "$FORMAT"
    grep -v -e '^ALERT_URL=' -e '^ALERT_FORMAT=' "$ENV_FILE" || true
  } > "$ENV_FILE.new"
  mv "$ENV_FILE.new" "$ENV_FILE"
fi
chmod 0600 "$ENV_FILE"
umask 022

say "systemd timer"
cat > /etc/systemd/system/kstd-monitor.service <<EOF
[Unit]
Description=Keystead seed monitor (votes, finality share, lanes)
After=kstd-node.service

[Service]
Type=oneshot
EnvironmentFile=$ENV_FILE
ExecStart=/usr/bin/python3 /usr/local/bin/kstd-monitor
EOF
cat > /etc/systemd/system/kstd-monitor.timer <<EOF
[Unit]
Description=Run the Keystead seed monitor every 5 minutes

[Timer]
OnBootSec=5min
OnUnitActiveSec=5min

[Install]
WantedBy=timers.target
EOF
systemctl daemon-reload
systemctl enable --now kstd-monitor.timer

say "first reading"
set -a; . "$ENV_FILE"; set +a
python3 /usr/local/bin/kstd-monitor --print || true
say "done: alerts in journalctl -t kstd-monitor${URL:+ and at the alert URL}"
