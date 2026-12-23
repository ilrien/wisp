// Negative gate fixture: a build script that compiles but violates
// the production unwrap policy. Mirrors the `clippy.rs` lib fixture
// for the custom-build target, including its opt-in attribute (the
// fixture package carries no `[lints]`, and `--deny warnings` only
// upgrades lints that are at least warned).
#![warn(clippy::unwrap_used)]
fn main() {
    let version: Option<&str> = option_env!("CARGO_PKG_VERSION");
    let _ = version.unwrap();
    println!("cargo:rerun-if-changed=build.rs");
}
