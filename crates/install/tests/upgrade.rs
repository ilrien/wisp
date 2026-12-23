//! EVE-44 gate: upgrade, rollback, pins, and packaging workflows.
//! Local fixtures only: system `tar`/`cargo`/`node`/`python3`
//! resolved through PATH (absolute paths passed in, the
//! operator-binary rule), temp dirs, no network, no publication.

use install::{InstallError, InstallOpts, InstallOutcome, Installer, UpgradeOpts};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Serializes every test in this binary (the EVE-33 rationale:
/// sibling-thread forks — cargo builds, tar, entry runs — inherit
/// the holder's lock fd, so parallel tests see phantom `Locked`
/// errors on their own private dirs).
static SERIAL: Mutex<()> = Mutex::new(());

fn workspace(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "wisp-upgrade-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn esc(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Absolute binary resolved through PATH (the operator-binary
/// rule: the library only accepts absolute paths).
fn find_binary(name: &str) -> PathBuf {
    let path = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return candidate;
        }
    }
    panic!("{name} not found in PATH");
}

/// Writes `files` plus `wisp-plugin.json` (with optional `build`
/// script and raw `extra` JSON fragment) into a fresh source dir.
fn make_source(
    root: &Path,
    tag: &str,
    name: &str,
    version: &str,
    files: &[(&str, &str)],
    build: Option<&str>,
    extra: Option<&str>,
) -> PathBuf {
    let dir = root.join(format!("src-{tag}"));
    std::fs::create_dir_all(&dir).unwrap();
    let mut entries = String::new();
    for (index, (rel, body)) in files.iter().enumerate() {
        let path = dir.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, body.as_bytes()).unwrap();
        if index > 0 {
            entries.push(',');
        }
        entries.push_str(&format!(
            "{{\"path\":{},\"sha256\":\"{}\"}}",
            esc(rel),
            sha256_hex(body.as_bytes())
        ));
    }
    let mut manifest = format!(
        "{{\"name\":{},\"version\":{},\"entry\":{},\"files\":[{entries}]",
        esc(name),
        esc(version),
        esc(files[0].0)
    );
    if let Some(script) = build {
        manifest.push_str(&format!(",\"build\":{{\"script\":{}}}", esc(script)));
    }
    if let Some(fragment) = extra {
        manifest.push(',');
        manifest.push_str(fragment);
    }
    manifest.push('}');
    std::fs::write(dir.join("wisp-plugin.json"), manifest.as_bytes()).unwrap();
    dir
}

fn make_tarball(root: &Path, tag: &str, src: &Path) -> PathBuf {
    let ball = root.join(format!("{tag}.tar.gz"));
    let status = std::process::Command::new(find_binary("tar"))
        .args([
            "-czf",
            &ball.to_string_lossy(),
            "-C",
            &src.to_string_lossy(),
            ".",
        ])
        .status()
        .expect("tar runs");
    assert!(status.success(), "tar packs {tag}");
    ball
}

fn tarball_sha(ball: &Path) -> String {
    sha256_hex(&std::fs::read(ball).unwrap())
}

fn opts(replace: bool) -> InstallOpts {
    InstallOpts {
        replace,
        fail_after_files: None,
    }
}

fn upgrade_opts() -> UpgradeOpts {
    UpgradeOpts {
        allow_downgrade: false,
        fail_after_files: None,
    }
}

fn open(dir: &Path) -> Installer {
    let (installer, report) = Installer::open(dir).expect("open works");
    assert!(report.discarded_staging.is_empty());
    assert!(report.restored_from_backup.is_empty());
    assert!(report.dropped_backup.is_empty());
    installer
}

fn installed_entry(plugins: &Path, name: &str, entry: &str) -> PathBuf {
    plugins.join(name).join(entry)
}

fn run_entry(exe: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new(exe)
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("run {}: {e}", exe.display()));
    assert!(output.status.success(), "entry {} runs", exe.display());
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

#[test]
fn prebuilt_install_and_entry_runs() {
    let _serial = SERIAL.lock().unwrap();
    let root = workspace("prebuilt");
    let plugins = root.join("plugins");
    let src = make_source(
        &root,
        "pre-v1",
        "pre",
        "1.0.0",
        &[("tool.sh", "#!/bin/sh\necho prebuilt-ok\n")],
        None,
        None,
    );
    let ball = make_tarball(&root, "pre-1.0.0", &src);
    let sha = tarball_sha(&ball);
    let mut installer = open(&plugins);
    let outcome = installer
        .install_prebuilt("pre", &ball, &sha, &find_binary("tar"), &opts(false))
        .expect("prebuilt installs");
    assert_eq!(
        outcome,
        InstallOutcome::Installed {
            version: "1.0.0".to_string()
        }
    );
    installer.enable("pre").expect("enable works");
    let out = run_entry(
        &find_binary("sh"),
        &[installed_entry(&plugins, "pre", "tool.sh")
            .to_str()
            .unwrap()],
    );
    assert_eq!(out, "prebuilt-ok");
}

