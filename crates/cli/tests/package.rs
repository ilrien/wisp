//! EVE-43 gate: local packaged-artifact smoke on the build host.
//! Runs `dist/package.sh` (debug profile) into a temp dir, then
//! `dist/smoke.sh` (checksums, version probe, WASM preamble,
//! notices coverage, cargo-install channel). Linux-only: other
//! platforms are explicitly unvalidated (see the design doc).

#![cfg(target_os = "linux")]

use std::path::PathBuf;
use std::process::Command;
use std::sync::Mutex;

// Both tests drive `dist/package.sh` against the shared
// `target/` tree, so they serialize here; the lock is
// poison-tolerant so one failure still reports once.
static DIST_LOCK: Mutex<()> = Mutex::new(());

fn lock_dist() -> std::sync::MutexGuard<'static, ()> {
    DIST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn repo_root() -> PathBuf {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest
        .parent()
        .and_then(|p| p.parent())
        .expect("crates/cli layout")
        .to_path_buf()
}

fn run(script: &str, arg: &str) {
    let status = Command::new(script)
        .arg(arg)
        .current_dir(repo_root())
        .status()
        .unwrap_or_else(|e| panic!("failed to run {script}: {e}"));
    assert!(status.success(), "{script} exited {status}");
}

fn run_fast_smoke(script: &str, arg: &str) {
    let status = Command::new(script)
        .arg(arg)
        .env("WISP_SMOKE_FAST", "1")
        .current_dir(repo_root())
        .status()
        .unwrap_or_else(|e| panic!("failed to run {script}: {e}"));
    assert!(status.success(), "{script} exited {status}");
}

#[test]
fn packaged_artifacts_smoke() {
    let _guard = lock_dist();
    let out = std::env::temp_dir().join(format!(
        "wisp-dist-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_secs()
    ));
    std::fs::create_dir_all(&out).expect("temp out dir");
    let out_str = out.to_str().expect("utf8 temp dir").to_string();

    let root = repo_root();
    let package = root.join("dist/package.sh");
    let smoke = root.join("dist/smoke.sh");
    run(package.to_str().unwrap(), &out_str);
    // The full PTY journey runs in the platform beta smoke. Keep the
    // workspace test bounded by using the artifact probes here.
    run_fast_smoke(smoke.to_str().unwrap(), &out_str);

    // Manifest honesty: the stamped target is this host, validated.
    let target = String::from_utf8(
        Command::new("rustc")
            .args(["-vV"])
            .output()
            .expect("rustc")
            .stdout,
    )
    .expect("utf8")
    .lines()
    .find_map(|l| l.strip_prefix("host: ").map(str::to_string))
    .expect("host triple");
    let entries: Vec<_> = std::fs::read_dir(&out)
        .expect("read out")
        .map(|e| e.expect("entry").file_name())
        .collect();
    assert!(
        entries
            .iter()
            .any(|n| n.to_string_lossy().ends_with(".tar.gz")),
        "tarballs present: {entries:?}"
    );
    // Target-stamped native tarball exists for THIS host only —
    // no other triple is claimed as validated.
    assert!(
        entries
            .iter()
            .any(|n| n.to_string_lossy().contains(&format!("-{target}.tar.gz"))),
        "native tarball stamped {target}: {entries:?}"
    );

    // Manifest honesty, read out of the artifact the run just shipped.
    // The staging copy is removed by the script's EXIT trap, and the
    // tarball is the thing that actually ships -- so this reads the
    // bytes an operator would receive, not an intermediate.
    //
    // The tarball's *filename* carrying the host proves the script saw
    // the right triple; only the manifest proves it said so, and only a
    // computed `validated` proves the flag was not simply asserted. That
    // is the claim the release doc makes -- "records the actual host
    // triple ... and refuses to stamp any other triple as validated" --
    // and nothing checked the second half of it.
    let native_tar = entries
        .iter()
        .map(|entry| out.join(entry))
        .find(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.contains(&target) && name.ends_with(".tar.gz"))
        })
        .expect("the native tarball for this host");
    let manifest_bytes = Command::new("tar")
        .args([
            "-xzf",
            native_tar.to_str().expect("utf8 tar path"),
            "-O",
            "./manifest.json",
        ])
        .output()
        .expect("tar reads the shipped manifest");
    assert!(
        manifest_bytes.status.success(),
        "the shipped tarball carries a manifest: {manifest_bytes:?}"
    );
    let native_manifest = Manifest::parse(&String::from_utf8(manifest_bytes.stdout).expect("utf8"))
        .expect("manifest parses");
    assert_eq!(
        native_manifest.string("target").as_deref(),
        Some(target.as_str()),
        "the manifest records the host triple this run actually stamped"
    );
    let validated = native_manifest.flag("validated");
    assert_eq!(
        validated,
        Some(target == VALIDATED_TARGET),
        "validated is computed from the host triple, not asserted: {target}"
    );

    std::fs::remove_dir_all(&out).ok();
}

