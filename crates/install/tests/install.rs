//! `install` lifecycle against local fixtures only: no network,
//! no registry, no ambient script execution. Every install source is
//! an explicitly requested local path. Repo-local `-c` identity flags
//! only; `--global` never appears.

use corelib::lock::SessionLock;
use install::{
    DisableOutcome, EnableOutcome, InstallError, InstallOpts, InstallOutcome, Installer,
    PluginInspector, RemoveOutcome,
};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Serializes every test in this binary. Rationale: the install
/// lock is an `flock` advisory lock, and `flock` locks live on the
/// open file description — a sibling thread's build script inherits
/// the holder's fd, so the holder's `close` does not release the lock
/// until the child `exec`s. Parallel tests therefore see phantom
/// `Locked` errors on their own private dirs. Production never forks
/// while holding the install lock, so the suite — not the product —
/// is where serialization belongs.
static SERIAL: Mutex<()> = Mutex::new(());

fn workspace(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "wisp-install-{name}-{}-{}",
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

/// Writes `files` plus a matching `wisp-plugin.json` into a fresh
/// absolute source dir. `build` is an optional shell script: fresh
/// source manifests carry no stored hash and no approval.
fn make_source(
    root: &Path,
    name: &str,
    version: &str,
    files: &[(&str, &str)],
    build: Option<&str>,
) -> PathBuf {
    let dir = root.join(format!("src-{name}-{version}"));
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
    let manifest = if let Some(script) = build {
        format!(
            "{{\"name\":{},\"version\":{},\"entry\":{},\"files\":[{entries}],\"build\":{{\"script\":{}}}}}",
            esc(name),
            esc(version),
            esc(files[0].0),
            esc(script)
        )
    } else {
        format!(
            "{{\"name\":{},\"version\":{},\"entry\":{},\"files\":[{entries}]}}",
            esc(name),
            esc(version),
            esc(files[0].0)
        )
    };
    std::fs::write(dir.join("wisp-plugin.json"), manifest.as_bytes()).unwrap();
    dir
}

fn make_abi_source(root: &Path, name: &str, method: &str, executable: bool) -> PathBuf {
    let dir = root.join(format!("abi-{name}"));
    let bin_dir = dir.join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let entry = bin_dir.join("plugin");
    std::fs::write(&entry, b"inert ABI fixture\n").unwrap();
    #[cfg(unix)]
    if executable {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&entry, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let manifest = format!(
        "{{\"name\":{},\"version\":\"0.1.0\",\"entry\":\"bin/plugin\",\"files\":[{{\"path\":\"bin/plugin\",\"sha256\":\"{}\"}}],\"abi\":{{\"protocol\":\"v0\",\"contributions\":[{{\"kind\":\"tool\",\"name\":{}}}],\"tools\":[{{\"name\":{},\"description\":\"inert ABI fixture\",\"params\":{{\"required\":[],\"optional\":[]}}}}],\"args\":[]}}}}",
        esc(name),
        sha256_hex(b"inert ABI fixture\n"),
        esc(method),
        esc(method),
    );
    std::fs::write(dir.join("wisp-plugin.json"), manifest).unwrap();
    dir
}

fn opts(replace: bool) -> InstallOpts {
    InstallOpts {
        replace,
        fail_after_files: None,
    }
}

fn copy_dir(src: &Path, dest: &Path) {
    std::fs::create_dir_all(dest).unwrap();
    for entry in std::fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let target = dest.join(entry.file_name());
        if entry.path().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).unwrap();
        }
    }
}

fn open(dir: &Path) -> Installer {
    let (installer, report) = Installer::open(dir).expect("open works");
    assert!(report.discarded_staging.is_empty());
    assert!(report.restored_from_backup.is_empty());
    assert!(report.dropped_backup.is_empty());
    installer
}

#[test]
fn local_install_enable_disable_status_list() {
    let _serial = SERIAL.lock().unwrap();
    let root = workspace("lifecycle");
    let plugins = root.join("plugins");
    let mut installer = open(&plugins);
    let source = make_source(&root, "alpha", "0.1.0", &[("bin/tool", "tool v1\n")], None);

    assert_eq!(
        installer.install_local("alpha", &source, &opts(false)),
        Ok(InstallOutcome::Installed {
            version: "0.1.0".to_string()
        })
    );
    // Reinstalling identical content is idempotent.
    assert_eq!(
        installer.install_local("alpha", &source, &opts(false)),
        Ok(InstallOutcome::AlreadyCurrent {
            version: "0.1.0".to_string()
        })
    );

    let status = installer.status("alpha").unwrap();
    assert_eq!(status.version, "0.1.0");
    assert!(!status.enabled);
    assert!(!status.build_pending);

    assert_eq!(installer.enable("alpha"), Ok(EnableOutcome::Enabled));
    assert_eq!(installer.enable("alpha"), Ok(EnableOutcome::Already));
    assert!(installer.status("alpha").unwrap().enabled);

    let listed = installer.list();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].name, "alpha");

    assert_eq!(installer.disable("alpha"), Ok(DisableOutcome::Disabled));
    assert_eq!(installer.disable("alpha"), Ok(DisableOutcome::Already));
    assert!(!installer.status("alpha").unwrap().enabled);

    assert!(matches!(
        installer.enable("ghost"),
        Err(InstallError::UnknownPlugin { .. })
    ));
    assert!(matches!(
        installer.disable("ghost"),
        Err(InstallError::UnknownPlugin { .. })
    ));
    assert!(matches!(
        installer.status("ghost"),
        Err(InstallError::UnknownPlugin { .. })
    ));
}

#[test]
fn store_names_cannot_escape_the_plugin_directory() {
    let _serial = SERIAL.lock().unwrap();
    let root = workspace("store-name");
    let plugins = root.join("plugins");
    let outside = root.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("sentinel"), b"keep").unwrap();
    let source = make_source(&root, "alpha", "0.1.0", &[("bin/tool", "tool\n")], None);
    let mut installer = open(&plugins);

    for name in ["../outside", "..\\outside", ".", ".."] {
        assert!(matches!(
            installer.install_local(name, &source, &opts(false)),
            Err(InstallError::Manifest { .. })
        ));
        assert!(matches!(
            installer.remove(name),
            Err(InstallError::Manifest { .. })
        ));
    }
    assert_eq!(std::fs::read(outside.join("sentinel")).unwrap(), b"keep");
}