/// Link entries never reach extraction: a symlink member (or a
/// directory symlink the manifest walk could traverse) is rejected
/// at listing time, before anything lands in scratch.
#[test]
#[cfg(unix)]
fn prebuilt_rejects_link_entries_before_extraction() {
    let _serial = SERIAL.lock().unwrap();
    let root = workspace("prebuilt-links");
    let plugins = root.join("plugins");
    let src = make_source(
        &root,
        "pre-links-v1",
        "pre",
        "1.0.0",
        &[("tool.sh", "#!/bin/sh\necho prebuilt-ok\n")],
        None,
        None,
    );
    std::os::unix::fs::symlink("/etc/hostname", src.join("evil-link")).unwrap();
    std::os::unix::fs::symlink("/tmp", src.join("evil-dir")).unwrap();
    let ball = make_tarball(&root, "pre-links-1.0.0", &src);
    let sha = tarball_sha(&ball);
    let mut installer = open(&plugins);
    let error = installer
        .install_prebuilt("pre", &ball, &sha, &find_binary("tar"), &opts(false))
        .expect_err("link entries rejected");
    let InstallError::Archive { reason, .. } = error else {
        panic!("link entries must fail as Archive");
    };
    assert!(
        reason.contains("not a file or directory"),
        "unexpected reason: {reason:?}"
    );
    drop(installer);
    open(&plugins);
}

#[test]
fn checksum_mismatch_preserves_previous() {
    let _serial = SERIAL.lock().unwrap();
    let root = workspace("mismatch");
    let plugins = root.join("plugins");
    // Working v1 underneath.
    let v1 = make_source(
        &root,
        "mm-v1",
        "mm",
        "1.0.0",
        &[("tool.sh", "#!/bin/sh\necho v1\n")],
        None,
        None,
    );
    let mut installer = open(&plugins);
    installer
        .install_local("mm", &v1, &opts(false))
        .expect("v1 installs");
    installer.enable("mm").expect("v1 enables");
    // v2 tarball whose manifest lies about a file hash.
    let v2dir = root.join("src-mm-v2");
    std::fs::create_dir_all(&v2dir).unwrap();
    std::fs::write(v2dir.join("tool.sh"), "#!/bin/sh\necho v2\n").unwrap();
    std::fs::write(
        v2dir.join("wisp-plugin.json"),
        format!(
            "{{\"name\":\"mm\",\"version\":\"2.0.0\",\"entry\":\"tool.sh\",\"files\":[{{\"path\":\"tool.sh\",\"sha256\":\"{}\"}}]}}",
            "0".repeat(64)
        ),
    )
    .unwrap();
    let ball = make_tarball(&root, "mm-2.0.0", &v2dir);
    let sha = tarball_sha(&ball);
    let err = installer
        .upgrade_prebuilt("mm", &ball, &sha, &find_binary("tar"), &upgrade_opts())
        .unwrap_err();
    assert!(
        matches!(err, InstallError::ChecksumMismatch { .. }),
        "file lie refused: {err:?}"
    );
    // Previous install byte-identical and still enabled.
    let status = installer.status("mm").expect("status works");
    assert_eq!(status.version, "1.0.0");
    assert!(status.enabled);
    let out = run_entry(
        &find_binary("sh"),
        &[installed_entry(&plugins, "mm", "tool.sh").to_str().unwrap()],
    );
    assert_eq!(out, "v1");
}

#[test]
fn tarball_sha_mismatch_preserves_previous() {
    let _serial = SERIAL.lock().unwrap();
    let root = workspace("ballsha");
    let plugins = root.join("plugins");
    let v1 = make_source(
        &root,
        "bs-v1",
        "bs",
        "1.0.0",
        &[("tool.sh", "#!/bin/sh\necho v1\n")],
        None,
        None,
    );
    let mut installer = open(&plugins);
    installer
        .install_local("bs", &v1, &opts(false))
        .expect("v1 installs");
    let v2 = make_source(
        &root,
        "bs-v2",
        "bs",
        "2.0.0",
        &[("tool.sh", "#!/bin/sh\necho v2\n")],
        None,
        None,
    );
    let ball = make_tarball(&root, "bs-2.0.0", &v2);
    let err = installer
        .upgrade_prebuilt(
            "bs",
            &ball,
            &"f".repeat(64),
            &find_binary("tar"),
            &upgrade_opts(),
        )
        .unwrap_err();
    assert!(
        matches!(err, InstallError::ChecksumMismatch { .. }),
        "tarball lie refused: {err:?}"
    );
    assert_eq!(installer.status("bs").expect("status").version, "1.0.0");
}

