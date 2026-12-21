#!/bin/bash
# A regtest network of real binaries from two releases, across a header
# format switch: the check that the in-process mixed-version tests
# (node/tests/mixed_version.rs) can't make, since those run today's code
# in a test-only protocol-29 mode. Written for ADR 0114 (0.1.5, protocol
# 29, against 0.1.6, protocol 30); kept for the next switch.
#
#   bash tools/ci/mixed-release-regtest.sh OLD_BIN_DIR NEW_BIN_DIR [WORK_DIR]
#
# Each BIN_DIR holds that release's kstd-node and kstd-cli (.exe on
# Windows); NEW_BIN_DIR also kstd-keytool. Everything runs on 127.0.0.1
# with its own data folders under WORK_DIR (a fresh temporary folder by
# default), no seeds and no discovery. Exits non-zero at the first check
# that fails, printing what each node saw.
set -u
OLD=${1:?old release bin dir}
NEW=${2:?new release bin dir}
WORK=${3:-$(mktemp -d)}
H=30 # the first format-5 height, for the new nodes
EXE=""
[ -e "$NEW/kstd-node.exe" ] && EXE=".exe"
mkdir -p "$WORK"
echo "work dir: $WORK; switch at $H"

PIDS=()
cleanup() {
  for p in "${PIDS[@]}"; do kill "$p" 2>/dev/null; done
  wait 2>/dev/null
}
trap cleanup EXIT

# name -> "bin p2p rpc"
declare -A BIN P2P RPC
start() { # name old|new p2p rpc [connect...]
  local name=$1 kind=$2 p2p=$3 rpc=$4
  shift 4
  local dir="$OLD" extra=()
  if [ "$kind" = new ]; then
    dir="$NEW"
    extra=(--regtest-id-switch-height "$H")
  fi
  BIN[$name]=$dir P2P[$name]=$p2p RPC[$name]=$rpc
  local connects=()
  for c in "$@"; do connects+=(--connect "127.0.0.1:${P2P[$c]}"); done
  "$dir/kstd-node$EXE" --network regtest --datadir "$WORK/$name" \
    --listen "127.0.0.1:$p2p" --rpc-port "$rpc" \
    --no-seeds --no-discovery --no-advertise --no-upnp \
    "${extra[@]}" "${connects[@]}" > "$WORK/$name.log" 2>&1 &
  PIDS+=($!)
  for _ in $(seq 100); do
    cli "$name" getblockcount > /dev/null 2>&1 && return 0
    sleep 0.2
  done
  echo "FAIL: $name didn't start"; tail -20 "$WORK/$name.log"; exit 1
}
cli() { # name method [params...]
  local name=$1
  shift
  "${BIN[$name]}/kstd-cli$EXE" --network regtest --datadir "$WORK/$name" \
    --rpc-port "${RPC[$name]}" "$@"
}
height() { cli "$1" getblockcount | tr -d '\r '; }
tip() { cli "$1" getbestblockhash | tr -d '\r" '; }
mine() { cli "$1" generatetoaddress "$2" "$ADDR" > /dev/null || fail "$1 couldn't mine"; }
fail() {
  echo "FAIL: $*"
  for n in "${!BIN[@]}"; do
    echo "--- $n: height $(height "$n" 2>/dev/null) tip $(tip "$n" 2>/dev/null)"
    tail -8 "$WORK/$n.log"
  done
  exit 1
}
wait_until() { # what, then a command that succeeds when it holds
  local what=$1
  shift
  for _ in $(seq 150); do
    "$@" && return 0
    sleep 0.2
  done
  fail "timed out: $what"
}
same_tip() { # name...
  local t
  t=$(tip "$1")
  for n in "$@"; do [ "$(tip "$n")" = "$t" ] || return 1; done
}
at() { [ "$(height "$1")" = "$2" ]; }
# Peers of `name` speaking protocol 29: what 0.1.5 can't report, so asked
# of new nodes only.
old_peers() { cli "$1" getpeerinfo | tr -d ' \r\n' | grep -o '"protocol":29' | wc -l; }
no_old_peers() { [ "$(old_peers "$1")" -eq 0 ]; }
peer_count() { cli "$1" getpeerinfo | grep -c '"address"'; }
has_peers() { [ "$(peer_count "$1")" -ge "$2" ]; }
ok() { echo "ok: $*"; }

