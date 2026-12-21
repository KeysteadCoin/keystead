"""Regenerate site/security-policy.html from SECURITY.md.

SECURITY.md is the source of truth; the site page is its text in the
site's frame (taken from site/security.html), so researchers can read the
full rules, scope and safe harbor before the source is public. The
"Notes for the maintainer" section and everything after it are left out.
Run after every SECURITY.md edit, from the repo root:

    python tools/site/security-policy.py

Then commit the page and deploy the site (`npx wrangler@4 deploy`; a push
does not deploy). Only the Markdown that SECURITY.md uses is handled:
headings, paragraphs, a quote, lists one level deep, tables, rules, bold,
italics and code. Anything else stops the script rather than rendering
wrongly.
"""

import html
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SRC = ROOT / "SECURITY.md"
FRAME = ROOT / "site" / "security.html"
OUT = ROOT / "site" / "security-policy.html"

STOP = "## Notes for the maintainer"
TEXT = "color: #E7EAE8"
P = "margin: 0 0 18px"
H2 = f"margin: 44px 0 16px; font-size: 24px; line-height: 1.2; {TEXT}"
UL = "margin: 0 0 18px; padding-left: 22px; line-height: 1.7"
LI = "margin: 0 0 8px"
CELL = "padding: 10px 8px; border-bottom: 1px solid #222A27; vertical-align: top"
HEAD = "padding: 10px 8px; border-bottom: 1px solid #2A3330; text-align: left; color: #9AA39F"
CODE = "font-family: Consolas, monospace; font-size: 0.9em; background: #161C1A; padding: 1px 5px; border-radius: 4px"


def inline(text: str) -> str:
    out = html.escape(text, quote=False)
    out = re.sub(r"`([^`]+)`", lambda m: f'<code style="{CODE}">{m.group(1)}</code>', out)
    out = re.sub(r"\*\*([^*]+)\*\*", rf'<strong style="{TEXT}">\1</strong>', out)
    out = re.sub(r"(?<![*\w])\*([^*]+)\*(?![*\w])", r"<em>\1</em>", out)
    if "*" in re.sub(r"<[^>]+>", "", out):
        sys.exit(f"unhandled emphasis in: {text}")
    return out


def cells(line: str) -> list:
    return [c.strip() for c in line.strip().strip("|").split("|")]


def render(md: str) -> str:
    lines = md.split("\n")
    body = []
    i = 0
    while i < len(lines):
        line = lines[i]
        if not line.strip() or line.strip() == "---":
            i += 1
        elif line.startswith("# "):
            title = inline(line[2:])
            body.append(
                f'<h1 style="margin: 0 0 18px; font-size: 44px; line-height: 1.1; letter-spacing: -0.02em; {TEXT}">{title}</h1>'
            )
            i += 1
        elif line.startswith("## "):
            body.append(f'<h2 style="{H2}">{inline(line[3:])}</h2>')
            i += 1
        elif line.startswith("> "):
            quote = []
            while i < len(lines) and lines[i].startswith("> "):
                quote.append(lines[i][2:])
                i += 1
            body.append(
                f'<p style="{P}; padding: 14px 18px; background: #161C1A; border-left: 3px solid #2A3330; border-radius: 6px">{inline(" ".join(quote))}</p>'
            )
        elif line.startswith("|"):
            rows = []
            while i < len(lines) and lines[i].startswith("|"):
                rows.append(cells(lines[i]))
                i += 1
            if len(rows) < 2 or not all(re.fullmatch(r":?-+:?", c) for c in rows[1]):
                sys.exit(f"unhandled table near: {line}")
            head = "".join(f'<th style="{HEAD}">{inline(c)}</th>' for c in rows[0])
            rest = "".join(
                "<tr>" + "".join(f'<td style="{CELL}">{inline(c)}</td>' for c in r) + "</tr>"
                for r in rows[2:]
            )
            body.append(
                f'<div style="overflow-x: auto; margin: 0 0 18px"><table style="width: 100%; border-collapse: collapse; font-size: 16px"><thead><tr>{head}</tr></thead><tbody>{rest}</tbody></table></div>'
            )
        elif line.startswith("- "):
            items = []
            while i < len(lines) and (lines[i].startswith("- ") or lines[i].startswith("  - ")):
                if lines[i].startswith("- "):
                    items.append([inline(lines[i][2:]), []])
                else:
                    items[-1][1].append(inline(lines[i][4:]))
                i += 1
            parts = []
            for text, subs in items:
                sub = ""
                if subs:
                    sub = f'<ul style="margin: 8px 0 0; padding-left: 22px">' + "".join(
                        f'<li style="{LI}">{s}</li>' for s in subs
                    ) + "</ul>"
                parts.append(f'<li style="{LI}">{text}{sub}</li>')
            body.append(f'<ul style="{UL}">{"".join(parts)}</ul>')
        elif re.match(r"\s|\d+\. |#", line):
            sys.exit(f"unhandled Markdown: {line}")
        else:
            para = []
            while i < len(lines) and lines[i].strip() and not re.match(r"[#>|]|- |---", lines[i]):
                para.append(lines[i])
                i += 1
            body.append(f'<p style="{P}">{inline(" ".join(para))}</p>')
    return "\n".join(body)


def main() -> None:
    md = SRC.read_text(encoding="utf-8").replace("\r\n", "\n")
    if STOP not in md:
        sys.exit(f"{STOP!r} not found in SECURITY.md")
    md = md[: md.index(STOP)]
    frame = FRAME.read_text(encoding="utf-8")
    start = frame.index("<main")
    open_end = frame.index(">", start) + 1
    end = frame.index("</main>")
    note = (
        f'<p style="{P}; font-size: 15px; color: #9AA39F">This page is SECURITY.md from the '
        'Keystead source code, published here until the source is public. '
        '<a href="/security">Back to the security page</a>.</p>'
    )
    page = frame[:open_end] + "\n" + render(md) + "\n" + note + "\n" + frame[end:]
    page = page.replace(
        "<title>Keystead security and bug bounty</title>",
        "<title>Keystead security policy (SECURITY.md)</title>",
        1,
    )
    OUT.write_text(page, encoding="utf-8", newline="\n")
    print(f"wrote {OUT.relative_to(ROOT)}")


if __name__ == "__main__":
    main()
