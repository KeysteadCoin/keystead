"""CI rule: secrets and nonces come only from the OS RNG.

Keys, recovery phrases, nonces, salts and tokens must come from the
operating system's generator (`getrandom`, or `OsRng` where an API needs an
RNG object), never from a seeded or userland generator: the Milk Sad
(libbitcoin `bx`, 32-bit seed) and Trust Wallet browser-extension (seeded
MT19937) incidents both lost funds that way.

This check fails when non-test code in `crates/` or `apps/` names a
generator other than the OS one, or when a manifest takes `rand`-family
crates directly. Test code (files under `tests/`, `tests.rs`, and
`#[cfg(test)]` modules) may use fixed seeds.

Run from the repository root: `python tools/ci/check_rng.py`. Exit status 1
on a violation.
"""
import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parents[2]
SOURCES = [ROOT / "crates", ROOT / "apps"]
SKIP_DIRS = {"node_modules", "target", "dist", "gen", "vendor"}

# Generators that are seeded, userland or not cryptographic.
FORBIDDEN = re.compile(
    r"\b(thread_rng|ThreadRng|StdRng|SmallRng|ChaCha(8|12|20)Rng|Pcg\d*|Xoshiro\w*|"
    r"seed_from_u64|SeedableRng|from_entropy\(\s*\)|rand::random|fastrand|oorandom|"
    r"Math\.random)\b"
)
# Direct dependencies that bring a userland generator into our own code.
FORBIDDEN_DEPS = re.compile(r"^\s*(rand|rand_core|rand_chacha|rand_pcg|fastrand|oorandom)\s*=", re.M)


def test_ranges(text):
    """Line ranges of `#[cfg(test)]` items, found by brace matching."""
    ranges = []
    for m in re.finditer(r"#\[cfg\(test\)\]", text):
        start = text.find("{", m.end())
        if start < 0:
            continue
        depth, i = 0, start
        while i < len(text):
            if text[i] == "{":
                depth += 1
            elif text[i] == "}":
                depth -= 1
                if depth == 0:
                    break
            i += 1
        ranges.append((text.count("\n", 0, m.start()) + 1, text.count("\n", 0, i) + 1))
    return ranges


def is_test_file(path):
    parts = set(path.parts)
    return "tests" in parts or path.name in {"tests.rs", "test.rs"} or path.name.endswith((".test.ts", ".test.tsx"))


def main():
    problems = []
    for base in SOURCES:
        for path in base.rglob("*"):
            if any(p in SKIP_DIRS for p in path.parts) or not path.is_file():
                continue
            rel = path.relative_to(ROOT)
            if path.name == "Cargo.toml":
                for m in FORBIDDEN_DEPS.finditer(path.read_text(encoding="utf-8")):
                    problems.append(f"{rel}: direct dependency `{m.group(1)}`; use getrandom")
                continue
            if path.suffix not in {".rs", ".ts", ".tsx"} or is_test_file(path):
                continue
            text = path.read_text(encoding="utf-8", errors="replace")
            tests = test_ranges(text) if path.suffix == ".rs" else []
            for n, line in enumerate(text.splitlines(), 1):
                stripped = line.strip()
                if stripped.startswith(("//", "*", "/*")):
                    continue
                m = FORBIDDEN.search(line)
                if m and not any(a <= n <= b for a, b in tests):
                    problems.append(f"{rel}:{n}: `{m.group(0)}`; use getrandom / OsRng")
    for p in problems:
        print(p)
    if problems:
        print(f"{len(problems)} use(s) of a non-OS random generator")
        return 1
    print("ok: only the OS RNG in non-test code")
    return 0


if __name__ == "__main__":
    sys.exit(main())
