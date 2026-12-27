//! Resolution of sibling workspace binaries for integration tests.
//!
//! An integration test runs from `target/<profile>/deps/`, but a plugin or
//! loadout test needs the real binary in `target/<profile>/`. Cargo does not
//! guarantee those bins are built when only the test package is built, so a
//! test that hard-asserts their presence fails depending on what happened to
//! be compiled already — a source of intermittent, order-dependent gate
//! failures.
//!
//! [`sibling_bin`] resolves the path and, when the binary is missing, performs
//! one locked offline workspace bin build shared by every caller in the
//! process. It still fails loudly when the build cannot satisfy the request.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// Packages whose binaries the plugin/loadout suites spawn.
const WORKSPACE_BIN_PACKAGES: [&str; 5] = ["cli", "fs", "bash", "git", "providerhost"];

/// Binaries the default coding loadout resolves beside the `wisp` executable.
/// A session that spawns the loadout needs all of them, not just the one the
/// caller asked for, so a partial build still fails at runtime.
const LOADOUT_MEMBER_BINS: [&str; 3] = ["wisp-fs", "wisp-bash", "wisp-git"];

/// Workspace root, derived from this crate's manifest location.
///
/// `testsupport` is a path dependency, so its manifest sits under the
/// workspace root this test binary is running from.
pub fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("test-support sits inside the workspace")
        .to_path_buf()
}

/// The packaged binary an acceptance run selected through
/// `WISP_ACCEPTANCE_BIN`, when the variable names a non-empty path.
///
/// The acceptance matrix points every installed-layout probe at the
/// extracted archive or source-install binary this way; ordinary
/// workspace test runs leave it unset and keep the Cargo-built binary.
pub fn acceptance_binary() -> Option<PathBuf> {
    std::env::var_os("WISP_ACCEPTANCE_BIN")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// The binary an end-to-end probe should drive: the packaged layout
/// selected by `WISP_ACCEPTANCE_BIN`, or the caller's Cargo-built
/// fallback when no acceptance layout is selected.
pub fn probe_binary(fallback: &str) -> PathBuf {
    acceptance_binary().unwrap_or_else(|| PathBuf::from(fallback))
}

/// Directory holding the test binary, i.e. `target/<profile>/deps`.
fn profile_dir() -> PathBuf {
    let exe = std::env::current_exe().expect("test executable path");
    exe.parent()
        .expect("deps dir")
        .parent()
        .expect("profile dir")
        .to_path_buf()
}

/// Resolves a sibling binary beside the test executable, building the
/// workspace bins once if it is not already there.
pub fn sibling_bin(name: &str) -> PathBuf {
    let dir = profile_dir();
    let bin = dir.join(name);
    // Build when the requested binary OR any loadout member it will spawn is
    // missing: `wisp exec` preflights the whole member set at startup.
    let members_missing = LOADOUT_MEMBER_BINS
        .iter()
        .any(|member| !dir.join(member).is_file());
    if !bin.is_file() || members_missing {
        let target_dir = dir.parent().expect("Cargo target directory");
        ensure_workspace_bins(target_dir);
    }
    assert!(
        bin.is_file(),
        "sibling binary built: {} (run: cargo build --workspace --bins --locked --offline)",
        bin.display()
    );
    bin
}

/// Whether a sibling binary is already present, without building anything.
///
/// Callers that can degrade gracefully use this to skip rather than fail.
pub fn sibling_bin_present(name: &str) -> bool {
    profile_dir().join(name).is_file()
}

/// One locked, offline workspace bin build per process.
fn ensure_workspace_bins(target_dir: &Path) {
    static RESULT: OnceLock<Result<(), String>> = OnceLock::new();
    let result = RESULT.get_or_init(|| {
        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
        let mut command = std::process::Command::new(cargo);
        command
            .current_dir(workspace_root())
            .args(["build", "--locked", "--offline", "--bins"])
            .args(
                WORKSPACE_BIN_PACKAGES
                    .iter()
                    .flat_map(|package| ["-p", *package]),
            )
            .arg("--target-dir")
            .arg(target_dir)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        let mut child = command
            .spawn()
            .map_err(|error| format!("spawn sibling build: {error}"))?;
        let deadline = Instant::now() + Duration::from_secs(180);
        loop {
            match child
                .try_wait()
                .map_err(|error| format!("poll sibling build: {error}"))?
            {
                Some(_) => break,
                None if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                None => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("sibling build exceeded 180 seconds".to_string());
                }
            }
        }
        let status = child
            .wait()
            .map_err(|error| format!("reap sibling build: {error}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!(
                "locked offline sibling build failed: {status}; \
                 run cargo build --workspace --bins --locked --offline"
            ))
        }
    });
    if let Err(error) = result {
        panic!("{error}");
    }
}
