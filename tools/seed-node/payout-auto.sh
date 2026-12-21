#!/usr/bin/env bash
# The pool's automatic payouts, KSTD and then LTC, run by kstd-payout.timer:
# every 3 hours on testnet (ADR 0099's schedule, shortened by the owner
# 2026-11-19), every hour on mainnet (ADR 0105's addendum of 2026-12-16;
# mainnet-pool.sh sets NETWORK=mainnet and PARENTS empty, and its key is
# encrypted, its password the unit's `payout-key` credential). One round:
#   1. a batch sent last round and now in a block is recorded paid;
#      one still waiting ends the round (the next one records it);
#   2. a plan of everyone owed at least the threshold, paid in one batch;
#   3. if the batch needs more than 500 coins, the plan is released and the
#      smallest coins merged instead: the next round pays;
#   4. a batch that would send more than the daily limit in 24 hours
#      (kstd-pool pay, default 5,500 KSTD) is released and paid once there
#      is room. Past 80% of it, and on a refusal, an "ALERT:" line is
#      logged: `journalctl -u kstd-payout | grep ALERT`.
# Then the same for each coin in PARENTS (default ltc) with `kpool parent`:
# a batch is recorded paid at 6 confirmations, the funds' 1% goes to that
# coin's fund address in pool.conf (LTC_FUND_ADDRESS, as both dev and LP;
# the mainnet fund addresses are still open), and a merge's fee is charged to the miners as on KSTD.
# KSTD and each parent coin are separate: one stopping doesn't stop the
# others, but any stop fails the round.
# Ledger commands refuse while the pool runs, so it is stopped for the
# round (seconds) and always started again. Anything unexpected stops the
# round with a failure in `journalctl -u kstd-payout` for a person to look
# at (crates/pool/README.md); nothing is retried blindly.
set -uo pipefail

NETWORK=${NETWORK:-testnet}
L=${LEDGER:-/var/lib/keystead-pool/pool-ledger.json}
K=${KEY:-/var/lib/keystead-pool/keys/payout.secret}
C=${COOKIE:-/var/lib/keystead/$NETWORK/.cookie}
N=(--network "$NETWORK" --ledger "$L")
# Mainnet (mainnet-pool.sh): the encrypted key's password and the node's
# RPC cookie come as the unit's credentials. The password is kept in this
# shell only and handed, as environment (never argv), to the commands that
# sign (`keyed`), so no other command, and no other account, ever holds it
# (review of the mainnet pool script, M2). The cookie is copied for the
# payout account into the unit's runtime folder, removed when it ends.
KP=""
ALERT_TO=""
if [ -n "${CREDENTIALS_DIRECTORY:-}" ]; then
  [ -r "$CREDENTIALS_DIRECTORY/payout-key" ] && KP=$(cat "$CREDENTIALS_DIRECTORY/payout-key")
  # Where alerts go (mainnet-pool.sh); kept in this shell, as the password.
  [ -r "$CREDENTIALS_DIRECTORY/alert-url" ] && ALERT_TO=$(cat "$CREDENTIALS_DIRECTORY/alert-url")
  if [ -r "$CREDENTIALS_DIRECTORY/node-cookie" ] && [ -n "${RUNTIME_DIRECTORY:-}" ]; then
    install -m 0400 -o "${PAY_USER:-kpayout}" -g "${PAY_USER:-kpayout}" \
      "$CREDENTIALS_DIRECTORY/node-cookie" "$RUNTIME_DIRECTORY/node-cookie"
    C="$RUNTIME_DIRECTORY/node-cookie"
  fi
fi
keyed() {
  if [ -n "$KP" ]; then KSTD_PAYOUT_KEY_PASSWORD="$KP" "$@"; else "$@"; fi
}

exec 9>/run/kstd-payout.lock
flock -n 9 || { echo "another payout round is running"; exit 0; }

ERR=$(mktemp)
ROUND=$(mktemp)
# The alert is posted once the pool is running again (re-review, L-1).
trap 'rm -f "$ERR"; systemctl start kstd-pool; echo "pool: $(systemctl is-active kstd-pool)"; notify; rm -f "$ROUND"' EXIT
systemctl stop kstd-pool