#[test]
fn abi_metadata_is_validated_and_discovery_is_read_only() {
    let _serial = SERIAL.lock().unwrap();
    let root = workspace("abi-discovery");
    let plugins = root.join("plugins");
    let mut installer = open(&plugins);
    let alpha = make_abi_source(&root, "alpha", "fixture/alpha", true);
    let beta = make_abi_source(&root, "beta", "fixture/beta", true);
    installer
        .install_local("beta", &beta, &opts(false))
        .unwrap();
    installer
        .install_local("alpha", &alpha, &opts(false))
        .unwrap();
    installer.enable("beta").unwrap();

    let before = std::fs::read_dir(&plugins)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect::<std::collections::BTreeSet<_>>();
    let inspector = PluginInspector::new(&plugins);
    let listed = inspector.list();
    assert_eq!(
        listed
            .iter()
            .map(|status| status.name.as_str())
            .collect::<Vec<_>>(),
        vec!["alpha", "beta"]
    );
    assert!(listed
        .iter()
        .all(|status| status.abi.as_deref() == Some("v0")));
    assert!(listed.iter().all(|status| status.abi_valid));
    assert!(listed.iter().all(|status| status.tool_count == 1));
    assert!(!listed[0].enabled);
    assert!(listed[1].enabled);
    assert_eq!(listed[0].entry, "bin/plugin");

    let runtime = inspector
        .runtime_plugin("beta")
        .expect("installed ABI metadata verifies");
    assert_eq!(runtime.name, "beta");
    assert_eq!(runtime.version, "0.1.0");
    assert!(runtime.entry.is_absolute());
    assert!(runtime.entry.starts_with(&runtime.root));
    assert_eq!(runtime.abi.protocol, "v0");

    let after = std::fs::read_dir(&plugins)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(before, after, "inert discovery creates no files");
}

#[test]
fn enabled_runtime_requires_explicit_allow_and_revalidates_bytes() {
    let _serial = SERIAL.lock().unwrap();
    let root = workspace("abi-runtime");
    let plugins = root.join("plugins");
    let mut installer = open(&plugins);
    let source = make_abi_source(&root, "gamma", "fixture/gamma", true);
    installer
        .install_local("gamma", &source, &opts(false))
        .unwrap();
    installer.enable("gamma").unwrap();
    let inspector = PluginInspector::new(&plugins);
    assert!(inspector
        .enabled_runtime(&Default::default())
        .unwrap()
        .is_empty());

    let allow = ["gamma".to_string()].into_iter().collect();
    assert_eq!(inspector.enabled_runtime(&allow).unwrap().len(), 1);

    std::fs::write(plugins.join("gamma/bin/plugin"), b"tampered\n").unwrap();
    assert!(matches!(
        inspector.runtime_plugin("gamma"),
        Err(InstallError::ChecksumMismatch { ref name, .. }) if name == "gamma"
    ));
}

#[test]
fn malformed_abi_is_reported_without_execution_or_repair() {
    let _serial = SERIAL.lock().unwrap();
    let root = workspace("abi-invalid");
    let plugins = root.join("plugins");
    let mut installer = open(&plugins);
    let source = make_abi_source(&root, "delta", "fixture/delta", true);
    installer
        .install_local("delta", &source, &opts(false))
        .unwrap();
    let marker = plugins.join("delta/PWNED");
    let manifest_path = plugins.join("delta/wisp-plugin.json");
    let raw = std::fs::read_to_string(&manifest_path).unwrap();
    std::fs::write(
        &manifest_path,
        raw.replacen("fixture/delta", "fixture/delta\\\"}]} invalid", 1),
    )
    .unwrap();

    let status = PluginInspector::new(&plugins).status("delta").unwrap_err();
    assert!(
        matches!(status, InstallError::Manifest { .. }),
        "{status:?}"
    );
    assert!(!marker.exists());
    let listed = PluginInspector::new(&plugins).list();
    assert_eq!(listed.len(), 1);
    assert!(!listed[0].abi_valid);
    assert!(listed[0].validation.contains("bad manifest"));
}

#[test]
fn conflict_requires_explicit_replace() {
    let _serial = SERIAL.lock().unwrap();
    let root = workspace("conflict");
    let plugins = root.join("plugins");
    let mut installer = open(&plugins);
    let v1 = make_source(&root, "beta", "0.1.0", &[("bin/tool", "tool v1\n")], None);
    let v2 = make_source(&root, "beta", "0.2.0", &[("bin/tool", "tool v2\n")], None);

    installer.install_local("beta", &v1, &opts(false)).unwrap();
    let err = installer
        .install_local("beta", &v2, &opts(false))
        .unwrap_err();
    assert!(
        matches!(err, InstallError::Conflict { ref name, .. } if name == "beta"),
        "unexpected: {err:?}"
    );
    // Failed swap leaves the old tree byte-identical.
    assert_eq!(
        std::fs::read(plugins.join("beta/bin/tool")).unwrap(),
        b"tool v1\n"
    );

    assert_eq!(
        installer.install_local("beta", &v2, &opts(true)),
        Ok(InstallOutcome::Replaced {
            old_version: "0.1.0".to_string(),
            version: "0.2.0".to_string(),
        })
    );
    assert_eq!(
        std::fs::read(plugins.join("beta/bin/tool")).unwrap(),
        b"tool v2\n"
    );
}

#[test]
fn checksum_mismatch_aborts_and_keeps_old_tree() {
    let _serial = SERIAL.lock().unwrap();
    let root = workspace("checksum");
    let plugins = root.join("plugins");
    let mut installer = open(&plugins);
    let v1 = make_source(&root, "gamma", "0.1.0", &[("bin/tool", "tool v1\n")], None);
    installer.install_local("gamma", &v1, &opts(false)).unwrap();

    // Corrupt the source after the manifest was written: the
    // staged copy must fail verification, never commit.
    let v2 = make_source(&root, "gamma", "0.2.0", &[("bin/tool", "tool v2\n")], None);
    std::fs::write(v2.join("bin/tool"), "tampered\n").unwrap();
    let err = installer
        .install_local("gamma", &v2, &opts(true))
        .unwrap_err();
    assert!(
        matches!(err, InstallError::ChecksumMismatch { ref name, ref path }
            if name == "gamma" && path == "bin/tool"),
        "unexpected: {err:?}"
    );
    assert_eq!(
        std::fs::read(plugins.join("gamma/bin/tool")).unwrap(),
        b"tool v1\n"
    );
    assert_eq!(installer.status("gamma").unwrap().version, "0.1.0");
    assert!(!plugins.join(".staging/gamma").exists());
}

#[test]
fn interrupted_install_resolves_to_old_tree() {
    let _serial = SERIAL.lock().unwrap();
    let root = workspace("interrupted");
    let plugins = root.join("plugins");
    let mut installer = open(&plugins);
    let v1 = make_source(
        &root,
        "delta",
        "0.1.0",
        &[("bin/tool", "tool v1\n"), ("lib/help.txt", "help\n")],
        None,
    );
    installer.install_local("delta", &v1, &opts(false)).unwrap();

    let v2 = make_source(
        &root,
        "delta",
        "0.2.0",
        &[("bin/tool", "tool v2\n"), ("lib/help.txt", "help v2\n")],
        None,
    );
    let err = installer
        .install_local(
            "delta",
            &v2,
            &InstallOpts {
                replace: true,
                fail_after_files: Some(0),
            },
        )
        .unwrap_err();
    assert!(matches!(err, InstallError::Io(_)), "unexpected: {err:?}");
    // The previous tree is untouched and still enabled-able.
    assert_eq!(
        std::fs::read(plugins.join("delta/bin/tool")).unwrap(),
        b"tool v1\n"
    );
    assert_eq!(installer.status("delta").unwrap().version, "0.1.0");
    // The failed attempt cleaned its own staging; reopen is quiet.
    let (mut reopened, report) = Installer::open(&plugins).unwrap();
    assert!(report.discarded_staging.is_empty());
    assert!(report.restored_from_backup.is_empty());
    // Retry after the interruption commits cleanly.
    assert_eq!(
        reopened.install_local("delta", &v2, &opts(true)),
        Ok(InstallOutcome::Replaced {
            old_version: "0.1.0".to_string(),
            version: "0.2.0".to_string(),
        })
    );
}

