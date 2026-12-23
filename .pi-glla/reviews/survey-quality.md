## Findings (2)
### [MEDIUM] [FIX] Clippy gate omits the workspace's production build script
- Location: scripts/verify.sh:38; crates/wisp-plugin-wasm/build.rs:15-43
- Evidence:
  ```
  scripts/verify.sh:38
  clippy) run clippy cargo clippy --workspace --lib --bins --locked --offline -- -D warnings ;;
  ```
  ```
  crates/wisp-plugin-wasm/Cargo.toml:1-22
  [package]
  name = "wisp-plugin-wasm"
  version = "0.1.0"
  edition = "2021"
  rust-version.workspace = true
  publish = false

  [dependencies]
  wasmtime = { version = "=48.0.2", default-features = false, features = ["std", "runtime", "component-model", "cranelift"] }
  wisp-loop = { path = "../wisp-loop" }

  [build-dependencies]
  wit-component = "0.259"

  [dev-dependencies]
  wit-component = "0.259"
  wasm-encoder = "=0.259.0"
  wisp-core = { path = "../wisp-core" }
  wisp-plugin-api = { path = "../wisp-plugin-api" }

  [lints]
  workspace = true
  ```
  ```
  crates/wisp-plugin-wasm/build.rs:15-43
  fn main() {
      println!("cargo:rerun-if-changed=../wisp-wasm-guest-fixture/src/lib.rs");
      println!("cargo:rerun-if-changed=wit/plugin.wit");
      println!("cargo:rerun-if-changed=build.rs");

      let out = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
      let target_dir = out.join("guest-target");
      let guest =
          PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../wisp-wasm-guest-fixture/Cargo.toml");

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
  ```
- Why it matters: the standard Clippy gate claims to enforce the shared production lint policy, but selecting only `--lib --bins` excludes this `custom-build` target. Its `build.rs` is production code and can therefore introduce Clippy/Rust lint violations (including the newly mandatory `clippy::unwrap_used` policy) without the standard gate inspecting it. `check` and `test` compile the build script but do not run Clippy on it.
- Suggested change: add a separately bounded Clippy invocation for workspace build-script targets (or otherwise make the standard gate include `custom-build` targets) while retaining `--lib --bins` for the documented production library/binary lint surface.

### [LOW] [FIX] Development dependency policy still mandates retired TUI pins
- Location: docs/development.md:21
- Evidence:
  ```
  docs/development.md:21-24
  MSRV-pinned transitive crates (ratatui closure): `instability =0.3.1`
  (pre-darling-0.24) and `unicode-segmentation =1.12.0` (pre-1.85 rust-version);
  re-apply via `cargo update -p <crate> --precise <ver>` after any blanket
  `cargo update`, then re-vendor. `wisp-install` pulls `sha2 =0.10.9`
  ```
  The current root lockfile has no `ratatui`, `instability`, or `unicode-segmentation` package, and the workspace no longer lists `wisp-tui`; the surviving SHA-2 paragraph does match `Cargo.lock` (`sha2` 0.10.9 plus the named transitive crates).
- Why it matters: the documented MSRV/dependency maintenance procedure directs contributors to re-apply two pins that are not in the current dependency graph. This is stale policy from the retired TUI and can cause failed or irrelevant `cargo update -p`/re-vendor work after future lockfile changes.
- Suggested change: delete the ratatui-closure paragraph and retain only pins present in the active root lockfile; if the nested WASM fixture needs a separate policy, document its lockfile explicitly.

## Checked and found clean
- `scripts/verify.sh:3-32,36-51` uses `set -euo pipefail`, validates the override as 1–600, fails closed without GNU timeout, runs each gate without a masking pipeline, and stops on the first failing gate.
- `scripts/test-gates.sh:14-53` creates an isolated temporary package, proves a clean run first, uses source-emitted markers, exercises timeout/invalid-input/fail-fast behavior, and removes its own temporary directory.
- `Cargo.toml:40-53` declares the 1.95 MSRV and shared rust/clippy lint policy; all 34 crate manifests under `crates/*/Cargo.toml` contain `[lints] workspace = true` and `rust-version.workspace = true` (the excluded nested WASM fixture has its own explicit, documented 1.95 workspace and lint inheritance).
- `docs/development.md:29-49` accurately documents locked/offline gates, fail-fast behavior, 600-second per-gate bounds, and compile-only MSRV checking; the stale dependency paragraph is reported above.
- `crates/wisp-community/tests/guide.rs:43-105` constructs handshake, call, success, and unknown-method frames through production types/codecs and checks their full serialized bytes, rather than checking tokens such as ids or codes.
- `crates/wisp-community/tests/guide.rs:108-176` derives frame, per-call, error-code, provider-code, ID, protocol, runner-bound, installer-limit, and command-family claims from production constants/registries; catalog positive/negative checks call the production validator.

## BLOCKERS
<none>
