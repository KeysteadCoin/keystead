#!/usr/bin/env python3
"""Seed monitor: alerts when the chain's safety signals go bad.

Run every few minutes by kstd-monitor.timer (installed by monitor.sh). It
asks this server's node (through kstd-cli) and checks:

  1. Committee votes: among the last VOTES_WINDOW blocks, how many carry
     fewer than 3 votes while voting is in force. A few are normal (the
     one-hour timeout); more than VOTES_LOW_MAX means stakers are offline.
  2. Finality signing share: the share of finality weight whose votes are
     in for the previous epoch (getfinalityinfo). Under SHARE_MIN_BP basis
     points (default 7,500 = 75%) is an early warning: under two-thirds,
     nothing justifies and finality stalls.
  3. Landed blocks per lane: blocks per algorithm among the last
     LANE_WINDOW blocks. A lane under LANE_MIN means its miners (or the
     founder's ASIC lane) have stopped.

Each problem is alerted once when it starts and once when it clears, so a
long outage doesn't repeat every run. State lives in STATE_FILE. Also:

  - The node not answering is a problem of its own; it doesn't clear the
    others (nothing was read, so nothing is known to be better).
  - Votes are counted only in blocks after voting last switched on (and
    from the first voting height), so the switch-on doesn't alarm.
  - The previous epoch's share is judged only once the tip is halfway into
    the next epoch: its last votes can still land in those blocks.
  - Finality going off after having been on is a problem too.
 Alerts go
to the system journal always, and to ALERT_URL if set (ALERT_FORMAT: text
for ntfy-style endpoints, discord, or slack). No addresses or keys are sent.

    python3 monitor.py            # one check, as the timer runs it
    python3 monitor.py --print    # print the readings, alert nothing
"""

import json
import os
import socket
import subprocess
import sys
import urllib.request

CLI = os.environ.get("KSTD_CLI", "/usr/local/bin/kstd").split()
STATE_FILE = os.environ.get("STATE_FILE", "/var/lib/keystead-monitor/state.json")
ALERT_URL = os.environ.get("ALERT_URL", "")
ALERT_FORMAT = os.environ.get("ALERT_FORMAT", "text")
NAME = os.environ.get("MONITOR_NAME") or socket.gethostname()

VOTES_WINDOW = int(os.environ.get("VOTES_WINDOW", "30"))
VOTES_LOW_MAX = int(os.environ.get("VOTES_LOW_MAX", "3"))
SHARE_MIN_BP = int(os.environ.get("SHARE_MIN_BP", "7500"))
LANE_WINDOW = int(os.environ.get("LANE_WINDOW", "100"))
LANE_MIN = int(os.environ.get("LANE_MIN", "1"))
# Some webhook hosts refuse urllib's default agent.
USER_AGENT = "kstd-monitor/1"

LANES = {0: "SHA-256", 1: "Scrypt", 2: "RandomX", 3: "KawPow"}
# getblocksummaries returns at most this many blocks a call.
PAGE = 100


def rpc(method, *params):
    out = subprocess.run(
        CLI + [method, *[str(p) for p in params]],
        capture_output=True,
        text=True,
        timeout=60,
        check=True,
    )
    return json.loads(out.stdout)


def summaries(first, last):
    blocks = []
    h = first
    while h <= last:
        count = min(PAGE, last - h + 1)
        blocks.extend(rpc("getblocksummaries", h, count))
        h += count
    return blocks