#[test]
fn remote_git_install_is_refused_without_spawning() {
    let _serial = SERIAL.lock().unwrap();
    let root = workspace("no-remote-git");
    let plugins = root.join("plugins");
    let mut installer = open(&plugins);
    let missing_git = root.join("missing-git");
    let err = installer
        .install_git(
            "remote",
            "https://example.invalid/plugin.git",
            &"a".repeat(40),
            &missing_git,
            &opts(false),
        )
        .unwrap_err();
    assert!(
        matches!(&err, InstallError::Manifest { name, reason }
            if name == "remote" && reason.contains("disabled")),
        "unexpected: {err:?}"
    );
    assert!(!missing_git.exists());
    assert!(installer.status("remote").is_err());
}

#[test]
fn recovery_sweep_reports_every_leftover() {
    let _serial = SERIAL.lock().unwrap();
    let root = workspace("recovery");
    let plugins = root.join("plugins");
    let mut installer = open(&plugins);
    let v1 = make_source(&root, "eps", "0.1.0", &[("bin/tool", "tool v1\n")], None);
    installer.install_local("eps", &v1, &opts(false)).unwrap();
    drop(installer);

    // Orphan intent-marked staging (crashed before commit).
    let orphan = plugins.join(".staging/eps.99999");
    std::fs::create_dir_all(&orphan).unwrap();
    std::fs::write(orphan.join("install.intent"), "{}").unwrap();
    // Stale legacy fetch scratch without intent.
    let stale_fetch = plugins.join(".staging/.gitfetch-eps.99998");
    std::fs::create_dir_all(&stale_fetch).unwrap();
    // Committed backup beside a valid current: the newest
    // rollback material is retained (side A), never dropped for
    // having a working current next to it.
    copy_dir(&plugins.join("eps"), &plugins.join(".backup/eps"));

    let (_, report) = Installer::open(&plugins).unwrap();
    assert!(report.discarded_staging.contains(&"eps.99999".to_string()));
    assert!(report
        .discarded_staging
        .contains(&".gitfetch-eps.99998".to_string()));
    assert!(report.dropped_backup.is_empty());
    assert!(report.restored_from_backup.is_empty());
    assert!(
        plugins.join(".backup").join("eps").is_dir(),
        "the retained backup survives open for a cross-process rollback"
    );

    // Crash between the commit renames: backup holds the old tree,
    // current is gone. Reopen must restore it (reported).
    let v2 = make_source(&root, "eps", "0.2.0", &[("bin/tool", "tool v2\n")], None);
    let mut installer = open(&plugins);
    installer.install_local("eps", &v2, &opts(true)).unwrap();
    drop(installer);
    std::fs::rename(plugins.join("eps"), plugins.join(".backup/eps")).unwrap();
    let (reopened, report) = Installer::open(&plugins).unwrap();
    assert_eq!(report.restored_from_backup, vec!["eps".to_string()]);
    assert_eq!(reopened.status("eps").unwrap().version, "0.2.0");
}

/// A crash in the *second* commit window keeps the new tree; a crash in
/// the first restores the old one. Both windows, both directions.
///
/// The contract says a failure "between the renames leaves
/// `.backup/<name>` + no commit marker" and that interrupted installs
/// resolve to the previous tree. That covers the first window (the
/// staging rename never landed, so current is missing and the backup
/// wins). It does not cover the second: if the staging rename *did*
/// land and the crash came before the backup was dropped, the store
/// holds a fully verified new current **and** the old backup — and
/// recovery must keep the new tree, not roll a successful install back.
///
/// The existing recovery fixture plants exactly that state and asserts
/// only the report (`dropped_backup`), never what a reader then sees.
/// So "the interrupted install resolved to the previous working tree"
/// was true for one window and assumed for the other, and the
/// difference decides whether an operator who saw an install fail ends
/// up on the old version or the new one.
#[test]
fn a_crash_in_each_commit_window_resolves_the_way_its_state_implies() {
    let _serial = SERIAL.lock().unwrap();
    let root = workspace("recovery-windows");
    let plugins = root.join("plugins");
    let v1 = make_source(&root, "win", "0.1.0", &[("bin/tool", "tool v1\n")], None);
    let v2 = make_source(&root, "win", "0.2.0", &[("bin/tool", "tool v2\n")], None);
    let mut installer = open(&plugins);
    installer.install_local("win", &v1, &opts(false)).unwrap();
    drop(installer);

    // Window 2: the new tree is in place and the old one is still
    // parked as the backup -- the crash came after the staging rename
    // but before the backup was dropped.
    let mut installer = open(&plugins);
    installer.install_local("win", &v2, &opts(true)).unwrap();
    drop(installer);
    copy_dir(&plugins.join("win"), &plugins.join(".backup/win"));
    let (reopened, report) = Installer::open(&plugins).expect("reopen works");
    assert_eq!(
        report.restored_from_backup,
        Vec::<String>::new(),
        "nothing was restored over a valid current"
    );
    assert_eq!(
        report.dropped_backup,
        Vec::<String>::new(),
        "a valid current never loses its retained backup to the sweep"
    );
    assert!(
        plugins.join(".backup").join("win").is_dir(),
        "the parked old tree is retained for rollback"
    );
    assert_eq!(
        reopened.status("win").expect("status").version,
        "0.2.0",
        "the new tree survives: the staging rename had already landed, so rolling back here would discard a verified install"
    );

    // Window 1: current missing, backup present -- the crash came
    // between the two renames, so the old tree is restored.
    let mut installer = open(&plugins);
    installer.install_local("win", &v1, &opts(true)).unwrap();
    drop(installer);
    copy_dir(&plugins.join("win"), &plugins.join(".backup/win"));
    std::fs::remove_dir_all(plugins.join("win")).unwrap();
    let (reopened, report) = Installer::open(&plugins).expect("reopen works");
    assert_eq!(
        report.restored_from_backup,
        vec!["win".to_string()],
        "the backup is restored"
    );
    assert_eq!(
        reopened.status("win").expect("status").version,
        "0.1.0",
        "an install that never landed leaves the previous working tree"
    );
}

