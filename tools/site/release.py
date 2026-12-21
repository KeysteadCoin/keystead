"""The download page's release facts, from one source.

tools/site/releases/<network>.json is the release manifest: the version, the
full release commit, and every published file's SHA-256 in SHA256SUMS order.
The update site's SHA256SUMS and every version, commit and hash on
site/download.html are generated from it, so they can't disagree. From the
repo root:

    # at staging, after the build: hash the release folder's files
    python tools/site/release.py manifest F:/keystead-releases/rel-0.2.5 --commit f038816
    # the update site's testnet/SHA256SUMS (what the release key signs)
    python tools/site/release.py sums --out F:/keystead-releases/rel-0.2.5/updates-site-SHA256SUMS
    # site/download.html from tools/site/download.template.html
    python tools/site/release.py page
    # the site build's gate (wrangler.jsonc runs it before every deploy)
    python tools/site/release.py check

`check` fails (exit 1) when:
- the manifest's commit isn't a commit in this repository, or its Cargo.toml
  version isn't the manifest's version (a stale or mistyped commit);
- site/download.html isn't exactly what `page` generates (hand edits);
- the page shows any commit, version or SHA-256 that isn't the manifest's.
With --sums FILE it also compares a SHA256SUMS file with the manifest.

Standard library and git only.
"""

import hashlib
import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
MANIFESTS = ROOT / "tools" / "site" / "releases"
TEMPLATE = ROOT / "tools" / "site" / "download.template.html"
PAGE = ROOT / "site" / "download.html"
NETWORK = "testnet"

# The published files, in SHA256SUMS order; {v} is the version.
LAYOUT = [
    ("Keystead_{v}_x64-setup.exe", "testnet/Keystead_{v}_x64-setup.exe"),
    ("Keystead_{v}_amd64.deb", "testnet/Keystead_{v}_amd64.deb"),
] + [
    (f"binaries/{d}kstd-{t}{x}", f"binaries/{d}kstd-{t}{x}")
    for d, x in (("", ".exe"), ("linux/", ""))
    for t in ("node", "cli", "miner", "keytool")
]

# Filled in two passes: version and commit first, so a hash's path may hold
# the version ({{sha256:Keystead_{{version}}_amd64.deb}}), then the hashes.
FACT = re.compile(r"\{\{(version|commit|commit_full)\}\}")
HASH = re.compile(r"\{\{sha256:([^{}]+)\}\}")


class Fail(Exception):
    pass


def git(*args):
    r = subprocess.run(["git", "-C", str(ROOT), *args], capture_output=True, text=True)
    if r.returncode != 0:
        raise Fail(f"git {' '.join(args)}: {r.stderr.strip() or 'failed'}")
    return r.stdout


def cargo_version(commit):
    toml = git("show", f"{commit}:Cargo.toml")
    m = re.search(r'^version\s*=\s*"([^"]+)"', toml, re.M)
    if not m:
        raise Fail(f"no version in Cargo.toml at {commit}")
    return m.group(1)


def load(network=NETWORK):
    path = MANIFESTS / f"{network}.json"
    m = json.loads(path.read_text(encoding="utf-8"))
    if not re.fullmatch(r"\d+\.\d+\.\d+", m.get("version", "")):
        raise Fail(f"{path.name}: bad version {m.get('version')!r}")
    if not re.fullmatch(r"[0-9a-f]{40}", m.get("commit", "")):
        raise Fail(f"{path.name}: the commit must be the full 40-character hash")
    names = [f["path"] for f in m["files"]]
    expected = [name.format(v=m["version"]) for name, _ in LAYOUT]
    if names != expected:
        raise Fail(f"{path.name}: files {names} != the release layout {expected}")
    for f in m["files"]:
        if not re.fullmatch(r"[0-9a-f]{64}", f["sha256"]):
            raise Fail(f"{path.name}: bad SHA-256 for {f['path']}")
    return m


def sums_text(m):
    return "".join(f"{f['sha256']}  {f['path']}\n" for f in m["files"])


def render(m):
    hashes = {f["path"]: f["sha256"] for f in m["files"]}

    facts = {"version": m["version"], "commit": m["commit"][:7], "commit_full": m["commit"]}

    def sha(match):
        path = match.group(1)
        if path not in hashes:
            raise Fail(f"template asks for the SHA-256 of {path}, not in the manifest")
        return hashes[path]

    text = FACT.sub(lambda x: facts[x.group(1)], TEMPLATE.read_text(encoding="utf-8"))
    text = HASH.sub(sha, text)
    if "{{" in text:
        raise Fail("the template has a placeholder release.py doesn't know")
    return text


