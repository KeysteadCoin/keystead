//! Builds Ravencoin's KawPow reference implementation (vendor/, see its
//! README) and our C shim over it. Every vendored file is checked against
//! its pinned SHA-256 first: a changed or missing file stops the build.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use sha2::{Digest, Sha256};

const VENDOR: &str = "vendor/ravencoin";
const SUMS: &str = "vendor/ravencoin-SHA256SUMS";

fn main() {
    println!("cargo:rerun-if-changed={SUMS}");
    println!("cargo:rerun-if-changed={VENDOR}");
    println!("cargo:rerun-if-changed=src/kawpow_shim.cpp");

    let sums = fs::read_to_string(SUMS).expect("vendor/ravencoin-SHA256SUMS is missing");
    let mut checked = 0;
    let mut listed = BTreeSet::new();
    for line in sums.lines().filter(|l| !l.trim().is_empty()) {
        let (want, file) = line
            .split_once("  ")
            .unwrap_or_else(|| panic!("malformed line in {SUMS}: {line}"));
        listed.insert(file.to_string());
        let path = Path::new(VENDOR).join(file);
        let bytes = fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let got = hex(&Sha256::digest(&bytes));
        assert!(
            got == want,
            "{} doesn't match its pinned SHA-256 (got {got}); vendored sources must not change",
            path.display()
        );
        checked += 1;
    }
    assert!(checked == 25, "the manifest lists {checked} files, not 25");
    // Nothing else may sit in the vendored tree: an unlisted header on the
    // include path would be used silently.
    let mut found = BTreeSet::new();
    walk(Path::new(VENDOR), Path::new(VENDOR), &mut found);
    let extra: Vec<_> = found.difference(&listed).collect();
    assert!(
        extra.is_empty(),
        "files in {VENDOR} not in the manifest: {extra:?}"
    );

    let lib = Path::new(VENDOR).join("src/crypto/ethash/lib");
    let include = Path::new(VENDOR).join("src");
    cc::Build::new()
        .include(&include)
        .file(lib.join("keccak/keccak.c"))
        .file(lib.join("keccak/keccakf800.c"))
        .file(lib.join("keccak/keccakf1600.c"))
        .file(lib.join("ethash/primes.c"))
        .warnings(false)
        .compile("kstd_kawpow_c");
    cc::Build::new()
        .cpp(true)
        .std("c++17")
        .include(&include)
        .file(lib.join("ethash/ethash.cpp"))
        .file(lib.join("ethash/progpow.cpp"))
        .file("src/kawpow_shim.cpp")
        .warnings(false)
        .compile("kstd_kawpow");
}

fn walk(root: &Path, dir: &Path, found: &mut BTreeSet<String>) {
    for entry in fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
        let path = entry.expect("a directory entry").path();
        if path.is_dir() {
            walk(root, &path, found);
        } else {
            let relative = path.strip_prefix(root).expect("under the root");
            found.insert(relative.to_string_lossy().replace('\\', "/"));
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