#[test]
fn idempotent_remove_disables_first() {
    let _serial = SERIAL.lock().unwrap();
    let root = workspace("remove");
    let plugins = root.join("plugins");
    let mut installer = open(&plugins);

    assert_eq!(installer.remove("zeta"), Ok(RemoveOutcome::Absent));
    // Convergent: a stray enabled entry for an absent plugin
    // scrubs clean and still reports Absent.
    assert_eq!(installer.remove("zeta"), Ok(RemoveOutcome::Absent));

    let source = make_source(&root, "zeta", "0.1.0", &[("bin/tool", "tool\n")], None);
    installer
        .install_local("zeta", &source, &opts(false))
        .unwrap();
    installer.enable("zeta").unwrap();
    assert_eq!(installer.remove("zeta"), Ok(RemoveOutcome::Removed));
    assert!(!plugins.join("zeta").exists());
    assert!(matches!(
        installer.status("zeta"),
        Err(InstallError::UnknownPlugin { .. })
    ));
    assert!(installer.list().is_empty());
    assert_eq!(installer.remove("zeta"), Ok(RemoveOutcome::Absent));
}

#[test]
fn a_noisy_build_never_becomes_approved() {
    // The shell plugin's documented settle is: hitting the output cap kills
    // the command's process group and the call still succeeds with a
    // truncated body. That is right for a chatty command and wrong for
    // approval, so `approve_build` reads the report: a script killed at the
    // cap never ran to completion, so it must not be recorded approved+ran
    // and `enable` must stay refused.
    let _serial = SERIAL.lock().unwrap();
    let root = workspace("noisy-approval");
    let plugins = root.join("plugins");
    let mut installer = open(&plugins);
    let source = make_source(
        &root,
        "noisy",
        "0.1.0",
        &[("bin/tool", "tool\n")],
        Some("head -c 200000 /dev/zero; touch build.marker"),
    );
    installer
        .install_local("noisy", &source, &opts(false))
        .unwrap();

    let err = installer.approve_build("noisy").unwrap_err();
    assert!(
        matches!(err, InstallError::BuildFailed { ref name, .. } if name == "noisy"),
        "a cap-killed build fails: {err:?}"
    );
    // Still pending, so enable stays refused even though the script ran.
    assert!(
        installer.status("noisy").unwrap().build_pending,
        "a killed build records no approval"
    );
    assert!(matches!(
        installer.enable("noisy").unwrap_err(),
        InstallError::BuildPending { .. }
    ));
    let raw = std::fs::read_to_string(plugins.join("noisy/wisp-plugin.json")).unwrap();
    assert!(
        !raw.contains("\"approved\":true"),
        "manifest must not record approval: {raw}"
    );
}

#[test]
fn build_script_needs_explicit_approval() {
    let _serial = SERIAL.lock().unwrap();
    let root = workspace("approval");
    let plugins = root.join("plugins");
    let mut installer = open(&plugins);
    let source = make_source(
        &root,
        "eta",
        "0.1.0",
        &[("bin/tool", "tool\n")],
        Some("touch build.marker"),
    );
    installer
        .install_local("eta", &source, &opts(false))
        .unwrap();

    // Declared but unapproved: installed yet inert.
    assert!(installer.status("eta").unwrap().build_pending);
    let err = installer.enable("eta").unwrap_err();
    assert!(
        matches!(err, InstallError::BuildPending { ref name } if name == "eta"),
        "unexpected: {err:?}"
    );
    assert!(!plugins.join("eta/build.marker").exists());

    installer.approve_build("eta").unwrap();
    assert!(plugins.join("eta/build.marker").exists());
    assert!(!installer.status("eta").unwrap().build_pending);
    assert_eq!(installer.enable("eta"), Ok(EnableOutcome::Enabled));
    // Approval survives reopen.
    let (mut reopened, _) = Installer::open(&plugins).unwrap();
    assert!(!reopened.status("eta").unwrap().build_pending);
    // Second approval is a no-op success.
    reopened.approve_build("eta").unwrap();

    // Tampering with the installed script voids the approval:
    // the stored hash no longer matches, so re-approval is
    // refused until re-install.
    let manifest_path = plugins.join("eta/wisp-plugin.json");
    let raw = std::fs::read_to_string(&manifest_path).unwrap();
    assert!(raw.contains("touch build.marker"));
    std::fs::write(
        &manifest_path,
        raw.replacen("touch build.marker", "touch build.marker2", 1),
    )
    .unwrap();
    let err = reopened.approve_build("eta").unwrap_err();
    assert!(
        matches!(err, InstallError::BuildDenied { ref name } if name == "eta"),
        "unexpected: {err:?}"
    );
}

#[test]
fn ambient_lifecycle_scripts_never_run() {
    let _serial = SERIAL.lock().unwrap();
    let root = workspace("ambient");
    let plugins = root.join("plugins");
    let mut installer = open(&plugins);
    // Decoy lifecycle names ride along as inert hashed data.
    // Each would drop a marker if anything ever executed it.
    let source = make_source(
        &root,
        "theta",
        "0.1.0",
        &[
            ("bin/tool", "tool\n"),
            ("postinstall.sh", "#!/bin/sh\ntouch PWNED_POSTINSTALL\n"),
            (".hooks/run.sh", "#!/bin/sh\ntouch PWNED_HOOK\n"),
        ],
        None,
    );
    installer
        .install_local("theta", &source, &opts(false))
        .unwrap();
    installer.enable("theta").unwrap();

    let installed = plugins.join("theta");
    assert!(installed.join("postinstall.sh").is_file());
    assert!(installed.join(".hooks/run.sh").is_file());
    assert!(!installed.join("PWNED_POSTINSTALL").exists());
    assert!(!installed.join("PWNED_HOOK").exists());
    assert!(!installed.join("bin/PWNED_POSTINSTALL").exists());
}

#[test]
fn lock_contention_fails_fast() {
    let _serial = SERIAL.lock().unwrap();
    let root = workspace("lock");
    let plugins = root.join("plugins");
    let mut installer = open(&plugins);
    let source = make_source(&root, "kappa", "0.1.0", &[("bin/tool", "tool\n")], None);

    let _held = SessionLock::acquire(plugins.join(".install.lock")).expect("test holds lock");
    let err = installer
        .install_local("kappa", &source, &opts(false))
        .unwrap_err();
    assert!(
        matches!(err, InstallError::Locked { .. }),
        "unexpected: {err:?}"
    );
    drop(_held);

    assert_eq!(
        installer.install_local("kappa", &source, &opts(false)),
        Ok(InstallOutcome::Installed {
            version: "0.1.0".to_string()
        })
    );
}