#[test]
fn incompatible_version_preserves_previous() {
    let _serial = SERIAL.lock().unwrap();
    let root = workspace("incompat");
    let plugins = root.join("plugins");
    let v1 = make_source(
        &root,
        "iv-v1",
        "iv",
        "1.0.0",
        &[("tool.sh", "#!/bin/sh\necho v1\n")],
        None,
        None,
    );
    let mut installer = open(&plugins);
    installer
        .install_local("iv", &v1, &opts(false))
        .expect("v1 installs");
    // v2 declares an unsupported manifest schema version.
    let v2 = make_source(
        &root,
        "iv-v2",
        "iv",
        "2.0.0",
        &[("tool.sh", "#!/bin/sh\necho v2\n")],
        None,
        Some("\"manifest_version\":999"),
    );
    let err = installer
        .upgrade_local("iv", &v2, &upgrade_opts())
        .unwrap_err();
    assert!(
        matches!(err, InstallError::Manifest { .. }),
        "schema refusal: {err:?}"
    );
    assert_eq!(installer.status("iv").expect("status").version, "1.0.0");
}

#[test]
fn downgrade_policy() {
    let _serial = SERIAL.lock().unwrap();
    let root = workspace("downgrade");
    let plugins = root.join("plugins");
    let v2 = make_source(
        &root,
        "dg-v2",
        "dg",
        "2.0.0",
        &[("tool.sh", "#!/bin/sh\necho v2\n")],
        None,
        None,
    );
    let v1 = make_source(
        &root,
        "dg-v1",
        "dg",
        "1.0.0",
        &[("tool.sh", "#!/bin/sh\necho v1\n")],
        None,
        None,
    );
    let mut installer = open(&plugins);
    installer
        .install_local("dg", &v2, &opts(false))
        .expect("v2 installs");
    let err = installer
        .upgrade_local("dg", &v1, &upgrade_opts())
        .unwrap_err();
    assert!(
        matches!(
            err,
            InstallError::DowngradeDenied {
                ref current,
                ref new,
                ..
            } if current == "2.0.0" && new == "1.0.0"
        ),
        "downgrade refused: {err:?}"
    );
    let forced = UpgradeOpts {
        allow_downgrade: true,
        fail_after_files: None,
    };
    let outcome = installer
        .upgrade_local("dg", &v1, &forced)
        .expect("forced downgrade works");
    assert_eq!(
        outcome,
        install::UpgradeOutcome::Upgraded {
            old_version: "2.0.0".to_string(),
            version: "1.0.0".to_string(),
        }
    );
}

#[test]
fn interrupted_upgrade_preserves_previous() {
    let _serial = SERIAL.lock().unwrap();
    let root = workspace("interrupted");
    let plugins = root.join("plugins");
    let v1 = make_source(
        &root,
        "iu-v1",
        "iu",
        "1.0.0",
        &[("tool.sh", "#!/bin/sh\necho v1\n")],
        None,
        None,
    );
    let v2 = make_source(
        &root,
        "iu-v2",
        "iu",
        "2.0.0",
        &[("tool.sh", "#!/bin/sh\necho v2\n")],
        None,
        None,
    );
    let mut installer = open(&plugins);
    installer
        .install_local("iu", &v1, &opts(false))
        .expect("v1 installs");
    installer.enable("iu").expect("v1 enables");
    // Crash rehearsal mid-stage: zero files copied.
    let crashed = UpgradeOpts {
        allow_downgrade: false,
        fail_after_files: Some(0),
    };
    let err = installer.upgrade_local("iu", &v2, &crashed).unwrap_err();
    assert!(
        matches!(err, InstallError::Io(_)),
        "interruption surfaces: {err:?}"
    );
    drop(installer);
    // Reopen sweeps leftovers; the previous install still works.
    let installer = open(&plugins);
    let status = installer.status("iu").expect("status works");
    assert_eq!(status.version, "1.0.0");
    assert!(status.enabled);
    let out = run_entry(
        &find_binary("sh"),
        &[installed_entry(&plugins, "iu", "tool.sh").to_str().unwrap()],
    );
    assert_eq!(out, "v1");
}

