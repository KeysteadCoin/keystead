#!/usr/bin/env bash
# Checks that seed nodes are reachable from outside and on the same chain,
# by starting a throwaway testnet node here that connects to nothing but the
# seeds given, then asking it who it reached and at what height.
#
#   bash check-seeds.sh seed1.testnet.example.org seed2.testnet.example.org
#
# Needs kstd-node and kstd-cli on PATH (or set KSTD_BIN to their folder).
# Leaves nothing behind: the node's folder is temporary.
set -euo pipefail

[ $# -ge 1 ] || { echo "usage: bash check-seeds.sh HOST [HOST...]" >&2; exit 2; }
BIN="${KSTD_BIN:+$KSTD_BIN/}"
NETWORK=testnet
P2P_PORT=29333
RPC_PORT=29342 # not the default, so it can't clash with a node already here
DIR="$(mktemp -d)"
# shellcheck disable=SC2329 # run by the trap below
cleanup() {
  "${BIN}kstd-cli" --network "$NETWORK" --datadir "$DIR" --rpc-port "$RPC_PORT" stop >/dev/null 2>&1 || true
  sleep 1
  rm -rf "$DIR"
}
trap cleanup EXIT

connect=()
for host in "$@"; do
  ip=$(getent ahostsv4 "$host" | awk 'NR==1 {print $1}')
  if [ -z "$ip" ]; then
    echo "FAIL  $host: name does not resolve"
    continue
  fi
  echo "      $host -> $ip"
  connect+=(--connect "$ip:$P2P_PORT")
done
[ ${#connect[@]} -gt 0 ] || exit 1

"${BIN}kstd-node" --network "$NETWORK" --datadir "$DIR" --rpc-port "$RPC_PORT" \
  --no-listen --no-seeds --no-discovery "${connect[@]}" >"$DIR/node.log" 2>&1 &
sleep 15

peers=$("${BIN}kstd-cli" --network "$NETWORK" --datadir "$DIR" --rpc-port "$RPC_PORT" getpeerinfo)
echo
echo "$peers"
echo
status=0
for host in "$@"; do
  ip=$(getent ahostsv4 "$host" | awk 'NR==1 {print $1}')
  [ -n "$ip" ] || { status=1; continue; }
  if echo "$peers" | grep -q "\"$ip:$P2P_PORT\""; then
    echo "OK    $host ($ip) connected; its height and key are in the list above"
  else
    echo "FAIL  $host ($ip): no connection (firewall, node down, or wrong network)"
    status=1
  fi
done
exit $status