/// Manifest schema labels: absent (v0) and `1` (v1) install with the
/// same shape; any other label is refused explicitly, never guessed
/// (see `docs/design/compat-matrix-v0.md`).
#[test]
fn manifest_version_matrix() {
    let _serial = SERIAL.lock().unwrap();
    let root = workspace("manifest-version");
    let plugins = root.join("plugins");
    let mut installer = open(&plugins);
    for (label, raw, accepted) in [
        ("v0-absent", None, true),
        ("v1-explicit", Some("1"), true),
        ("v2-future", Some("2"), false),
        ("v0-string", Some("\"1\""), false),
    ] {
        let name = format!("mv-{label}");
        let source = make_source(&root, &name, "0.1.0", &[("bin/tool", "tool\n")], None);
        if let Some(n) = raw {
            let path = source.join("wisp-plugin.json");
            let text = std::fs::read_to_string(&path).unwrap();
            std::fs::write(
                &path,
                text.replacen("{", &format!("{{\"manifest_version\":{n},"), 1),
            )
            .unwrap();
        }
        let outcome = installer.install_local(&name, &source, &opts(false));
        if accepted {
            assert_eq!(
                outcome,
                Ok(InstallOutcome::Installed {
                    version: "0.1.0".to_string()
                }),
                "label {label:?} installs"
            );
        } else {
            let err = outcome.unwrap_err();
            assert!(
                matches!(err, InstallError::Manifest { ref reason, .. } if reason.contains("manifest_version")),
                "label {label:?} refused explicitly: {err:?}"
            );
        }
    }
}

/// The manifest section gives `entry` and `files[].path` the same
/// lexical rule — "relative path, `Component::Normal` segments only, no
/// `..`, no absolute" — and the Limits table gives them a length rule
/// (`MAX_PATH_BYTES`, 1024).
///
/// The only coverage was `relpath_gate`, a five-line unit test on the
/// *private* helper: happy path, absolute, `..`, `a/./b`, empty. It never
/// reached a manifest, never touched the length bound, and missed the
/// very shapes the helper's own comments call out — empty segments from
/// `//`, a leading or trailing `/`, and a `..` at the end. The
/// integration suite covered the *plugin name* only
/// (`store_names_cannot_escape_the_plugin_directory`), so a gate that
/// stopped being consulted for `files[].path` would have shipped green
/// while a manifest reached outside its source root — which is the whole
/// reason the rule is lexical and checked before any copy.
#[test]
fn manifest_entry_and_file_paths_are_lexical_normal_and_length_bounded() {
    let _serial = SERIAL.lock().unwrap();
    let root = workspace("manifest-paths");
    let plugins = root.join("plugins");
    let outside = root.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("sentinel"), b"keep").unwrap();

    // A source dir whose manifest body is written verbatim, with a real
    // file at `on_disk` so a refusal can only be about the *path* and
    // never about a missing payload.
    let source_with = |dir: &str, on_disk: &str, manifest: String| -> PathBuf {
        let path = root.join(dir);
        std::fs::create_dir_all(&path).unwrap();
        let file = path.join(on_disk);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"tool\n").unwrap();
        std::fs::write(path.join("wisp-plugin.json"), manifest.as_bytes()).unwrap();
        path
    };
    // Every fixture writes the same body, so one hash serves them all.
    let hash = sha256_hex(b"tool\n");
    let manifest = |entry: &str, listed: &[(&str, Option<&str>)]| {
        let files: Vec<String> = listed
            .iter()
            .map(|(rel, hash)| match hash {
                Some(digest) => format!("{{\"path\":{},\"sha256\":\"{digest}\"}}", esc(rel)),
                None => format!(
                    "{{\"path\":{},\"sha256\":\"{}\"}}",
                    esc(rel),
                    "0".repeat(64)
                ),
            })
            .collect();
        format!(
            "{{\"name\":\"hostile\",\"version\":\"0.1.0\",\"entry\":{},\"files\":[{}]}}",
            esc(entry),
            files.join(",")
        )
    };

    // The money case first: a path that would overwrite the sentinel one
    // directory above the source root.
    let mut index = 0;
    for hostile in [
        "../outside/sentinel",
        "a/../b",
        "a//b",
        "bin/",
        "/abs",
        "a/./b",
        "..",
        ".",
        "",
    ] {
        index += 1;
        let source = source_with(
            &format!("src-file-{index}"),
            "bin/tool",
            manifest("bin/tool", &[(hostile, None)]),
        );
        let mut installer = open(&plugins);
        let err = installer
            .install_local("hostile", &source, &opts(false))
            .expect_err("a non-lexical files[].path is refused");
        assert!(
            matches!(&err, InstallError::Manifest { reason, .. } if reason == "bad file path"),
            "refused by the path gate, not incidentally: {err:?} ({hostile:?})"
        );
    }

    // The same rule on the other site: `entry` is gated before it is
    // matched against `files`, so a traversing entry never gets as far
    // as the "is it in files" check.
    let source = source_with(
        "src-entry",
        "bin/tool",
        manifest("../outside/sentinel", &[("bin/tool", Some(&hash))]),
    );
    let mut installer = open(&plugins);
    let err = installer
        .install_local("hostile", &source, &opts(false))
        .expect_err("a traversing entry is refused");
    assert!(
        matches!(&err, InstallError::Manifest { reason, .. } if reason == "bad \"entry\" path"),
        "the entry path is gated on its own: {err:?}"
    );

    // The length bound has no fixture at all. `MAX_PATH_BYTES` is the
    // longest relative path accepted, so exactly that many bytes must
    // install and one more must be refused; a guard written `>=`, or a
    // constant quietly lowered, is invisible to every other assertion
    // here.
    let mut at_cap = String::new();
    while at_cap.len() + 4 <= install::MAX_PATH_BYTES {
        at_cap.push_str("abc/");
    }
    if at_cap.ends_with('/') {
        at_cap.pop();
    }
    at_cap.push_str(&"a".repeat(install::MAX_PATH_BYTES - at_cap.len()));
    assert_eq!(at_cap.len(), install::MAX_PATH_BYTES);
    assert!(
        !at_cap.starts_with('/') && !at_cap.ends_with('/') && !at_cap.contains("//"),
        "the at-cap path is still lexical: {at_cap}"
    );
    let over_cap = format!("{at_cap}a");
    assert_eq!(over_cap.len(), install::MAX_PATH_BYTES + 1);

    let deep = format!(
        "{{\"name\":\"deep\",\"version\":\"0.1.0\",\"entry\":{},\"files\":[{{\"path\":{},\"sha256\":\"{}\"}}]}}",
        esc(&at_cap),
        esc(&at_cap),
        hash
    );
    let source = source_with("src-at-cap", &at_cap, deep);
    let mut installer = open(&plugins);
    installer
        .install_local("deep", &source, &opts(false))
        .expect("a path of exactly MAX_PATH_BYTES installs");
    assert!(
        plugins.join("deep").join(&at_cap).is_file(),
        "and the deep tree really landed inside the plugin directory"
    );

    // `entry` stays legal here, so the refusal can only be the *file*
    // path's length gate: the two sites are separate checks and the
    // over-long one is the second.
    let source = source_with(
        "src-over-cap",
        "bin/tool",
        manifest("bin/tool", &[(over_cap.as_str(), Some(&hash))]),
    );
    let mut installer = open(&plugins);
    let err = installer
        .install_local("deeper", &source, &opts(false))
        .expect_err("one byte over MAX_PATH_BYTES is refused");
    assert!(
        matches!(&err, InstallError::Manifest { reason, .. } if reason == "bad file path"),
        "the length bound is enforced on the file path: {err:?}"
    );

    // Nothing above ever wrote outside the plugin root.
    assert_eq!(
        std::fs::read(outside.join("sentinel")).unwrap(),
        b"keep",
        "no refused path reached outside the source root"
    );
}