ADDR=$("$NEW/kstd-keytool$EXE" new-key --network regtest --out "$WORK/miner.secret" \
  | sed -n 's/^address: *//p' | tr -d '\r')
[ -n "$ADDR" ] || fail "no mining address"

# o1, o2: 0.1.5. n1, n2: 0.1.6. Every pair connected.
start o1 old 41001 42001
start n1 new 41002 42002 o1
start n2 new 41003 42003 o1 n1
start o2 old 41004 42004 n1 n2
wait_until "n1 to have its peers" has_peers n1 3

# 1. Below the switch: blocks from either release reach every node.
mine o1 10
wait_until "everyone at o1's 10" same_tip o1 n1 n2 o2
at n1 10 || fail "n1 not at 10"
ok "0.1.5's blocks reach 0.1.6 nodes"
mine n1 10
wait_until "everyone at n1's 20" same_tip n1 o1 n2 o2
at o1 20 || fail "o1 not at 20"
ok "0.1.6's blocks reach 0.1.5 nodes"
[ "$(old_peers n1)" -ge 2 ] || fail "n1 doesn't see its 0.1.5 peers as protocol 29"
ok "0.1.6 sees 0.1.5 peers as protocol 29"

# 2. Fresh nodes sync 20 blocks from the other release only: a 0.1.5 node
# from 0.1.6 (served the old bare headers), a 0.1.6 one from 0.1.5 (read).
start o3 old 41005 42005 n1
start n3 new 41006 42006 o1
wait_until "o3 to sync from n1" same_tip o3 n1
wait_until "n3 to sync from o1" same_tip n3 o1
ok "a fresh 0.1.5 node syncs from 0.1.6, and a fresh 0.1.6 node from 0.1.5"
# n3's only peer is 0.1.5, which can't carry it past the switch.
cli n3 addnode "127.0.0.1:${P2P[n1]}" > /dev/null || fail "n3 couldn't add n1"

# 3. Up to the block before the switch: the 0.1.6 nodes drop every 0.1.5
# peer once their next block is format 5.
mine n1 $((H - 1 - 20))
for n in n1 n2 n3; do wait_until "$n at $((H - 1))" at "$n" $((H - 1)); done
for n in n1 n2 n3; do wait_until "$n to drop its 0.1.5 peers" no_old_peers "$n"; done
ok "0.1.6 nodes drop 0.1.5 peers at height $((H - 1))"

# 4. Past the switch: the 0.1.6 nodes go on together in format 5.
mine n1 3
wait_until "n1, n2, n3 to agree past the switch" same_tip n1 n2 n3
at n2 $((H + 2)) || fail "n2 not at $((H + 2))"
format_at() { # name height: the header format of the block there
  local hash v
  hash=$(cli "$1" getblockhash "$2" | tr -d '\r" ')
  v=$(cli "$1" getblock "$hash" | tr -d ' \r\n' | grep -o '"version":[0-9]*' | head -1 | cut -d: -f2)
  echo $((v & 255))
}
[ "$(format_at n2 $((H - 1)))" = 4 ] || fail "block $((H - 1)) isn't format 4"
[ "$(format_at n2 "$H")" = 5 ] || fail "block $H isn't format 5"
ok "0.1.6 nodes agree past the switch (height $((H + 2))), format 4 then 5 from $H"

# 5. A 0.1.5 node that mines on makes a branch no 0.1.6 node takes, and a
# 0.1.5 node reconnecting is refused.
before=$(tip n1)
mine o1 6
sleep 3
[ "$(tip n1)" = "$before" ] && [ "$(tip n2)" = "$before" ] || fail "a 0.1.6 node moved to 0.1.5's branch"
cli n1 addnode "127.0.0.1:${P2P[o1]}" > /dev/null 2>&1
sleep 3
[ "$(old_peers n1)" -eq 0 ] || fail "n1 took a 0.1.5 peer back past the switch"
ok "0.1.5's branch is ignored and 0.1.5 peers stay refused"

# 6. A fresh 0.1.6 node, connected to both releases, syncs the 0.1.6 chain.
start n4 new 41007 42007 o1 n1
wait_until "n4 to sync the 0.1.6 chain" same_tip n4 n1
ok "a fresh 0.1.6 node syncs past the switch, ignoring 0.1.5"

echo "PASS: every check"