def cmd_manifest(release_dir, commit, network=NETWORK):
    full = git("rev-parse", "--verify", f"{commit}^{{commit}}").strip()
    version = cargo_version(full)
    files = []
    for name, src in LAYOUT:
        p = Path(release_dir) / src.format(v=version)
        if not p.is_file():
            raise Fail(f"missing {p}")
        files.append({"path": name.format(v=version),
                      "sha256": hashlib.sha256(p.read_bytes()).hexdigest()})
    m = {"network": network, "version": version, "commit": full, "files": files}
    out = MANIFESTS / f"{network}.json"
    out.write_text(json.dumps(m, indent=2) + "\n", encoding="utf-8", newline="\n")
    print(f"wrote {out.relative_to(ROOT)}: {version} at {full[:7]}, {len(files)} files")


def cmd_sums(out=None):
    text = sums_text(load())
    if out:
        Path(out).write_bytes(text.encode("ascii"))
        print(f"wrote {out}")
    else:
        sys.stdout.write(text)


def cmd_page():
    PAGE.write_bytes(render(load()).encode("utf-8"))
    print(f"wrote {PAGE.relative_to(ROOT)}")


def page_problems(page, m):
    """Independent of the template: what the page itself claims."""
    bad = []
    short = m["commit"][:7]
    hashes = {f["sha256"] for f in m["files"]}
    for c in re.findall(r">Commit</dt><dd[^>]*>([^<]*)<", page):
        if not m["commit"].startswith(c.strip()) or len(c.strip()) < 7:
            bad.append(f"installer card says commit {c.strip()!r}, the release commit is {short}")
    for c in re.findall(r"from one commit, <code[^>]*>([0-9a-f]+)</code>", page):
        if not m["commit"].startswith(c):
            bad.append(f"tools section says commit {c}, the release commit is {short}")
    for v in re.findall(r">Version</dt><dd[^>]*>([^<]*)<", page):
        if v.strip() != m["version"]:
            bad.append(f"page says version {v.strip()}, the manifest {m['version']}")
    for v in set(re.findall(r"Keystead_(\d+\.\d+\.\d+)_", page)):
        if v != m["version"]:
            bad.append(f"page links a {v} file, the release is {m['version']}")
    for h in set(re.findall(r"\b[0-9a-f]{64}\b", page)):
        if h not in hashes:
            bad.append(f"page shows SHA-256 {h[:16]}..., not in the release manifest")
    shown = set(re.findall(r"\b[0-9a-f]{64}\b", page))
    for f in m["files"]:
        if f["sha256"] not in shown:
            bad.append(f"page doesn't show the SHA-256 of {f['path']}")
    return bad


def cmd_check(sums_file=None):
    m = load()
    problems = []
    try:
        full = git("rev-parse", "--verify", f"{m['commit']}^{{commit}}").strip()
        if full != m["commit"]:
            problems.append(f"manifest commit {m['commit']} resolves to {full}")
        v = cargo_version(m["commit"])
        if v != m["version"]:
            problems.append(f"commit {m['commit'][:7]} builds version {v}, "
                            f"the manifest says {m['version']}")
    except Fail as e:
        problems.append(f"release commit not found in this repository: {e}")
    page = PAGE.read_text(encoding="utf-8")
    if page != render(m):
        problems.append("site/download.html isn't what the manifest and template generate; "
                        "edit tools/site/download.template.html or the manifest, then run "
                        "`python tools/site/release.py page`")
    problems += page_problems(page, m)
    if sums_file:
        text = Path(sums_file).read_bytes().decode("ascii").replace("\r\n", "\n")
        if text != sums_text(m):
            problems.append(f"{sums_file} differs from the manifest")
    if problems:
        print("release check FAILED:", file=sys.stderr)
        for p in problems:
            print(f"  - {p}", file=sys.stderr)
        sys.exit(1)
    print(f"release check passed: {m['network']} {m['version']} at {m['commit'][:7]}, "
          f"{len(m['files'])} files")


def main(argv):
    try:
        if argv[:1] == ["manifest"] and len(argv) == 4 and argv[2] == "--commit":
            cmd_manifest(argv[1], argv[3])
        elif argv[:1] == ["sums"]:
            cmd_sums(argv[2] if argv[1:2] == ["--out"] else None)
        elif argv == ["page"]:
            cmd_page()
        elif argv[:1] == ["check"]:
            cmd_check(argv[2] if argv[1:2] == ["--sums"] else None)
        else:
            print(__doc__)
            sys.exit(2)
    except Fail as e:
        print(f"release: {e}", file=sys.stderr)
        sys.exit(1)


if __name__ == "__main__":
    main(sys.argv[1:])