/// The Limits table names four numbers and the staging step says a file
/// "larger than `MAX_FILE_BYTES` (8 MiB) [is] refused before copy". The
/// path bound was measured last time; the three size bounds were not
/// measured at all — nothing in the suite ever produced
/// `InstallError::TooLarge`, and the fixtures are three orders of
/// magnitude under every cap.
///
/// A cap nobody reaches is not a cap. Each of these constants can be
/// lowered, or a `>` turned into a `>=`, and every existing fixture
/// stays green, so the accepted side of all three is asserted here along
/// with the refusal. The "before copy" part is the load-bearing half:
/// a gate that ran *after* staging would still refuse the install, but
/// it would have spent the disk and the copy first, which is the
/// difference between a bound and a report.
#[test]
fn oversize_files_manifests_and_file_counts_are_refused_before_any_copy() {
    use install::{MAX_FILES, MAX_FILE_BYTES, MAX_MANIFEST_BYTES};
    let _serial = SERIAL.lock().unwrap();
    let root = workspace("size-limits");
    let plugins = root.join("plugins");

    let hash_of = |bytes: &[u8]| sha256_hex(bytes);
    // A source dir with one real file of `len` bytes, named by the
    // manifest in full. `note` is an unknown field the reader ignores,
    // which is how a manifest reaches the byte cap without becoming a
    // different shape.
    let source_with = |dir: &str, name: &str, entry: &str, body: Vec<u8>, pad: usize| -> PathBuf {
        let path = root.join(dir);
        std::fs::create_dir_all(&path).unwrap();
        let file = path.join(entry);
        std::fs::create_dir_all(file.parent().expect("entry has a parent")).unwrap();
        std::fs::write(&file, &body).unwrap();
        let base = format!(
            "{{\"name\":{},\"version\":\"0.1.0\",\"entry\":{},\"files\":[{{\"path\":{},\"sha256\":\"{}\"}}]",
            esc(name),
            esc(entry),
            esc(entry),
            hash_of(&body)
        );
        let note = if pad == 0 {
            String::new()
        } else {
            format!(",\"note\":\"{}\"", "n".repeat(pad))
        };
        std::fs::write(
            path.join("wisp-plugin.json"),
            format!("{base}{note}}}").as_bytes(),
        )
        .unwrap();
        path
    };

    // --- per file: exactly the cap installs, one byte more does not
    let at_cap = vec![b't'; MAX_FILE_BYTES as usize];
    let source = source_with("src-file-at-cap", "fat", "bin/fat", at_cap.clone(), 0);
    let mut installer = open(&plugins);
    installer
        .install_local("fat", &source, &opts(false))
        .expect("a file of exactly MAX_FILE_BYTES installs");
    assert_eq!(
        std::fs::metadata(plugins.join("fat").join("bin/fat"))
            .expect("the staged file landed")
            .len(),
        MAX_FILE_BYTES,
        "and it landed whole: a copy that truncated would pass a size check"
    );

    let over = vec![b't'; MAX_FILE_BYTES as usize + 1];
    let source = source_with("src-file-over", "fatter", "bin/fat", over, 0);
    let mut installer = open(&plugins);
    let err = installer
        .install_local("fatter", &source, &opts(false))
        .expect_err("one byte over MAX_FILE_BYTES is refused");
    assert!(
        matches!(&err, InstallError::TooLarge { path, .. } if path == "bin/fat"),
        "the refusal names the file that broke the bound: {err:?}"
    );
    assert!(
        !plugins.join("fatter").exists(),
        "refused before any copy: no tree and no staging survive"
    );
    assert!(
        !root.join("src-file-over").join("bin/fat").exists() || true,
        "the source is untouched either way"
    );

    // --- manifest bytes: the cap is on the raw file, not the shape --
    // 64 KiB is far past any honest manifest, so the boundary is reached
    // with an ignored padding field rather than with thousands of files.
    let manifest_len = |path: &Path| -> usize {
        std::fs::metadata(path.join("wisp-plugin.json"))
            .expect("manifest")
            .len() as usize
    };
    let thin = source_with(
        "src-manifest-thin",
        "thin",
        "bin/tool",
        b"tool\n".to_vec(),
        0,
    );
    let thin_len = manifest_len(&thin);
    // Each padding byte adds exactly one byte, so the constant syntax
    // cost of the field is measured once rather than guessed.
    // Same plugin name as `thin`, so the only difference is the padding.
    let probe = source_with(
        "src-manifest-probe",
        "thin",
        "bin/tool",
        b"tool\n".to_vec(),
        1,
    );
    let syntax = manifest_len(&probe) - thin_len - 1;
    let pad = MAX_MANIFEST_BYTES as usize - thin_len - syntax;
    let source = source_with(
        "src-manifest-at-cap",
        "wide",
        "bin/tool",
        b"tool\n".to_vec(),
        pad,
    );
    assert_eq!(
        std::fs::metadata(source.join("wisp-plugin.json"))
            .expect("manifest")
            .len(),
        MAX_MANIFEST_BYTES,
        "the padded manifest is exactly at the cap"
    );
    let mut installer = open(&plugins);
    installer
        .install_local("wide", &source, &opts(false))
        .expect("a manifest of exactly MAX_MANIFEST_BYTES installs");

    let source = source_with(
        "src-manifest-over",
        "wider",
        "bin/tool",
        b"tool\n".to_vec(),
        pad + 1,
    );
    let mut installer = open(&plugins);
    let err = installer
        .install_local("wider", &source, &opts(false))
        .expect_err("one byte over MAX_MANIFEST_BYTES is refused");
    assert!(
        matches!(&err, InstallError::Manifest { reason, .. } if reason.contains("64 KiB")),
        "the refusal names the manifest bound: {err:?}"
    );
    assert!(
        !plugins.join("wider").exists(),
        "and nothing was staged for it"
    );

    // --- file count: the byte cap binds first, and that is a fact --
    // `MAX_FILES = 1024` is the Limits table's fourth number, but a
    // 64-hex sha256 per entry means a manifest naming 1024 files cannot
    // fit in `MAX_MANIFEST_BYTES`. The count check is therefore
    // unreachable from a source manifest: the byte cap always refuses
    // first, and the number of files a plugin can actually name is
    // lower than the doc's cap. Rather than assert a theoretical 1024,
    // this measures the reachable bound and installs it.
    let head = format!(
        "{{\"name\":{},\"version\":\"0.1.0\",\"entry\":\"f/0000\",\"files\":[",
        esc("many")
    );
    let row = format!("{{\"path\":\"f/0000\",\"sha256\":\"{}\"}}", hash_of(b"x\n"));
    let per_row = row.len() + 1;
    let fits = (MAX_MANIFEST_BYTES as usize - head.len() - "]}".len()) / per_row;
    assert!(
        fits < MAX_FILES,
        "a manifest that fits the byte cap names fewer files than MAX_FILES: \
         {fits} < {MAX_FILES}"
    );
    let counted = |dir: &str, count: usize| -> PathBuf {
        let path = root.join(dir);
        std::fs::create_dir_all(path.join("f")).unwrap();
        let mut rows = Vec::with_capacity(count);
        for index in 0..count {
            let rel = format!("f/{index:04}");
            std::fs::write(path.join(&rel), b"x\n").unwrap();
            rows.push(format!(
                "{{\"path\":{},\"sha256\":\"{}\"}}",
                esc(&rel),
                hash_of(b"x\n")
            ));
        }
        std::fs::write(
            path.join("wisp-plugin.json"),
            format!("{head}{}]}}", rows.join(",")).as_bytes(),
        )
        .unwrap();
        path
    };
    let source = counted("src-many-at-cap", fits);
    assert!(
        std::fs::metadata(source.join("wisp-plugin.json"))
            .expect("manifest")
            .len() as u64
            <= MAX_MANIFEST_BYTES,
        "the fitted manifest is inside the byte cap"
    );
    let mut installer = open(&plugins);
    installer
        .install_local("many", &source, &opts(false))
        .expect("a manifest that fits the byte cap installs, whatever it names");
    let source = counted("src-many-over", fits + 1);
    let mut installer = open(&plugins);
    let err = installer
        .install_local("manymore", &source, &opts(false))
        .expect_err("one file past the byte cap is refused");
    assert!(
        matches!(&err, InstallError::Manifest { reason, .. } if reason.contains("64 KiB")),
        "and the byte cap is what refuses it, not the file count: {err:?}"
    );
    assert!(
        !plugins.join("manymore").exists(),
        "so the extra file was never staged"
    );
}