#[test]
fn pin_flow() {
    let _serial = SERIAL.lock().unwrap();
    let root = workspace("pin");
    let plugins = root.join("plugins");
    let v1 = make_source(
        &root,
        "pin-v1",
        "pin",
        "1.0.0",
        &[("tool.sh", "#!/bin/sh\necho v1\n")],
        None,
        None,
    );
    let v2 = make_source(
        &root,
        "pin-v2",
        "pin",
        "2.0.0",
        &[("tool.sh", "#!/bin/sh\necho v2\n")],
        None,
        None,
    );
    let mut installer = open(&plugins);
    installer
        .install_local("pin", &v1, &opts(false))
        .expect("v1 installs");
    installer.pin("pin", "1.0.0").expect("pin works");
    let err = installer
        .upgrade_local("pin", &v2, &upgrade_opts())
        .unwrap_err();
    assert!(
        matches!(
            err,
            InstallError::PinViolation {
                ref want,
                ref got,
                ..
            } if want == "1.0.0" && got == "2.0.0"
        ),
        "pin holds: {err:?}"
    );
    installer.unpin("pin").expect("unpin works");
    let outcome = installer
        .upgrade_local("pin", &v2, &upgrade_opts())
        .expect("upgrade after unpin works");
    assert_eq!(
        outcome,
        install::UpgradeOutcome::Upgraded {
            old_version: "1.0.0".to_string(),
            version: "2.0.0".to_string(),
        }
    );
}

#[test]
fn rollback_flow() {
    let _serial = SERIAL.lock().unwrap();
    let root = workspace("rollback");
    let plugins = root.join("plugins");
    let v1 = make_source(
        &root,
        "rb-v1",
        "rb",
        "1.0.0",
        &[("tool.sh", "#!/bin/sh\necho v1\n")],
        None,
        None,
    );
    let v2 = make_source(
        &root,
        "rb-v2",
        "rb",
        "2.0.0",
        &[("tool.sh", "#!/bin/sh\necho v2\n")],
        None,
        None,
    );
    let mut installer = open(&plugins);
    installer
        .install_local("rb", &v1, &opts(false))
        .expect("v1 installs");
    installer.enable("rb").expect("v1 enables");
    installer
        .upgrade_local("rb", &v2, &upgrade_opts())
        .expect("upgrade works");
    assert_eq!(installer.status("rb").expect("status").version, "2.0.0");
    let back = installer.rollback("rb").expect("rollback works");
    assert_eq!(
        back,
        install::RollbackOutcome::RolledBack {
            version: "1.0.0".to_string()
        }
    );
    // Enabled state survives the swap; the old entry runs again.
    let status = installer.status("rb").expect("status works");
    assert_eq!(status.version, "1.0.0");
    assert!(status.enabled);
    let out = run_entry(
        &find_binary("sh"),
        &[installed_entry(&plugins, "rb", "tool.sh").to_str().unwrap()],
    );
    assert_eq!(out, "v1");
    // One generation only: a second rollback toggles forward.
    let fwd = installer.rollback("rb").expect("second rollback works");
    assert_eq!(
        fwd,
        install::RollbackOutcome::RolledBack {
            version: "2.0.0".to_string()
        }
    );
}

