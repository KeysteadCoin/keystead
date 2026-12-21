"""Renders docs/pools/merge-mining-guide.md as site/pool-operators.html inside
pools.html's header, footer and styles. Handles only what the guide uses.
Run: python tools/site/guide-page.py docs/pools/merge-mining-guide.md site/pools.html site/pool-operators.html"""
import html, re, sys

src, shell, out = sys.argv[1], sys.argv[2], sys.argv[3]
md = open(src, encoding="utf-8").read()
md = re.sub(r"<!--.*?-->", "", md, flags=re.S)


def inline(t):
    parts = re.split(r"(`[^`]+`)", t)
    res = []
    for p in parts:
        if p.startswith("`") and p.endswith("`") and len(p) > 1:
            res.append("<code>" + html.escape(p[1:-1]) + "</code>")
            continue
        p = html.escape(p, quote=False)
        p = re.sub(r"\*\*(.+?)\*\*", r"<strong>\1</strong>", p)
        p = re.sub(r"(?<![\w*])\*(?!\s)(.+?)(?<!\s)\*(?![\w*])", r"<em>\1</em>", p)
        p = re.sub(r"(?<![\w])_(?!\s)(.+?)(?<!\s)_(?![\w])", r"<em>\1</em>", p)
        p = re.sub(r"(https://[^\s<),]+[^\s<),.])", r'<a href="\1">\1</a>', p)
        res.append(p)
    return "".join(res)


lines = md.split("\n")
o = []
i = 0
para = []


def flush():
    global para
    if para:
        o.append("<p>" + inline(" ".join(para)) + "</p>")
        para = []


def slug(t):
    return re.sub(r"[^a-z0-9]+", "-", t.lower()).strip("-")


while i < len(lines):
    ln = lines[i]
    if ln.startswith("```"):
        flush()
        j = i + 1
        buf = []
        while not lines[j].startswith("```"):
            buf.append(lines[j])
            j += 1
        o.append('<pre class="live-pre"><code>' + html.escape("\n".join(buf)) + "</code></pre>")
        i = j + 1
        continue
    m = re.match(r"(#{1,4}) (.*)", ln)
    if m:
        flush()
        n = len(m.group(1))
        t = m.group(2)
        o.append(f'<h{n} id="{slug(t)}">{inline(t)}</h{n}>')
        i += 1
        continue
    if ln.startswith("|"):
        flush()
        rows = []
        while i < len(lines) and lines[i].startswith("|"):
            rows.append([c.strip() for c in lines[i].strip().strip("|").split("|")])
            i += 1
        head, body = rows[0], rows[2:]
        t = ['<div class="live-scroll"><table class="live-table"><thead><tr>']
        t += ["<th>" + inline(c) + "</th>" for c in head]
        t.append("</tr></thead><tbody>")
        for r in body:
            t.append("<tr>" + "".join("<td>" + inline(c) + "</td>" for c in r) + "</tr>")
        t.append("</tbody></table></div>")
        o.append("".join(t))
        continue
    if ln.startswith("> "):
        flush()
        buf = []
        while i < len(lines) and lines[i].startswith(">"):
            buf.append(lines[i][1:].strip())
            i += 1
        o.append('<p class="live-warn">' + inline(" ".join(buf)) + "</p>")
        continue
    m = re.match(r"(\s*)(- |\d+\. )(.*)", ln)
    if m:
        flush()
        # A list block: items with optional nested "- " items and
        # continuation lines indented under them.
        tag = "ol" if m.group(2)[0].isdigit() else "ul"
        items = []
        while i < len(lines):
            l2 = lines[i]
            mm = re.match(r"(\s*)(- |\d+\. )(.*)", l2)
            if mm and len(mm.group(1)) == 0:
                items.append([mm.group(3), []])
            elif mm:
                items[-1][1].append(mm.group(3))
            elif l2.startswith("   ") and l2.strip():
                if items[-1][1]:
                    items[-1][1][-1] += " " + l2.strip()
                else:
                    items[-1][0] += "<br>" + l2.strip()
            else:
                break
            i += 1
        h = [f'<{tag} class="live-list">']
        for top, subs in items:
            s = "<li>" + inline(top.replace("<br>", "\u0000")).replace("\u0000", "<br>")
            if subs:
                s += '<ul class="live-list">' + "".join("<li>" + inline(x) + "</li>" for x in subs) + "</ul>"
            h.append(s + "</li>")
        h.append(f"</{tag}>")
        o.append("".join(h))
        continue
    if not ln.strip():
        flush()
        i += 1
        continue
    para.append(ln.strip())
    i += 1
flush()

body = "\n".join(o)
page = open(shell, encoding="utf-8").read()
page = page.replace("<title>Keystead mining pools</title>", "<title>Running a Keystead mining pool: a guide for pool operators</title>")
page = page.replace('<body data-page="pools">', '<body data-page="pool-operators">')
page = page.replace(
    ".live a{color:#E2B958}.live a.live-btn{color:#14110A}",
    ".live a{color:#E2B958}.live a.live-btn{color:#14110A}\n"
    ".live-pre{overflow-x:auto;background:#121716;border:1px solid #2A3330;border-radius:12px;padding:14px 16px;margin:0 0 14px;line-height:1.5}\n"
    ".live-doc{max-width:900px}.live-doc .live-list li{margin:0 0 6px}.live-doc h2{scroll-margin-top:16px}",
)
start = page.index('<main class="live">')
end = page.index("</main>")
page = page[:start] + '<main class="live live-doc">\n' + body + "\n" + page[end:]
# The guide page needs no live data.
page = page.replace('<script src="/assets/live.js" defer></script>\n', "")
open(out, "w", encoding="utf-8", newline="\n").write(page)
print("wrote", out, len(page))