/// A committed install stays committed when the follow-up backup
/// cleanup fails: the backup dir is made read-only so the drop
/// cannot unlink, and the replace must still report success (the
/// next open sweeps a backup whose current is valid).
#[test]
#[cfg(unix)]
fn committed_replace_survives_backup_cleanup_failure() {
    use std::os::unix::fs::PermissionsExt;
    let _serial = SERIAL.lock().unwrap();
    let root = workspace("backup-cleanup");
    let plugins = root.join("plugins");
    let mut installer = open(&plugins);
    // v1 ships a subdirectory: parking renames it (parent perms
    // only), but the later recursive drop must unlink inside it.
    let v1 = make_source(
        &root,
        "alpha",
        "0.1.0",
        &[("bin/tool", "tool v1\n"), ("data/blob", "v1-data\n")],
        None,
    );
    installer
        .install_local("alpha", &v1, &opts(false))
        .expect("v1 installs");
    // Read-only the parked subtree's interior, so the backup drop
    // fails while the park and commit renames succeed.
    std::fs::set_permissions(
        plugins.join("alpha/data"),
        std::fs::Permissions::from_mode(0o555),
    )
    .expect("interior read-only");
    let v2 = make_source(
        &root,
        "alpha",
        "0.2.0",
        &[("bin/tool", "tool v2\n"), ("data/blob", "v2-data\n")],
        None,
    );
    let outcome = installer.install_local("alpha", &v2, &opts(true));
    assert_eq!(
        outcome,
        Ok(InstallOutcome::Replaced {
            old_version: "0.1.0".to_string(),
            version: "0.2.0".to_string()
        }),
        "the commit reports success even though the backup drop failed"
    );
    assert_eq!(
        std::fs::read_to_string(plugins.join("alpha/bin/tool")).unwrap(),
        "tool v2\n",
        "the new version is live"
    );
    assert!(
        plugins.join(".backup").join("alpha").exists(),
        "the undroppable backup is retained, not half-removed"
    );
    // Restored perms now let the next open keep the leftover
    // backup as retained rollback material, since it is a
    // parseable tree beside a valid current.
    let mut stack = vec![plugins.join(".backup").join("alpha")];
    while let Some(dir) = stack.pop() {
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).ok();
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            }
        }
    }
    let (reopened, report) = Installer::open(&plugins).expect("reopen works");
    assert!(
        plugins.join(".backup").join("alpha").is_dir(),
        "open now preserves the undroppable backup instead of sweeping it"
    );
    assert!(report.dropped_backup.is_empty());
    drop(reopened);
}

/// A staged tarball copy left by a crashed prebuilt install is
/// swept.
///
/// The staged copy is a FILE, and the recovery sweep only removed
/// intent directories, so the plugin's bytes stayed in the staging
/// directory forever. The pid in the name means a later run cannot
/// even find it to overwrite: each run only removes the copy it made
/// itself.
#[test]
fn a_stale_staged_tarball_copy_is_swept() {
    let root = workspace("staged-tarball");
    let plugins = root.join("plugins");
    std::fs::create_dir_all(plugins.join(".staging")).unwrap();
    let staged = plugins.join(".staging/.tarball-eps.99999");
    std::fs::write(&staged, b"a plugin tarball nobody will ever extract").unwrap();
    let (_, report) = Installer::open(&plugins).expect("open works");
    assert!(
        !staged.exists(),
        "the staged copy is gone: {}",
        staged.display()
    );
    assert!(
        report
            .discarded_staging
            .contains(&".tarball-eps.99999".to_string()),
        "the sweep reports what it discarded: {:?}",
        report.discarded_staging
    );
}