/// A rollback toggles, and an upgrade supersedes the stale backup
/// instead of being refused.
///
/// The contract says a rollback toggles back and that "there is exactly
/// one generation of backup, never a history". Side A keeps exactly
/// that one generation across processes: the retained backup survives
/// `Installer::open`, so a fresh process can roll back — and the next
/// upgrade supersedes it (parks the current tree as the new backup)
/// instead of being refused by `StagingBusy`. The toggle's forward
/// tree is gone once an upgrade lands, which is how "never a
/// history" holds for real.
#[test]
fn a_rollback_arms_a_toggle_and_the_next_upgrade_supersedes_the_stale_backup() {
    let _serial = SERIAL.lock().unwrap();
    let root = workspace("rollback-one-generation");
    let plugins = root.join("plugins");
    let v1 = make_source(
        &root,
        "gen-v1",
        "gen",
        "1.0.0",
        &[("tool.sh", "#!/bin/sh\necho v1\n")],
        None,
        None,
    );
    let v2 = make_source(
        &root,
        "gen-v2",
        "gen",
        "2.0.0",
        &[("tool.sh", "#!/bin/sh\necho v2\n")],
        None,
        None,
    );
    let v3 = make_source(
        &root,
        "gen-v3",
        "gen",
        "3.0.0",
        &[("tool.sh", "#!/bin/sh\necho v3\n")],
        None,
        None,
    );
    let mut installer = open(&plugins);
    installer
        .install_local("gen", &v1, &opts(false))
        .expect("v1 installs");
    installer.enable("gen").expect("v1 enables");
    installer
        .upgrade_local("gen", &v2, &upgrade_opts())
        .expect("v2 upgrades");
    // Toggling back puts v1 in place and v2 behind it, ready for the
    // forward toggle.
    installer.rollback("gen").expect("rollback toggles back");
    assert_eq!(installer.status("gen").expect("status").version, "1.0.0");

    // The armed toggle does not block the next upgrade: installing
    // parks the current tree as the new backup, superseding the
    // stale one, so the toggle's reachable tree is gone for good.
    assert!(
        plugins.join(".backup").join("gen").is_dir(),
        "the rolled-back backup is retained, waiting for rollback or supersede"
    );
    assert_eq!(
        installer
            .upgrade_local("gen", &v3, &upgrade_opts())
            .expect("v3 upgrades over a retained backup"),
        install::UpgradeOutcome::Upgraded {
            old_version: "1.0.0".to_string(),
            version: "3.0.0".to_string()
        }
    );

    // Reopening leaves the new backup alone: v1 is one generation
    // back, and v2 exists nowhere in the store now.
    let (mut installer, report) = install::Installer::open(&plugins).expect("reopen works");
    assert!(
        report.dropped_backup.is_empty(),
        "nothing is dropped: the newest backup is retained"
    );
    assert!(
        plugins.join(".backup").join("gen").is_dir(),
        "the newest backup survives open"
    );
    assert_eq!(installer.status("gen").expect("status").version, "3.0.0");
    let back = installer.rollback("gen").expect("the backup rolls back");
    assert_eq!(
        back,
        install::RollbackOutcome::RolledBack {
            version: "1.0.0".to_string()
        },
        "the backup is the immediately previous tree, not the oldest one kept"
    );
    let out = run_entry(
        &find_binary("sh"),
        &[installed_entry(&plugins, "gen", "tool.sh")
            .to_str()
            .unwrap()],
    );
    assert_eq!(
        out, "v1",
        "the rolled-back tree is the one that runs, not a label"
    );
    // Toggling forward returns to what is current. There is no third
    // destination: v2 exists nowhere in the store now.
    let fwd = installer
        .rollback("gen")
        .expect("toggling forward still works");
    assert_eq!(
        fwd,
        install::RollbackOutcome::RolledBack {
            version: "3.0.0".to_string()
        }
    );
    let out = run_entry(
        &find_binary("sh"),
        &[installed_entry(&plugins, "gen", "tool.sh")
            .to_str()
            .unwrap()],
    );
    assert_eq!(out, "v3", "and forward lands on the current tree");
}

/// A rollback works in a different process than the one that
/// upgraded: the retained backup survives `Installer::open`, so a
/// fresh `Installer` on the same store can roll back to it.
#[test]
fn rollback_reaches_the_backup_left_by_an_earlier_process() {
    let _serial = SERIAL.lock().unwrap();
    let root = workspace("cross-process-rollback");
    let plugins = root.join("plugins");
    let v1 = make_source(
        &root,
        "x-v1",
        "x",
        "1.0.0",
        &[("tool.sh", "#!/bin/sh\necho v1\n")],
        None,
        None,
    );
    let v2 = make_source(
        &root,
        "x-v2",
        "x",
        "2.0.0",
        &[("tool.sh", "#!/bin/sh\necho v2\n")],
        None,
        None,
    );
    let mut first = open(&plugins);
    first
        .install_local("x", &v1, &opts(false))
        .expect("v1 installs");
    first
        .upgrade_local("x", &v2, &upgrade_opts())
        .expect("v2 upgrades");
    drop(first);

    // A fresh process reopens the store and rolls back — the
    // backup from the upgrade is still there, in the same place
    // the earlier process left it.
    let (mut second, report) = Installer::open(&plugins).expect("reopen works");
    assert!(
        report.dropped_backup.is_empty() && report.restored_from_backup.is_empty(),
        "open neither drops nor restores the retained backup: {report:?}"
    );
    let back = second
        .rollback("x")
        .expect("rollback across processes works");
    assert_eq!(
        back,
        install::RollbackOutcome::RolledBack {
            version: "1.0.0".to_string()
        }
    );
    assert_eq!(second.status("x").expect("status").version, "1.0.0");
    let out = run_entry(
        &find_binary("sh"),
        &[installed_entry(&plugins, "x", "tool.sh").to_str().unwrap()],
    );
    assert_eq!(out, "v1", "the rolled-back tree is the one that runs");
}

