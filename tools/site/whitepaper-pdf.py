"""Print the whitepaper PDF from the live site's whitepaper page.

The site page is the source of truth; the PDF is its text in a plain,
printable layout (white, no navigation). Run after every whitepaper edit,
from the repo root:

    python tools/site/whitepaper-pdf.py

It builds the printable page in a temporary folder and prints it
with a Chromium browser (Edge or Chrome, headless). Set KEYSTEAD_BROWSER to
the browser's executable if it isn't found. Then commit the PDF and deploy
the site (`npx wrangler@4 deploy`; a push does not deploy).
"""

import os
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SRC = ROOT / "site" / "whitepaper.html"
# A published PDF is never replaced in place (owner, 2026-12-24): pass a new,
# dated file name, e.g. site/assets/keystead-whitepaper-2026-12-24.pdf.
_ARGS = [a for a in sys.argv[1:] if not a.startswith("--")]
OUT = ROOT / (_ARGS[0] if _ARGS else "site/assets/keystead-whitepaper.pdf")

CSS = """
@page { size: Letter; margin: 0.75in 0.8in; }
body { font-family: Arial, Helvetica, sans-serif; color: #222; font-size: 10.5pt; line-height: 1.55; margin: 0; }
h1 { font-size: 26pt; margin: 0 0 10pt; color: #111; }
.sub { color: #555; margin: 0 0 2pt; font-size: 9.5pt; }
h2 { font-size: 15pt; color: #111; margin: 22pt 0 10pt; padding-bottom: 4pt; border-bottom: 1px solid #ddd; break-after: avoid; }
h3 { font-size: 12pt; color: #111; margin: 14pt 0 6pt; break-after: avoid; }
p { margin: 0 0 9pt; }
ul, ol { margin: 0 0 9pt; padding-left: 20pt; }
li { margin: 0 0 4pt; }
strong { color: #111; }
table { width: 100%; border-collapse: collapse; margin: 4pt 0 12pt; font-size: 9.5pt; }
tr { break-inside: avoid; }
th, td { text-align: left; vertical-align: top; padding: 4pt 6pt; border-bottom: 1px solid #ddd; }
th { color: #444; font-weight: bold; border-bottom: 1.5px solid #bbb; }
code { font-family: Consolas, monospace; font-size: 9pt; }
div { margin: 0; }
a { color: #222; text-decoration: none; }
"""


LIVE = "https://keysteadcoin.com/whitepaper"


def printable(page: str) -> str:
    """The page's <article>, without its inline (dark-theme) styling."""
    a = page.index(">", page.index("<article")) + 1
    body = page[a : page.index("</article>", a)]
    body = re.sub(r'\s+style="[^"]*"', "", body)
    body = re.sub(r'<a\b[^>]*href="#[^"]*"[^>]*>(.*?)</a>', r"\1", body, flags=re.S)
    return f"""<!doctype html><html lang="en"><head><meta charset="utf-8">
<title>Keystead Whitepaper</title><base href="https://keysteadcoin.com/whitepaper"><style>{CSS}</style></head><body>
<h1>Keystead Whitepaper</h1>
<p class="sub"><em>Your keys, your ground.</em> Draft, October 2026</p>
<p class="sub"><strong>SC1E Network:</strong> the first Self-Custody, One-Ecosystem Layer-1 currency.</p>
{body}
</body></html>"""


def browser() -> str:
    candidates = [
        os.environ.get("KEYSTEAD_BROWSER"),
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        shutil.which("chromium"),
        shutil.which("google-chrome"),
        shutil.which("microsoft-edge"),
    ]
    for c in candidates:
        if c and Path(c).exists():
            return c
    sys.exit("no Chromium browser found; set KEYSTEAD_BROWSER")


def web_links_only(pdf: Path) -> None:
    """Every link in the PDF must be a real https address: a relative link
    printed from a local file becomes file:///C:/... (owner, 2026-12-24)."""
    data = pdf.read_bytes()
    bad = sorted(set(re.findall(rb"/URI\s*\(([^)]*)\)", data)) - {u for u in set(re.findall(rb"/URI\s*\(([^)]*)\)", data)) if u.startswith(b"https://")})
    if bad:
        sys.exit(f"the PDF has links that aren't https addresses: {bad}")


def main() -> None:
    # Printed from the live page by default (owner, 2026-12-24), so the PDF
    # matches what people read; --local prints site/whitepaper.html instead.
    if "--local" in sys.argv:
        page = SRC.read_text(encoding="utf-8")
    else:
        import urllib.request
        req = urllib.request.Request(LIVE, headers={"User-Agent": "keystead-whitepaper-pdf", "Cache-Control": "no-cache"})
        with urllib.request.urlopen(req, timeout=60) as r:
            page = r.read().decode("utf-8")
    with tempfile.TemporaryDirectory() as tmp:
        html = Path(tmp) / "whitepaper-print.html"
        html.write_text(printable(page), encoding="utf-8")
        pdf = Path(tmp) / "whitepaper.pdf"
        subprocess.run(
            [
                browser(),
                "--headless=new",
                "--disable-gpu",
                "--no-pdf-header-footer",
                f"--user-data-dir={Path(tmp) / 'profile'}",
                f"--print-to-pdf={pdf}",
                html.as_uri(),
            ],
            check=True,
            capture_output=True,
        )
        if not pdf.exists() or pdf.stat().st_size == 0:
            sys.exit("the browser wrote no PDF")
        web_links_only(pdf)
        if OUT.exists():
            sys.exit(f"{OUT.relative_to(ROOT)} exists: a published PDF is never replaced; use a new name")
        shutil.copyfile(pdf, OUT)
    print(f"wrote {OUT.relative_to(ROOT)}")


if __name__ == "__main__":
    main()