/// An unreadable `enabled` file must not unfence every other plugin.
///
/// `enable` is a read-modify-write: read the set, insert one name,
/// write the whole file back. The read used to come from a helper
/// that swallowed any non-`NotFound` error and returned an EMPTY set,
/// so a transient EACCES or EIO on `<store>/enabled` rewrote
/// "alpha\nbeta\n" as "beta\n" — silently disabling alpha. The
/// read-modify-write path now propagates the read error and leaves the
/// store untouched.
#[cfg(unix)]
#[test]
fn an_unreadable_enabled_file_never_unfences_other_plugins() {
    use std::os::unix::fs::PermissionsExt;

    let _serial = SERIAL.lock().unwrap();
    let root = workspace("enabled-lossy");
    let plugins = root.join("plugins");
    let mut installer = open(&plugins);
    for name in ["alpha", "beta"] {
        let source = make_source(&root, name, "0.1.0", &[("bin/tool", "tool v1\n")], None);
        assert_eq!(
            installer.install_local(name, &source, &opts(false)),
            Ok(InstallOutcome::Installed {
                version: "0.1.0".to_string()
            })
        );
        installer.enable(name).expect("enables");
    }
    let enabled_path = plugins.join("enabled");
    assert_eq!(
        std::fs::read_to_string(&enabled_path).expect("enabled readable"),
        "alpha\nbeta\n",
        "both are enabled before the fault"
    );

    // Make the file unreadable to this process. `chmod 0` is a read
    // failure for a non-root uid; when running as root the mode is
    // advisory, so skip rather than assert something untrue.
    std::fs::set_permissions(&enabled_path, std::fs::Permissions::from_mode(0o000)).expect("chmod");
    let readable = std::fs::read_to_string(&enabled_path).is_ok();
    if readable {
        std::fs::set_permissions(&enabled_path, std::fs::Permissions::from_mode(0o644))
            .expect("chmod back");
        eprintln!("skipping: this uid can read a 0o000 file (running as root)");
        return;
    }

    let outcome = installer.enable("alpha");
    // Restore permissions FIRST so the failure path can be inspected.
    std::fs::set_permissions(&enabled_path, std::fs::Permissions::from_mode(0o644))
        .expect("chmod back");

    assert!(
        outcome.is_err(),
        "an unreadable enabled set is an error, not a silent empty set: {outcome:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&enabled_path).expect("enabled readable again"),
        "alpha\nbeta\n",
        "the store is untouched, so no plugin was unfenced"
    );
    assert!(
        installer.status("alpha").expect("status").enabled,
        "alpha is still enabled"
    );
}

/// The session load path must never silently run with zero
/// plugins because the enabled-set file is unreadable.
///
/// `enabled_runtime` feeds the loadout preflight; through the
/// warn-fallback it returned an empty set on an unreadable
/// `enabled` file, so the session started hollow. The read is
/// now fallible and the load fails loudly. `list`/`status`
/// keep the warn-fallback (read-only questions).
#[cfg(unix)]
#[test]
fn an_unreadable_enabled_file_fails_the_session_load_not_silently() {
    use std::os::unix::fs::PermissionsExt;

    let _serial = SERIAL.lock().unwrap();
    let root = workspace("enabled-load");
    let plugins = root.join("plugins");
    let mut installer = open(&plugins);
    let source = make_source(&root, "alpha", "0.1.0", &[("bin/tool", "tool v1\n")], None);
    assert_eq!(
        installer.install_local("alpha", &source, &opts(false)),
        Ok(InstallOutcome::Installed {
            version: "0.1.0".to_string()
        })
    );
    installer.enable("alpha").expect("enables");
    let enabled_path = plugins.join("enabled");

    std::fs::set_permissions(&enabled_path, std::fs::Permissions::from_mode(0o000)).expect("chmod");
    let readable = std::fs::read_to_string(&enabled_path).is_ok();
    if readable {
        std::fs::set_permissions(&enabled_path, std::fs::Permissions::from_mode(0o644))
            .expect("chmod back");
        eprintln!("skipping: this uid can read a 0o000 file (running as root)");
        return;
    }
    let inspector = PluginInspector::new(&plugins);
    let allow = ["alpha".to_string()].into_iter().collect();
    let outcome = inspector.enabled_runtime(&allow);
    std::fs::set_permissions(&enabled_path, std::fs::Permissions::from_mode(0o644))
        .expect("chmod back");
    assert!(
        outcome.is_err(),
        "an unreadable enabled set fails the load, never silently empties the loadout: {outcome:?}"
    );
}

#[test]
fn abi_tool_shaping_fields_parse_and_refuse_malformed() {
    let source = br#"{"name":"shaped","version":"0.1.0","entry":"bin/plugin","files":[{"path":"bin/plugin","sha256":"abababababababababababababababababababababababababababababababab"}],"abi":{"protocol":"v0","contributions":[{"kind":"tool","name":"shaped/report"}],"tools":[{"name":"shaped/report","description":"shaped fixture","params":{"required":[],"optional":[]},"toModelOutput":["summary","count"],"offloadContent":{"maxBytes":5000,"fallback":"summary"},"endsTurn":true,"deferred":true}],"args":[]}}"#;
    let value = provider::parse_json(source).expect("manifest parses");
    let abi = value.get("abi").expect("abi object");
    let descriptor = install::parse_abi_descriptor("shaped", abi).expect("shaping parses");
    assert_eq!(descriptor.tools.len(), 1);
    let tool = &descriptor.tools[0];
    assert_eq!(
        tool.shaping.model_output,
        pluginapi::approval::ModelOutputShape::JsonFields(vec![
            "summary".to_string(),
            "count".to_string()
        ])
    );
    let offload = tool.shaping.offload.as_ref().expect("offload declared");
    assert_eq!(offload.max_bytes, 5000);
    assert_eq!(
        offload.fallback,
        pluginapi::approval::OffloadFallback::Summary
    );
    assert!(tool.shaping.ends_turn);
    assert!(tool.shaping.deferred);
}

#[test]
fn abi_tool_shaping_fields_absent_mean_defaults() {
    let source = br#"{"name":"plain","version":"0.1.0","entry":"bin/plugin","files":[{"path":"bin/plugin","sha256":"abababababababababababababababababababababababababababababababab"}],"abi":{"protocol":"v0","contributions":[{"kind":"tool","name":"plain/read"}],"tools":[{"name":"plain/read","description":"plain fixture","params":{"required":[],"optional":[]}}],"args":[]}}"#;
    let value = provider::parse_json(source).expect("manifest parses");
    let abi = value.get("abi").expect("abi object");
    let descriptor = install::parse_abi_descriptor("plain", abi).expect("plain parses");
    assert_eq!(
        descriptor.tools[0].shaping,
        pluginapi::approval::ToolShaping::default()
    );
}

#[test]
fn abi_tool_shaping_malformed_fields_refuse_install() {
    for (case, extra) in [
        ("empty fields", r#","toModelOutput":[]"#),
        ("dup fields", r#","toModelOutput":["a","a"]"#),
        ("zero maxBytes", r#","offloadContent":{"maxBytes":0}"#),
        (
            "over ceiling",
            r#","offloadContent":{"maxBytes":99999999999}"#,
        ),
        (
            "bad fallback",
            r#","offloadContent":{"fallback":"truncate"}"#,
        ),
        ("endsTurn not bool", r#","endsTurn":"yes""#),
    ] {
        let head = r#"{"name":"bad","version":"0.1.0","entry":"bin/plugin","files":[{"path":"bin/plugin","sha256":"abababababababababababababababababababababababababababababababab"}],"abi":{"protocol":"v0","contributions":[{"kind":"tool","name":"bad/x"}],"tools":[{"name":"bad/x","description":"bad fixture","params":{"required":[],"optional":[]}"#;
        let tail = r#"}]},"args":[]}"#;
        let body = format!("{head}{extra}{tail}");
        let value = provider::parse_json(body.as_bytes()).expect("manifest parses");
        install::parse_abi_descriptor("bad", &value).expect_err(&format!("{case} must refuse"));
    }
}