/// A refused or failed install never destroys the retained
/// backup: the supersede runs at the commit point, so
/// `AlreadyCurrent`, `Conflict`, and a staged `ChecksumMismatch`
/// after an upgrade all leave the backup in place and `rollback()`
/// still lands the previously upgraded-away version.
#[test]
fn refused_installs_keep_the_retained_backup_for_rollback() {
    let _serial = SERIAL.lock().unwrap();
    let root = workspace("refused-keeps-backup");
    let plugins = root.join("plugins");
    let v1 = make_source(
        &root,
        "rk-v1",
        "rk",
        "1.0.0",
        &[("tool.sh", "#!/bin/sh\necho v1\n")],
        None,
        None,
    );
    let v2 = make_source(
        &root,
        "rk-v2",
        "rk",
        "2.0.0",
        &[("tool.sh", "#!/bin/sh\necho v2\n")],
        None,
        None,
    );
    let mut installer = open(&plugins);
    installer
        .install_local("rk", &v1, &opts(false))
        .expect("v1 installs");
    installer
        .upgrade_local("rk", &v2, &upgrade_opts())
        .expect("v2 upgrades, retaining v1");
    assert!(plugins.join(".backup").join("rk").is_dir());

    let retained = || plugins.join(".backup").join("rk").is_dir();

    // No-op reinstall of the same version.
    assert_eq!(
        installer
            .install_local("rk", &v2, &opts(true))
            .expect("reinstall of v2 is a no-op"),
        InstallOutcome::AlreadyCurrent {
            version: "2.0.0".to_string()
        }
    );
    assert!(retained(), "AlreadyCurrent keeps the one-generation backup");

    // Different version without replace.
    let v3 = make_source(
        &root,
        "rk-v3",
        "rk",
        "3.0.0",
        &[("tool.sh", "#!/bin/sh\necho v3\n")],
        None,
        None,
    );
    let err = installer
        .install_local("rk", &v3, &opts(false))
        .unwrap_err();
    assert!(
        matches!(err, InstallError::Conflict { .. }),
        "replace:false over a different version conflicts: {err:?}"
    );
    assert!(retained(), "Conflict keeps the retained backup");

    // A staged checksum lie aborts before the commit point.
    let lyedir = root.join("src-rk-lye");
    std::fs::create_dir_all(&lyedir).unwrap();
    std::fs::write(lyedir.join("tool.sh"), "#!/bin/sh\necho v3\n").unwrap();
    std::fs::write(
        lyedir.join("wisp-plugin.json"),
        format!(
            "{{\"name\":\"rk\",\"version\":\"3.0.0\",\"entry\":\"tool.sh\",\"files\":[{{\"path\":\"tool.sh\",\"sha256\":\"{}\"}}]}}",
            "0".repeat(64)
        ),
    )
    .unwrap();
    let err = installer
        .install_local("rk", &lyedir, &opts(true))
        .unwrap_err();
    assert!(
        matches!(err, InstallError::ChecksumMismatch { .. }),
        "staged checksum lie refused: {err:?}"
    );
    assert!(retained(), "ChecksumMismatch keeps the retained backup");

    // Rollback still reaches v1.
    let back = installer
        .rollback("rk")
        .expect("rollback survives refused and failed installs");
    assert_eq!(
        back,
        install::RollbackOutcome::RolledBack {
            version: "1.0.0".to_string()
        }
    );
    assert_eq!(installer.status("rk").expect("status").version, "1.0.0");
    let out = run_entry(
        &find_binary("sh"),
        &[installed_entry(&plugins, "rk", "tool.sh").to_str().unwrap()],
    );
    assert_eq!(out, "v1", "the rolled-back v1 tree runs");
}

#[test]
fn rollback_unavailable_without_upgrade() {
    let _serial = SERIAL.lock().unwrap();
    let root = workspace("norollback");
    let plugins = root.join("plugins");
    let v1 = make_source(
        &root,
        "nr-v1",
        "nr",
        "1.0.0",
        &[("tool.sh", "#!/bin/sh\necho v1\n")],
        None,
        None,
    );
    let mut installer = open(&plugins);
    installer
        .install_local("nr", &v1, &opts(false))
        .expect("v1 installs");
    let err = installer.rollback("nr").unwrap_err();
    assert!(
        matches!(err, InstallError::RollbackUnavailable { .. }),
        "fresh installs keep no backup: {err:?}"
    );
}

