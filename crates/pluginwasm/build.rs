//! Build-time componentization of the Rust guest fixture.
//!
//! The guest compiles as an ordinary workspace member for the
//! `wasm32-unknown-unknown` target (pure computation, no WASI
//! imports), then `wit-component` lifts the core module — using the
//! WIT metadata `wit-bindgen` embedded — into a component. Tests
//! load `OUT_DIR/wisp-guest-fixture.wasm` via `include_bytes!`, so
//! `cargo test` alone reproduces the whole pipeline. The nested
//! cargo runs in an isolated target dir with a scrubbed environment
//! and offline locked registry deps; any step fails loudly.

use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=../wasmguestfixture/src/lib.rs");
    println!("cargo:rerun-if-changed=wit/plugin.wit");
    println!("cargo:rerun-if-changed=build.rs");

    let out = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let target_dir = out.join("guest-target");
    let guest = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../wasmguestfixture/Cargo.toml");

    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
    let mut cmd = Command::new(cargo);
    cmd.arg("build")
        .arg("--locked")
        .arg("--release")
        .arg("--target")
        .arg("wasm32-unknown-unknown")
        .arg("--target-dir")
        .arg(&target_dir)
        .arg("--manifest-path")
        .arg(&guest);
    for (key, _) in std::env::vars() {
        if key.starts_with("CARGO") || key.starts_with("RUST") {
            cmd.env_remove(&key);
        }
    }
    cmd.env("CARGO_NET_OFFLINE", "true");
    let status = cmd.status().expect("nested cargo runs");
    assert!(status.success(), "guest fixture wasm build failed");

    let core_path = target_dir.join("wasm32-unknown-unknown/release/wasmguestfixture.wasm");
    let core = std::fs::read(&core_path)
        .unwrap_or_else(|_| panic!("guest wasm missing at {}", core_path.display()));
    let component = wit_component::ComponentEncoder::default()
        .module(&core)
        .expect("core module parses")
        .validate(true)
        .encode()
        .expect("component encodes");
    std::fs::write(out.join("wisp-guest-fixture.wasm"), component).expect("fixture writes");
}
