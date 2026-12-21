#!/usr/bin/env bash
# Run by kstd-payout-failed.service, the OnFailure= unit of
# kstd-payout.service (mainnet-pool.sh, owner 2026-12-20): a payout round
# that fails without posting its own alert is posted to the same webhook,
# so it is never silent. That covers a credential missing (the unit fails
# before the script runs), the script dying early, a timeout or a kill.
# A round that stops with a PAYOUT STOPPED line has already posted it, and
# marked its invocation in $MARK: it isn't posted twice.
#
# Runs as root: the alert URL is root's alone. systemd gives the failed
# unit's details as MONITOR_* (systemd 251 and later).
# Tested by tools/seed-node/test-payout-failed.sh.
set -uo pipefail

UNIT=${MONITOR_UNIT:-kstd-payout.service}
URL_FILE=${ALERT_URL_FILE:-/etc/keystead/credentials/alert-url}
MARK=${ALERTED_MARK:-/run/kstd-payout.alerted}
POST=${ALERT_POST:-/usr/local/bin/kstd-alert-post}
NETWORK=${NETWORK:-mainnet}

inv=${MONITOR_INVOCATION_ID:-$(systemctl show -p InvocationID --value "$UNIT" 2>/dev/null)}
result=${MONITOR_SERVICE_RESULT:-$(systemctl show -p Result --value "$UNIT" 2>/dev/null)}
code=${MONITOR_EXIT_CODE:-}
status=${MONITOR_EXIT_STATUS:-$(systemctl show -p ExecMainStatus --value "$UNIT" 2>/dev/null)}

if [ -n "$inv" ] && [ -r "$MARK" ] && [ "$(cat "$MARK")" = "$inv" ]; then
  echo "$UNIT failed after posting its own alert: not posted again"
  exit 0
fi

lines=""
if [ -n "$inv" ]; then
  lines=$(journalctl --no-pager -o cat "_SYSTEMD_INVOCATION_ID=$inv" 2>/dev/null | tail -n 12 | tail -c 1000)
fi
msg="ALERT: the payout round FAILED and posted no alert of its own ($UNIT: ${result:-?}, ${code:-exit} ${status:-?}). Nobody may have been paid this hour; look at journalctl -u $UNIT."
[ -z "$lines" ] || msg="$msg Last lines:
$lines"
echo "$msg"

if [ ! -s "$URL_FILE" ]; then
  echo "no alert URL: this log only"
  exit 0
fi
{ head -n 1 "$URL_FILE"; echo; printf '[kstd-payout %s] %s' "$NETWORK" "$msg"; } | "$POST" \
  || { echo "the alert couldn't be posted"; exit 1; }
echo "alert posted"