# The round's ALERT and PAYOUT STOPPED lines, posted to the alert webhook
# when there is one (review of the daily cap, M2) by kstd-alert-post
# (mainnet-pool.sh installs it). The URL reaches it through its standard
# input, never its arguments or environment.
# shellcheck disable=SC2329 # run from the EXIT trap
notify() {
  local lines
  [ -n "$ALERT_TO" ] && [ -s "${ROUND:-}" ] || return 0
  lines=$(grep -m 20 -E 'ALERT|PAYOUT STOPPED' "$ROUND" || true)
  [ -n "$lines" ] || return 0
  if printf '%s\n%s' "$ALERT_TO" "[kstd-payout $NETWORK] $lines" | /usr/local/bin/kstd-alert-post; then
    # This run's alert is out: kstd-payout-failed (OnFailure=) doesn't post
    # the same failure again (payout-failed.sh).
    [ -z "${INVOCATION_ID:-}" ] || printf '%s' "$INVOCATION_ID" > /run/kstd-payout.alerted
  else
    echo "the alert couldn't be posted (it is in this log)"
  fi
}

json_field() { python3 -c "import json,sys; print(json.load(sys.stdin)$1)"; }

kstd_round() {
  # 1. Last round's batch.
  state=$(keyed kpool reconcile "${N[@]}" --key "$K" --cookie "$C" 2>&1)
  rc=$?
  echo "$state"
  sent=$(printf '%s' "$state" | sed -n '/^{/,/^}/p' | json_field '["sent_not_recorded"]' 2>/dev/null \
    | tr -d '[] ' | tr ',' ' ')
  for id in $sent; do
    if out=$(kpool paid "${N[@]}" --plan "$id" --cookie "$C" 2>&1); then
      echo "$out"
    elif printf '%s' "$out" | grep -q "still waiting to be mined"; then
      echo "plan $id is still waiting to be mined: next round"
      return 0
    else
      echo "plan $id: $out"
      echo "PAYOUT STOPPED: plan $id needs a person (kpool unsend or paid, crates/pool/README.md)"
      return 1
    fi
  done
  if [ -z "$sent" ] && [ $rc -ne 0 ]; then
    echo "PAYOUT STOPPED: the reconciliation failed"
    return 1
  fi

  # 2. This round's plan.
  out=$(kpool plan "${N[@]}" 2>"$ERR")
  if [ $? -ne 0 ]; then
    out="$out$(cat "$ERR")"
    if printf '%s' "$out" | grep -q "nothing is owed"; then
      echo "nobody is owed the threshold yet"
      return 0
    fi
    echo "$out"; echo "PAYOUT STOPPED: planning failed"; return 1
  fi
  echo "$out"
  id=$(printf '%s' "$out" | json_field '["plan"]') || { echo "PAYOUT STOPPED: no plan number"; return 1; }

  if out=$(keyed kpool pay "${N[@]}" --plan "$id" --key "$K" --cookie "$C" 2>&1); then
    echo "$out"
    keyed kpool reconcile "${N[@]}" --key "$K" --cookie "$C"
    return 0
  fi
  echo "$out"

  # A batch recorded as sent can't be released: the node may have it.
  if ! kpool release "${N[@]}" --plan "$id"; then
    echo "PAYOUT STOPPED: plan $id couldn't be released (sent?); crates/pool/README.md"
    return 1
  fi

  # The daily limit (kstd-pool pay prints the ALERT line above): paid once
  # the last day's sends make room, unless the plan alone is over it.
  if printf '%s' "$out" | grep -q "daily limit reached"; then
    if printf '%s' "$out" | grep -q "needs a person"; then
      echo "PAYOUT STOPPED: plan $id alone is over the daily limit (released, owed again)"
      return 1
    fi
    echo "plan $id released: next round"
    return 0
  fi

  # Last round's merge not mined yet: the next round pays.
  if printf '%s' "$out" | grep -q "still waiting to be mined"; then
    echo "plan $id released: next round"
    return 0
  fi

  # 3. Too many small coins: merge them (the miners pay its fee, recorded
  #    so it is never charged twice); the next round pays.
  if printf '%s' "$out" | grep -q "at most 500 coins"; then
    if out=$(keyed kpool consolidate "${N[@]}" --key "$K" --cookie "$C" 2>&1); then
      echo "$out"
      return 0
    fi
    echo "$out"
    if printf '%s' "$out" | grep -q "still waiting to be mined"; then
      return 0
    fi
    echo "PAYOUT STOPPED: merging the coins failed"
    return 1
  fi
  echo "PAYOUT STOPPED: paying plan $id failed (released, owed again)"
  return 1
}

