#!/usr/bin/env python3
"""Posts one alert to a webhook (Discord, Slack, or any URL as plain text).

Reads the URL from the first line of standard input and the message from
the rest, so the URL (which can carry a token) is never in an argument or
the environment. Installed as /usr/local/bin/kstd-alert-post by
mainnet-pool.sh; used by payout-auto.sh and by the pool phase's test post.
Errors name only their kind, never the URL.
"""
import json
import sys
import urllib.parse
import urllib.request

MAX = 1800  # under Discord's 2,000 characters


def main() -> int:
    data = sys.stdin.buffer.read().decode("utf-8", errors="replace")
    url, _, text = data.partition("\n")
    url = url.strip()
    text = text[:MAX]
    try:
        host = urllib.parse.urlsplit(url).hostname or ""
    except ValueError:
        host = ""
    if not url.startswith("https://") or not host:
        print("alert not posted: the alert URL must start with https://", file=sys.stderr)
        return 1
    if host in ("discord.com", "discordapp.com") or host.endswith((".discord.com", ".discordapp.com")):
        # No @everyone or other mentions from text a node may have written.
        body = json.dumps({"content": text, "allowed_mentions": {"parse": []}})
        kind = "application/json"
    elif host == "hooks.slack.com":
        body, kind = json.dumps({"text": text}), "application/json"
    else:
        body, kind = text, "text/plain; charset=utf-8"
    req = urllib.request.Request(
        url, data=body.encode(), headers={"Content-Type": kind, "User-Agent": "kstd-payout"}
    )
    try:
        urllib.request.urlopen(req, timeout=15).read()
    except Exception as e:  # noqa: BLE001 - its kind only: the message may hold the URL
        code = getattr(e, "code", None)
        print(f"alert not posted: {type(e).__name__}{f' {code}' if code else ''}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