/// The only target the release doc records as validated. Duplicated here
/// on purpose: a test that read it from the script under test would
/// agree with any change that script makes, which is the opposite of
/// pinning the claim.
const VALIDATED_TARGET: &str = "x86_64-unknown-linux-gnu";

/// One decoded manifest member: only what the script actually writes.
#[derive(Debug, PartialEq, Eq)]
enum Member {
    Text(String),
    Flag(bool),
}

/// A flat `"key": value` manifest, read without a JSON dependency. The
/// parser refuses anything it does not understand -- a nested object, an
/// array, a number -- rather than guessing, because a manifest this
/// gate cannot read is a manifest whose honesty it cannot check.
#[derive(Debug, PartialEq, Eq)]
struct Manifest {
    members: Vec<(String, Member)>,
}

impl Manifest {
    fn parse(text: &str) -> Result<Self, String> {
        let mut members = Vec::new();
        for line in text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('{') && !line.starts_with('}'))
        {
            let (key, value) = line
                .split_once(':')
                .ok_or_else(|| format!("manifest line is not a member: {line:?}"))?;
            let key = key.trim().trim_matches('"').to_string();
            let value = value.trim().trim_end_matches(',');
            let member = if value == "true" {
                Member::Flag(true)
            } else if value == "false" {
                Member::Flag(false)
            } else if let Some(inner) = value.strip_prefix('"') {
                Member::Text(inner.trim_end_matches('"').to_string())
            } else {
                return Err(format!(
                    "manifest value is neither a string nor a bool: {value:?}"
                ));
            };
            members.push((key, member));
        }
        Ok(Self { members })
    }

    fn string(&self, key: &str) -> Option<String> {
        self.members.iter().rev().find_map(|(name, member)| {
            (name == key).then(|| match member {
                Member::Text(text) => Some(text.clone()),
                Member::Flag(_) => None,
            })?
        })
    }

    fn flag(&self, key: &str) -> Option<bool> {
        self.members.iter().rev().find_map(|(name, member)| {
            (name == key).then(|| match member {
                Member::Flag(flag) => Some(*flag),
                Member::Text(_) => None,
            })?
        })
    }
}

#[test]
fn package_uses_cargos_guest_output_with_a_stale_artifact_present() {
    let _guard = lock_dist();
    let root = repo_root();
    // A component outside Cargo's reported build cannot be selected.
    let stale_dir = root.join("target/debug/build/zz-staleprobe/out");
    std::fs::create_dir_all(&stale_dir).expect("plant stale dir");
    std::fs::write(
        stale_dir.join("wisp-guest-fixture.wasm"),
        b"stale-fixture-not-a-component",
    )
    .expect("plant stale wasm");
    let out = std::env::temp_dir().join(format!(
        "wisp-dist-stale-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    std::fs::create_dir_all(&out).expect("temp out dir");
    let result = Command::new(root.join("dist/package.sh"))
        .arg(out.to_str().expect("utf8 temp dir"))
        .current_dir(&root)
        .output()
        .expect("run package.sh");
    let guest_name = format!("wisp-wasm-{}.tar.gz", env!("CARGO_PKG_VERSION"));
    let extract = Command::new("tar")
        .args(["-xOzf"])
        .arg(out.join(guest_name))
        .arg("./wisp-guest-fixture.wasm")
        .output()
        .expect("extract bundle member");
    let stale_preserved = stale_dir.join("wisp-guest-fixture.wasm").is_file();
    std::fs::remove_dir_all(stale_dir.parent().expect("plant parent")).ok();
    std::fs::remove_dir_all(&out).ok();
    assert!(
        result.status.success(),
        "packaging failed: {}\n{}",
        result.status,
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(
        stale_preserved,
        "packaging leaves other build outputs alone"
    );
    assert!(
        extract.status.success(),
        "{}",
        String::from_utf8_lossy(&extract.stderr)
    );
    assert!(extract.stdout.starts_with(b"\0asm\x0d\0\x01\0"));
}