#[test]
fn lifecycle_policy_across_upgrade_and_rollback() {
    let _serial = SERIAL.lock().unwrap();
    let root = workspace("lifecycle");
    let plugins = root.join("plugins");
    let v1 = make_source(
        &root,
        "lc-v1",
        "lc",
        "1.0.0",
        &[("tool.sh", "#!/bin/sh\necho v1\n")],
        Some("echo v1 > built.txt"),
        None,
    );
    let v2 = make_source(
        &root,
        "lc-v2",
        "lc",
        "2.0.0",
        &[("tool.sh", "#!/bin/sh\necho v2\n")],
        Some("echo v2 > built.txt"),
        None,
    );
    let mut installer = open(&plugins);
    installer
        .install_local("lc", &v1, &opts(false))
        .expect("v1 installs");
    // Declared-but-unapproved scripts block enablement.
    let pending = installer.enable("lc").unwrap_err();
    assert!(
        matches!(pending, InstallError::BuildPending { .. }),
        "enable waits for approval: {pending:?}"
    );
    installer.approve_build("lc").expect("approval runs v1");
    installer.enable("lc").expect("v1 enables after approval");
    // Upgrade voids approval: the new script must be approved.
    installer
        .upgrade_local("lc", &v2, &upgrade_opts())
        .expect("upgrade works");
    let pending = installer.enable("lc").unwrap_err();
    assert!(
        matches!(pending, InstallError::BuildPending { .. }),
        "upgrade voids approval: {pending:?}"
    );
    // Rollback restores the old approved+ran record verbatim.
    installer.rollback("lc").expect("rollback works");
    installer
        .enable("lc")
        .expect("rolled-back plugin enables without re-approval");
    let marker = std::fs::read_to_string(plugins.join("lc").join("built.txt")).expect("marker");
    assert_eq!(marker.trim(), "v1");
}

#[test]
fn uninstall_then_reinstall() {
    let _serial = SERIAL.lock().unwrap();
    let root = workspace("uninstall");
    let plugins = root.join("plugins");
    let a = make_source(
        &root,
        "un-a",
        "aaa",
        "1.0.0",
        &[("tool.sh", "#!/bin/sh\necho a\n")],
        None,
        None,
    );
    let b = make_source(
        &root,
        "un-b",
        "bbb",
        "1.0.0",
        &[("tool.sh", "#!/bin/sh\necho b\n")],
        None,
        None,
    );
    let mut installer = open(&plugins);
    installer
        .install_local("aaa", &a, &opts(false))
        .expect("aaa installs");
    installer
        .install_local("bbb", &b, &opts(false))
        .expect("bbb installs");
    installer.enable("aaa").expect("aaa enables");
    let removed = installer.remove("aaa").expect("remove works");
    assert_eq!(removed, install::RemoveOutcome::Removed);
    // The sibling is untouched; the same source reinstalls cleanly.
    assert_eq!(installer.status("bbb").expect("status").version, "1.0.0");
    installer
        .install_local("aaa", &a, &opts(false))
        .expect("reinstall works");
    assert_eq!(installer.status("aaa").expect("status").version, "1.0.0");
}

fn cargo_project(root: &Path, tag: &str, version: &str, greeting: &str) -> PathBuf {
    let dir = root.join(format!("cargo-{tag}"));
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("Cargo.toml"),
        format!("[package]\nname = \"frank\"\nversion = \"{version}\"\nedition = \"2021\"\n"),
    )
    .unwrap();
    std::fs::write(
        dir.join("src/main.rs"),
        format!("fn main() {{ println!(\"{greeting}\"); }}\n"),
    )
    .unwrap();
    let entry = "bin/frank";
    let cargo_toml = std::fs::read(dir.join("Cargo.toml")).unwrap();
    let main_rs = std::fs::read(dir.join("src/main.rs")).unwrap();
    let files = format!(
        "[{{\"path\":\"Cargo.toml\",\"sha256\":\"{}\"}},{{\"path\":\"src/main.rs\",\"sha256\":\"{}\"}}]",
        sha256_hex(&cargo_toml),
        sha256_hex(&main_rs)
    );
    std::fs::write(
        dir.join("wisp-plugin.json"),
        format!(
            "{{\"name\":\"frank\",\"version\":\"{version}\",\"entry\":\"{entry}\",\"files\":{files},\"cargo\":{{\"binary\":\"frank\"}}}}"
        ),
    )
    .unwrap();
    dir
}

#[test]
fn cargo_workflow_install_and_upgrade() {
    let _serial = SERIAL.lock().unwrap();
    let root = workspace("cargoflow");
    let plugins = root.join("plugins");
    let cargo = find_binary("cargo");
    let v1 = cargo_project(&root, "v1", "1.0.0", "cargo-plugin-ok");
    let v2 = cargo_project(&root, "v2", "2.0.0", "cargo-plugin-v2");
    let mut installer = open(&plugins);
    let outcome = installer
        .install_cargo("frank", &v1, &cargo, &opts(false))
        .expect("cargo install works");
    assert_eq!(
        outcome,
        InstallOutcome::Installed {
            version: "1.0.0".to_string()
        }
    );
    // The explicit build call is the lifecycle approval: enable is
    // immediate, and the built entry runs.
    installer.enable("frank").expect("enable works");
    let out = run_entry(&installed_entry(&plugins, "frank", "bin/frank"), &[]);
    assert_eq!(out, "cargo-plugin-ok");
    let outcome = installer
        .upgrade_cargo("frank", &v2, &cargo, &upgrade_opts())
        .expect("cargo upgrade works");
    assert_eq!(
        outcome,
        install::UpgradeOutcome::Upgraded {
            old_version: "1.0.0".to_string(),
            version: "2.0.0".to_string(),
        }
    );
    let out = run_entry(&installed_entry(&plugins, "frank", "bin/frank"), &[]);
    assert_eq!(out, "cargo-plugin-v2");
}