def readings(meta):
    """The problems now, notes for --print, and the facts to remember.

    `problems` may hold a key mapped to None: no reading this run, keep
    whatever was open (see main)."""
    meta = dict(meta)
    info = rpc("getblockchaininfo")
    height = info["height"]
    stake = rpc("getstakeinfo")
    fin = rpc("getfinalityinfo")
    window = max(VOTES_WINDOW, LANE_WINDOW)
    blocks = summaries(max(1, height - window + 1), height)

    problems = {}
    notes = [f"height {height}, final height {info.get('final_height')}"]

    # 1. Committee votes, only in blocks voted on since voting last switched
    # on: blocks from before carry none.
    if stake.get("voting_active"):
        since = max(stake.get("first_voting_height", 0), meta.get("voting_off_at", 0) + 1)
        recent = [b for b in blocks[-VOTES_WINDOW:] if b["height"] >= since]
        low = [b["height"] for b in recent if b["votes"] < 3]
        notes.append(f"blocks with fewer than 3 votes in the last {len(recent)}: {len(low)}")
        if len(low) > VOTES_LOW_MAX:
            problems["votes"] = (
                f"{len(low)} of the last {len(recent)} blocks carry fewer than 3 votes "
                f"(latest at {low[-1]}): stakers are offline or votes aren't relayed"
            )
    else:
        meta["voting_off_at"] = height
        notes.append("voting not in force")

    # 2. Finality signing share.
    prev = fin["previous"]
    interval = fin.get("checkpoint_interval", 20)
    into_epoch = height - fin["epoch"] * interval
    if fin.get("on"):
        meta["finality_seen_on"] = True
    elif meta.get("finality_seen_on"):
        problems["finality-off"] = (
            "finality has switched off (not enough eligible finality stake); "
            f"justified epoch {fin['justified_epoch']}, finalized {fin['finalized_epoch']}"
        )
    if fin.get("on") and prev.get("share_bp") is not None and into_epoch < interval // 2:
        # Too early: the previous epoch's last votes can still land.
        problems["finality"] = None
        notes.append(f"finality: epoch {prev['epoch']} not judged yet ({into_epoch} blocks into the next)")
    elif fin.get("on") and prev.get("share_bp") is not None:
        bp = prev["share_bp"]
        notes.append(
            f"finality: epoch {prev['epoch']} signed by {bp / 100:.2f}% "
            f"(justified {fin['justified_epoch']}, finalized {fin['finalized_epoch']})"
        )
        if bp < SHARE_MIN_BP:
            problems["finality"] = (
                f"finality signing share {bp / 100:.2f}% for epoch {prev['epoch']} "
                f"is under {SHARE_MIN_BP / 100:.0f}% (two-thirds needed); "
                f"justified epoch {fin['justified_epoch']}, finalized {fin['finalized_epoch']}"
            )
    else:
        notes.append("finality not on")

    # 3. Landed blocks per lane.
    recent = blocks[-LANE_WINDOW:]
    counts = {algo: 0 for algo in LANES}
    for b in recent:
        counts[b["algo"]] = counts.get(b["algo"], 0) + 1
    notes.append(
        f"lanes in the last {len(recent)}: "
        + ", ".join(f"{LANES[a]} {counts[a]}" for a in sorted(LANES))
    )
    for algo, name in LANES.items():
        if counts[algo] < LANE_MIN:
            problems[f"lane-{algo}"] = (
                f"{name} landed {counts[algo]} of the last {len(recent)} blocks "
                f"(alert under {LANE_MIN})"
            )
    return problems, notes, meta


def send(text):
    subprocess.run(["logger", "-t", "kstd-monitor", text], check=False)
    if not ALERT_URL:
        return
    if ALERT_FORMAT == "discord":
        body, ctype = json.dumps({"content": text}).encode(), "application/json"
    elif ALERT_FORMAT == "slack":
        body, ctype = json.dumps({"text": text}).encode(), "application/json"
    else:
        body, ctype = text.encode(), "text/plain; charset=utf-8"
    req = urllib.request.Request(
        ALERT_URL,
        data=body,
        headers={"Content-Type": ctype, "User-Agent": USER_AGENT},
        method="POST",
    )
    try:
        urllib.request.urlopen(req, timeout=20).read()
    except OSError as e:
        subprocess.run(
            ["logger", "-t", "kstd-monitor", f"alert not delivered: {e}"], check=False
        )


def load_state():
    """(open problems, remembered facts). An older flat file is problems."""
    try:
        with open(STATE_FILE, encoding="utf-8") as f:
            state = json.load(f)
    except (OSError, ValueError):
        return {}, {}
    if not isinstance(state, dict):
        return {}, {}
    if "problems" in state or "meta" in state:
        return state.get("problems", {}), state.get("meta", {})
    return state, {}


def save_state(state):
    os.makedirs(os.path.dirname(STATE_FILE), exist_ok=True)
    tmp = STATE_FILE + ".tmp"
    with open(tmp, "w", encoding="utf-8") as f:
        json.dump(state, f)
    os.replace(tmp, STATE_FILE)


def step(old, meta, run):
    """One check: (new open problems, new facts, messages to send).
    `run(meta)` is `readings`; split out so it can be tested without a node."""
    try:
        problems, notes, meta = run(meta)
    except (subprocess.SubprocessError, OSError, ValueError, KeyError, TypeError) as e:
        # Nothing was read: every open problem stays open.
        problems = {k: None for k in old}
        problems["node"] = f"the node didn't answer the monitor: {e}"
        notes = []
    # None: not judged this run; keep it as it was.
    new = {}
    for key, text in problems.items():
        if text is None:
            if key in old:
                new[key] = old[key]
        else:
            new[key] = text
    messages = [f"[{NAME}] ALERT: {new[k]}" for k in sorted(new) if k not in old]
    messages += [f"[{NAME}] cleared: {old[k]}" for k in sorted(set(old) - set(new))]
    return new, meta, messages, notes


def main():
    old, meta = load_state()
    new, meta, messages, notes = step(old, meta, readings)
    if "--print" in sys.argv:
        for line in notes:
            print(line)
        for key, text in sorted(new.items()):
            print(f"PROBLEM {key}: {text}")
        return 0
    for text in messages:
        send(text)
    save_state({"problems": new, "meta": meta})
    return 0


if __name__ == "__main__":
    sys.exit(main())