# One parent coin's round, as KSTD's above (crates/pool/README.md).
parent_round() {
  local coin=$1 port cookie key fund
  case $coin in
    ltc) port=19332; cookie=/var/lib/litecoin/testnet4/.cookie ;;
    btc) port=48332; cookie=/var/lib/bitcoin/testnet4/.cookie ;;
    *) echo "PAYOUT STOPPED: unknown parent coin $coin"; return 1 ;;
  esac
  key=/var/lib/keystead-pool/keys/$coin-payout.secret
  fund=$(sed -n "s/^${coin^^}_FUND_ADDRESS=//p" /etc/keystead/pool.conf | tr -d '"' | tail -1)
  local P=(--coin "$coin" "${N[@]}") R=(--parent-rpc "http://127.0.0.1:$port/" --parent-cookie "$cookie")
  local F=()
  [ -n "$fund" ] && F=(--dev-address "$fund" --lp-address "$fund")
  local out id

  # 1. Last round's batch: paid at 6 confirmations.
  for id in $(python3 - "${L%.json}.parents.json" "$coin" <<'PY'
import json, sys
try:
    d = json.load(open(sys.argv[1]))
except FileNotFoundError:
    sys.exit(0)
for p in d.get("plans", {}).values():
    if p["coin"].lower() == sys.argv[2] and (p.get("sent") or p.get("conflicts")):
        print(p["id"])
PY
); do
    if out=$(kpool parent paid "${P[@]}" --plan "$id" "${R[@]}" 2>&1); then
      echo "$out"
    elif printf '%s' "$out" | grep -qE "still waiting to be mined|confirmations needed"; then
      echo "$coin plan $id: $out (next round)"
      return 0
    else
      echo "$coin plan $id: $out"
      echo "PAYOUT STOPPED: $coin plan $id needs a person (kpool parent unsend or paid, crates/pool/README.md)"
      return 1
    fi
  done
  # (`parent pay` checks the address against the ledger itself: each scan
  # of the coin set takes a while, and the pool is stopped meanwhile.)

  # 2. This round's plan.
  # Only stdout is parsed: a stray line on stderr must not hide the number
  # of a plan already reserved.
  if ! out=$(kpool parent plan "${P[@]}" "${F[@]}" 2>"$ERR"); then
    out="$out$(cat "$ERR")"
    if printf '%s' "$out" | grep -q "nothing is owed"; then
      echo "$coin: nobody is owed the threshold yet"
      return 0
    fi
    echo "$out"; echo "PAYOUT STOPPED: $coin planning failed"; return 1
  fi
  echo "$out"
  id=$(printf '%s' "$out" | json_field '["id"]') || { echo "PAYOUT STOPPED: no $coin plan number"; return 1; }
  if out=$(kpool parent pay "${P[@]}" --plan "$id" --key "$key" "${R[@]}" 2>&1); then
    echo "$out"
    return 0
  fi
  echo "$out"
  if ! kpool parent release "${P[@]}" --plan "$id"; then
    echo "PAYOUT STOPPED: $coin plan $id couldn't be released (sent?); crates/pool/README.md"
    return 1
  fi
  if printf '%s' "$out" | grep -q "still waiting to be mined"; then
    echo "$coin plan $id released: next round"
    return 0
  fi
  # 3. Too many small coins: merge them; the next round pays.
  if printf '%s' "$out" | grep -q "at most 500 coins"; then
    if out=$(kpool parent merge "${P[@]}" --key "$key" "${R[@]}" 2>&1); then
      echo "$out"
      return 0
    fi
    echo "$out"
    printf '%s' "$out" | grep -q "still waiting to be mined" && return 0
    echo "PAYOUT STOPPED: merging the $coin coins failed"
    return 1
  fi
  echo "PAYOUT STOPPED: paying $coin plan $id failed (released, owed again)"
  return 1
}

rounds() {
  local status=0
  kstd_round || status=1
  for coin in ${PARENTS-ltc}; do
    echo "--- $coin"
    parent_round "$coin" || status=1
  done
  return $status
}

# Logged as it goes, and kept for the alert (posted on exit).
rounds 2>&1 | tee "$ROUND"
exit "${PIPESTATUS[0]}"
