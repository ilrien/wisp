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

/// The rustup toolchain running this build, so the nested guest cargo uses
/// the same one when it can compile for the wasm target. The nested
/// manifest lives in its own workspace without a `rust-toolchain.toml`, and
/// the parent environment is scrubbed below; without an explicit toolchain
/// the rustup shim falls back to its default channel and concurrent build
/// scripts can race updating it. A host toolchain without the
/// `wasm32-unknown-unknown` target installed (the MSRV check runs `+1.95`
/// while CI installs the wasm target on the default channel) returns None so
/// the nested build resolves the target through the default toolchain.
fn host_toolchain() -> Option<String> {
    let rustc = PathBuf::from(std::env::var("RUSTC").ok()?);
    let toolchain = rustc.parent()?.parent()?;
    if toolchain.parent()?.file_name()? != "toolchains" {
        return None;
    }
    if !toolchain
        .join("lib")
        .join("rustlib")
        .join("wasm32-unknown-unknown")
        .is_dir()
    {
        return None;
    }
    if let Some(value) = std::env::var("RUSTUP_TOOLCHAIN")
        .ok()
        .filter(|value| !value.trim().is_empty())
    {
        return Some(value);
    }
    Some(toolchain.file_name()?.to_string_lossy().into_owned())
}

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
    if let Some(toolchain) = host_toolchain() {
        cmd.env("RUSTUP_TOOLCHAIN", toolchain);
    }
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
