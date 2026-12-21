#!/usr/bin/env bash
# Tests payout-failed.sh with real systemd and OnFailure=, the way
# mainnet-pool.sh wires it, with throwaway units and a stub in place of
# kstd-alert-post. Run as root on a systemd machine (a test VM or WSL with
# systemd), never on a pool server:
#   sudo bash tools/seed-node/test-payout-failed.sh
# Cases: a round that dies early is posted, with its last lines; a round
# whose credential is missing (it never starts) is posted; a round that
# posted its own alert isn't posted twice; with no alert URL nothing is
# posted and the alert unit still succeeds.
# The checks are quoted on purpose: check() evaluates them later.
# shellcheck disable=SC2016
set -uo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
[ "$(id -u)" -eq 0 ] || { echo "run as root"; exit 2; }
command -v systemctl >/dev/null && [ -d /run/systemd/system ] || { echo "needs systemd"; exit 2; }

T=$(mktemp -d /tmp/kstd-payout-failed-test.XXXXXX)
chmod 0755 "$T"
ID="kstdtest$$"
FAILS=0
cleanup() {
  for u in "$ID-round" "$ID-alert"; do
    systemctl stop "$u.service" >/dev/null 2>&1
    systemctl reset-failed "$u.service" >/dev/null 2>&1
    rm -f "/run/systemd/system/$u.service"
  done
  systemctl daemon-reload
  rm -rf "$T"
}
trap cleanup EXIT

install -m 0755 "$HERE/payout-failed.sh" "$T/payout-failed"
cat > "$T/post" <<EOF
#!/bin/sh
cat > "$T/posted"
EOF
chmod 0755 "$T/post"
printf 'https://example.invalid/hook-token\n' > "$T/url"
: > "$T/empty"

# $1: the round's [Service] lines; $2: the alert URL file.
setup() {
  rm -f "$T/posted" "$T/mark"
  cat > "/run/systemd/system/$ID-round.service" <<EOF
[Unit]
OnFailure=$ID-alert.service
[Service]
Type=oneshot
$1
EOF
  cat > "/run/systemd/system/$ID-alert.service" <<EOF
[Service]
Type=oneshot
Environment=NETWORK=testcase ALERT_URL_FILE=$2 ALERTED_MARK=$T/mark ALERT_POST=$T/post
ExecStart=$T/payout-failed
EOF
  systemctl daemon-reload
  systemctl reset-failed "$ID-round.service" "$ID-alert.service" >/dev/null 2>&1
}

# Runs the round, then waits for the alert unit to have run and finished.
run_round() {
  local before after
  before=$(systemctl show -p InvocationID --value "$ID-alert.service")
  systemctl start "$ID-round.service" >/dev/null 2>&1
  for _ in $(seq 100); do
    after=$(systemctl show -p InvocationID --value "$ID-alert.service")
    if [ -n "$after" ] && [ "$after" != "$before" ]; then
      case "$(systemctl show -p ActiveState --value "$ID-alert.service")" in
        active|activating|reloading) ;;
        *) return 0 ;;
      esac
    fi
    sleep 0.1
  done
  echo "  the alert unit never ran"
  return 1
}

check() {
  if eval "$2"; then echo "ok   $1"; else echo "FAIL $1"; FAILS=$((FAILS + 1)); fi
}

echo "1. a round that dies early"
setup "ExecStart=/bin/sh -c 'echo reconciling; echo the node did not answer >&2; exit 3'" "$T/url"
run_round
check "posted" '[ -s "$T/posted" ]'
check "to the URL on the first line" '[ "$(head -n 1 "$T/posted")" = "https://example.invalid/hook-token" ]'
check "says it failed, with its exit status" 'grep -q "FAILED" "$T/posted" && grep -q "exited 3" "$T/posted"'
check "with its last lines" 'grep -q "the node did not answer" "$T/posted"'
check "and the network" 'grep -q "^\[kstd-payout testcase\]" <(tail -n +2 "$T/posted")'

echo "2. a round whose credential is missing (it never starts)"
setup "LoadCredential=payout-key:$T/no-such-file
ExecStart=/bin/true" "$T/url"
run_round
check "posted" 'grep -q "FAILED" "$T/posted"'
check "naming why" 'grep -q "243" "$T/posted"'

echo "3. a round that posted its own alert"
setup "ExecStart=/bin/sh -c 'printf %%s \"\$\$INVOCATION_ID\" > $T/mark; echo PAYOUT STOPPED: test; exit 1'" "$T/url"
run_round
check "not posted again" '[ ! -e "$T/posted" ]'
check "the alert unit succeeded" '[ "$(systemctl show -p Result --value "$ID-alert.service")" = success ]'

echo "4. a stale mark from an earlier round"
setup "ExecStart=/bin/sh -c 'exit 1'" "$T/url"
printf 'an-earlier-invocation' > "$T/mark"
run_round
check "still posted" 'grep -q "FAILED" "$T/posted"'

echo "5. no alert URL"
setup "ExecStart=/bin/sh -c 'exit 1'" "$T/empty"
run_round
check "nothing posted" '[ ! -e "$T/posted" ]'
check "the alert unit succeeded" '[ "$(systemctl show -p Result --value "$ID-alert.service")" = success ]'

if [ "$FAILS" -eq 0 ]; then echo "all passed"; else echo "$FAILS failed"; exit 1; fi
