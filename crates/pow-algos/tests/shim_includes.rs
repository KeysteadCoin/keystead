//! The shim must reach the vendored headers only through the include path,
//! which build.rs points at the hashed tree. A quoted include is looked up
//! in the shim's own folder first, where an unhashed copy could shadow the
//! vendored header (pentest 2026-10, F-7).

#[test]
fn the_shim_has_no_quoted_includes() {
    let shim = include_str!("../src/kawpow_shim.cpp");
    let quoted: Vec<&str> = shim
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("#include") && l.contains('"'))
        .collect();
    assert!(quoted.is_empty(), "quoted includes in the shim: {quoted:?}");
}