#[test]
fn script_workflows_python_and_node() {
    let _serial = SERIAL.lock().unwrap();
    let root = workspace("scripts");
    let plugins = root.join("plugins");
    let py = make_source(
        &root,
        "py-v1",
        "pyplug",
        "1.0.0",
        &[("main.py", "print(\"py-ok\")\n")],
        None,
        None,
    );
    let js = make_source(
        &root,
        "js-v1",
        "jsplug",
        "1.0.0",
        &[("main.js", "console.log(\"js-ok\");\n")],
        None,
        None,
    );
    let mut installer = open(&plugins);
    installer
        .install_local("pyplug", &py, &opts(false))
        .expect("python plugin installs");
    installer
        .install_local("jsplug", &js, &opts(false))
        .expect("node plugin installs");
    // No build step: enablement is immediate for script plugins.
    installer.enable("pyplug").expect("py enables");
    installer.enable("jsplug").expect("js enables");
    let py_out = run_entry(
        &find_binary("python3"),
        &[installed_entry(&plugins, "pyplug", "main.py")
            .to_str()
            .unwrap()],
    );
    assert_eq!(py_out, "py-ok");
    let js_out = run_entry(
        &find_binary("node"),
        &[installed_entry(&plugins, "jsplug", "main.js")
            .to_str()
            .unwrap()],
    );
    assert_eq!(js_out, "js-ok");
}

/// Staged tarball copies never litter staging: the private verified
/// copy is removed on success, on checksum mismatch, and on every
/// listing-gate rejection, so repeated installs cannot accumulate
/// `.tarball-*` files beside the scratch dirs.
#[test]
fn staged_tarball_copy_leaves_no_litter() {
    let _serial = SERIAL.lock().unwrap();
    let root = workspace("prebuilt-litter");
    let plugins = root.join("plugins");
    let src = make_source(
        &root,
        "pre-v1",
        "pre",
        "1.0.0",
        &[("tool.sh", "#!/bin/sh\necho ok\n")],
        None,
        None,
    );
    let ball = make_tarball(&root, "pre-1.0.0", &src);
    let sha = tarball_sha(&ball);
    let mut installer = open(&plugins);
    installer
        .install_prebuilt("pre", &ball, &sha, &find_binary("tar"), &opts(false))
        .expect("prebuilt installs");
    assert!(
        !has_tarball_litter(&plugins),
        "success removes the staged copy"
    );
    // Checksum mismatch exits inside staging: the copy goes with it.
    let bad = installer
        .install_prebuilt(
            "pre",
            &ball,
            &"0".repeat(64),
            &find_binary("tar"),
            &opts(true),
        )
        .expect_err("mismatch refused");
    assert!(
        matches!(bad, InstallError::ChecksumMismatch { .. }),
        "wrong hash refused: {bad:?}"
    );
    assert!(
        !has_tarball_litter(&plugins),
        "mismatch removes the staged copy"
    );
    drop(installer);
}

/// A listing-gate rejection also removes the staged copy: the link
/// entries fail after staging, so the copy must not survive them.
#[test]
#[cfg(unix)]
fn rejected_tarball_leaves_no_staged_copy() {
    let _serial = SERIAL.lock().unwrap();
    let root = workspace("prebuilt-litter-links");
    let plugins = root.join("plugins");
    let src = make_source(
        &root,
        "pre-links-v1",
        "pre",
        "1.0.0",
        &[("tool.sh", "#!/bin/sh\necho ok\n")],
        None,
        None,
    );
    std::os::unix::fs::symlink("/etc/hostname", src.join("evil-link")).unwrap();
    let ball = make_tarball(&root, "pre-links-1.0.0", &src);
    let sha = tarball_sha(&ball);
    let mut installer = open(&plugins);
    installer
        .install_prebuilt("pre", &ball, &sha, &find_binary("tar"), &opts(false))
        .expect_err("link entries rejected");
    assert!(
        !has_tarball_litter(&plugins),
        "gate rejection removes the staged copy"
    );
    drop(installer);
}

fn has_tarball_litter(plugins: &Path) -> bool {
    let staging = plugins.join(".staging");
    std::fs::read_dir(&staging)
        .expect("staging readable")
        .filter_map(|entry| entry.ok())
        .any(|entry| entry.file_name().to_string_lossy().starts_with(".tarball-"))
}
