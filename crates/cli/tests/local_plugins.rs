//! Production-path evidence for inert discovery and transactional
//! activation of explicitly enabled, user-allowlisted local plugins.

use std::collections::BTreeSet;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{
    mpsc::{self, Receiver},
    Mutex,
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use install::{InstallOpts, Installer, PluginInspector};
use provider::{parse_json, JVal};

const WISP_BIN: &str = env!("CARGO_BIN_EXE_wisp");
const FIXTURE: &str = include_str!("fixtures/abi-echo.sh");
const PROCESS_TIMEOUT: Duration = Duration::from_secs(30);
const SERVER_DEADLINE: Duration = Duration::from_secs(45);
// A child spawned by a sibling fixture can inherit a store lock until
// exec, even though the two stores live in distinct directories.
static STORE_FIXTURES: Mutex<()> = Mutex::new(());

#[test]
fn local_plugin_lifecycle_is_inert_trusted_and_transactional() {
    let _serial = STORE_FIXTURES.lock().unwrap_or_else(|err| err.into_inner());
    let temp = TempDir::new("local-plugins");
    let project = temp.path().join("project");
    let home = temp.path().join("home");
    let store = temp.path().join("store");
    let source_root = temp.path().join("sources");
    let config = temp.path().join("config");
    let trust = temp.path().join("trust");
    let credentials = temp.path().join("credentials.json");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&home).unwrap();
    write_private(&credentials, b"");
    let marker = temp.path().join("marker");
    ensure_loadout_binaries();

    install_abi_plugin(&store, &source_root, "alpha", "fixture/echo", "ok", true);
    write_config(
        &config,
        &format!(
            "plugins.dir = {}\nplugins.allow = alpha\npolicy.destructive_ask = false\n",
            store.display()
        ),
    );

    let listed = run_wisp(
        &project,
        &home,
        &config,
        &trust,
        Some(&marker),
        None,
        &["plugin", "list"],
    );
    assert_success("plugin list", &listed);
    let list_text = String::from_utf8_lossy(&listed.stdout);
    assert!(
        list_text.contains("alpha\t0.1.0\tdisabled\tinert\tabi=v0\ttools=1"),
        "{list_text}"
    );
    assert!(list_text.contains("entry=bin/plugin"), "{list_text}");
    assert!(!marker.exists(), "list never starts plugin code");

    let status = run_wisp(
        &project,
        &home,
        &config,
        &trust,
        Some(&marker),
        None,
        &["plugin", "status", "alpha"],
    );
    assert_success("plugin status", &status);
    assert!(String::from_utf8_lossy(&status.stdout).contains("inert\tabi=v0\ttools=1"));
    let unknown = run_wisp(
        &project,
        &home,
        &config,
        &trust,
        Some(&marker),
        None,
        &["plugin", "status", "ghost"],
    );
    assert!(!unknown.status.success());
    assert!(String::from_utf8_lossy(&unknown.stderr).contains("unknown plugin"));

    let enabled = run_wisp(
        &project,
        &home,
        &config,
        &trust,
        Some(&marker),
        None,
        &["plugin", "enable", "alpha"],
    );
    assert_success("plugin enable", &enabled);
    assert!(store.join("enabled").is_file());
    assert!(!marker.exists(), "enable is state-only");
    let disabled = run_wisp(
        &project,
        &home,
        &config,
        &trust,
        Some(&marker),
        None,
        &["plugin", "disable", "alpha"],
    );
    assert_success("plugin disable", &disabled);

    write_config(&config, &format!("plugins.dir = {}\n", store.display()));
    let unallowed = run_wisp(
        &project,
        &home,
        &config,
        &trust,
        Some(&marker),
        None,
        &["plugin", "enable", "alpha"],
    );
    assert!(!unallowed.status.success());
    assert!(String::from_utf8_lossy(&unallowed.stderr).contains("not allowlisted"));
    assert!(
        !enabled_contains(&store, "alpha"),
        "trust refusal precedes state mutation"
    );

    let missing_store = temp.path().join("missing-store");
    write_config(
        &config,
        &format!("plugins.dir = {}\n", missing_store.display()),
    );
    let empty = run_wisp(
        &project,
        &home,
        &config,
        &trust,
        Some(&marker),
        None,
        &["plugin", "list"],
    );
    assert_success("missing store list", &empty);
    assert!(
        !missing_store.exists(),
        "inert discovery does not create a store"
    );

    install_legacy_plugin(&store, &source_root, "legacy");
    write_config(
        &config,
        &format!(
            "plugins.dir = {}\nplugins.allow = legacy\n",
            store.display()
        ),
    );
    let legacy = run_wisp(
        &project,
        &home,
        &config,
        &trust,
        Some(&marker),
        None,
        &["plugin", "enable", "legacy"],
    );
    assert!(!legacy.status.success());
    assert!(String::from_utf8_lossy(&legacy.stderr).contains("static ABI-v0"));
    assert!(!enabled_contains(&store, "legacy"));

    let invalid = store.join("invalid");
    fs::create_dir_all(&invalid).unwrap();
    fs::write(invalid.join("wisp-plugin.json"), b"{not-json").unwrap();
    let invalid_list = run_wisp(
        &project,
        &home,
        &config,
        &trust,
        Some(&marker),
        None,
        &["plugin", "list"],
    );
    assert_success("invalid metadata list", &invalid_list);
    assert!(String::from_utf8_lossy(&invalid_list.stdout).contains("invalid\t<invalid>"));
    assert!(String::from_utf8_lossy(&invalid_list.stdout).contains("abi=missing"));

    // Re-enable alpha through the lifecycle API, but omit it from the
    // user allowlist: startup remains usable and the child stays inert.
    let mut installer = Installer::open(&store).unwrap().0;
    installer.enable("alpha").unwrap();
    drop(installer);
    write_config(&config, &format!("plugins.dir = {}\n", store.display()));
    let untrusted_startup = run_wisp(
        &project,
        &home,
        &config,
        &trust,
        Some(&marker),
        None,
        &[
            "exec",
            "--demo",
            temp.path().join("untrusted-session").to_str().unwrap(),
            "--",
            "hello",
        ],
    );
    assert_success("untrusted local startup", &untrusted_startup);
    assert!(
        !marker.exists(),
        "enabled but unallowlisted plugin is never spawned"
    );

    // The same cataloged local tool dispatches through the production
    // provider -> AgentLoop -> approval -> supervisor -> executor path.
    write_config(
        &config,
        &format!(
            "plugins.dir = {}\nplugins.allow = alpha\npolicy.destructive_ask = false\n",
            store.display()
        ),
    );
    fs::write(
        temp.path().join("catalog-mock.json"),
        br#"{"ids":["mock-model"],"fetched_at":1,"source":"loopback"}"#,
    )
    .unwrap();
    // R1 follow-ups run on exec: the settled local call queues
    // one follow-up round before the turn ends.
    let (base_url, requests, server) = start_provider(vec![
        tool_response("fixture/echo"),
        text_response("local follow-up done"),
    ]);
    let session = temp.path().join("local-session");
    let policy = run_wisp(
        &project,
        &home,
        &config,
        &trust,
        Some(&marker),
        Some((&credentials, &base_url)),
        &["exec", session.to_str().unwrap(), "--", "/policy allow"],
    );
    assert_success("authorize tools for the fixture session", &policy);
    let called = run_wisp(
        &project,
        &home,
        &config,
        &trust,
        Some(&marker),
        Some((&credentials, &base_url)),
        &["exec", session.to_str().unwrap(), "--", "call local"],
    );
    assert_success("local tool call", &called);
    let called_stdout = String::from_utf8_lossy(&called.stdout);
    assert!(
        called_stdout.contains("local"),
        "local tool result missing: stdout={called_stdout} stderr={}",
        String::from_utf8_lossy(&called.stderr)
    );
    let request_text = requests.try_iter().collect::<Vec<_>>().join("\n");
    assert!(request_text.contains("fixture/echo"), "{request_text}");
    server.join().unwrap().expect("provider fixture");
    assert!(marker_text(&marker).contains("ok:"), "local child started");

    // Durability is proven by reopening, not by stdout: the tool call
    // and its R1 follow-up must replay from the journal the exec wrote.
    let reopened = run_wisp(
        &project,
        &home,
        &config,
        &trust,
        Some(&marker),
        None,
        &[
            "replay",
            temp.path()
                .join("local-session")
                .join("segments")
                .to_str()
                .unwrap(),
            "chat",
        ],
    );
    assert_success("replay after local tool call", &reopened);
    let replay_text = String::from_utf8_lossy(&reopened.stdout);
    for witness in [
        "call-admitted call=call-local",
        "call-settled call=call-local",
        "high-water=",
    ] {
        assert!(
            replay_text.contains(witness),
            "the journaled tool call replays from disk ({witness}): stdout={replay_text} stderr={}",
            String::from_utf8_lossy(&reopened.stderr)
        );
    }

    // A catalog collision is found in the all-in-memory preflight, so
    // neither the local fixture nor a bundled sibling is started.
    let mut installer = Installer::open(&store).unwrap().0;
    installer.disable("alpha").unwrap();
    drop(installer);
    install_abi_plugin(
        &store,
        &source_root,
        "collide",
        "fs/read",
        "collision",
        true,
    );
    let mut installer = Installer::open(&store).unwrap().0;
    installer.enable("collide").unwrap();
    drop(installer);
    write_config(
        &config,
        &format!(
            "plugins.dir = {}\nplugins.allow = collide\npolicy.destructive_ask = false\n",
            store.display()
        ),
    );
    let collision_marker = temp.path().join("collision-marker");
    let collision = run_wisp(
        &project,
        &home,
        &config,
        &trust,
        Some(&collision_marker),
        None,
        &[
            "exec",
            temp.path().join("collision-session").to_str().unwrap(),
            "--",
            "hello",
        ],
    );
    assert!(!collision.status.success());
    assert!(String::from_utf8_lossy(&collision.stderr).contains("preflight"));
    assert!(
        !collision_marker.exists(),
        "collision refuses before the first spawn"
    );

    // Startup failure after two local children have been created rolls
    // the whole batch back. The healthy PID is gone with the failed host.
    let mut installer = Installer::open(&store).unwrap().0;
    installer.disable("collide").unwrap();
    drop(installer);
    install_abi_plugin(
        &store,
        &source_root,
        "a-healthy",
        "fixture/healthy",
        "ok",
        true,
    );
    install_abi_plugin(&store, &source_root, "z-fail", "fixture/fail", "fail", true);
    let mut installer = Installer::open(&store).unwrap().0;
    installer.enable("a-healthy").unwrap();
    installer.enable("z-fail").unwrap();
    drop(installer);
    write_config(
        &config,
        &format!(
            "plugins.dir = {}\nplugins.allow = a-healthy,z-fail\npolicy.destructive_ask = false\n",
            store.display()
        ),
    );
    let failure_marker = temp.path().join("failure-marker");
    let failed = run_wisp(
        &project,
        &home,
        &config,
        &trust,
        Some(&failure_marker),
        None,
        &[
            "exec",
            temp.path().join("failure-session").to_str().unwrap(),
            "--",
            "hello",
        ],
    );
    assert!(!failed.status.success());
    let failure_error = String::from_utf8_lossy(&failed.stderr);
    assert!(failure_error.contains("z-fail"), "{failure_error}");
    assert!(failure_error.contains("rollback"), "{failure_error}");
    let modes = marker_text(&failure_marker);
    assert!(modes.contains("ok:"), "{modes}");
    assert!(modes.contains("fail:"), "{modes}");
    #[cfg(target_os = "linux")]
    if let Some(pid) = modes
        .lines()
        .find_map(|line| line.strip_prefix("ok:"))
        .and_then(|pid| pid.parse::<u32>().ok())
    {
        assert!(
            !Path::new(&format!("/proc/{pid}")).exists(),
            "rollback left healthy local child {pid} running"
        );
    }

    let inspector = PluginInspector::new(&store);
    assert!(inspector
        .list()
        .iter()
        .any(|status| status.name == "invalid" && !status.abi_valid));
}

/// RD-35: local plugin store lifecycle failures report the member and
/// lifecycle stage across install, approval, contribution discovery,
/// update, rollback/recovery, and removal, using local sources only.
#[test]
fn local_plugin_store_lifecycle_diagnostics_cover_install_approval_update_rollback_and_removal() {
    let _serial = STORE_FIXTURES.lock().unwrap_or_else(|err| err.into_inner());
    let temp = TempDir::new("store-lifecycle");
    let project = temp.path().join("project");
    let home = temp.path().join("home");
    let store = temp.path().join("store");
    let sources = temp.path().join("sources");
    let config = temp.path().join("config");
    let trust = temp.path().join("trust");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&home).unwrap();
    let marker = temp.path().join("marker");
    write_config(
        &config,
        &format!(
            "plugins.dir = {}\nplugins.allow = alpha,pending,legacy,invalid\n",
            store.display()
        ),
    );
    let wisp =
        |args: &[&str]| run_wisp(&project, &home, &config, &trust, Some(&marker), None, args);

    // Install: local data only, and the next step names the member.
    let v1 = write_abi_source(&sources, "alpha", "0.1.0", "fixture/echo", "ok", true, None);
    let added = wisp(&["plugin", "add", v1.to_str().unwrap(), "--name", "alpha"]);
    assert_success("plugin add alpha", &added);
    let added_stdout = String::from_utf8_lossy(&added.stdout);
    assert!(
        added_stdout.contains("installed plugin alpha 0.1.0"),
        "{added_stdout}"
    );
    assert!(
        added_stdout.contains("next: wisp plugin enable alpha"),
        "{added_stdout}"
    );
    assert!(!marker.exists(), "install never starts plugin code");

    // Install refusal: a checksum mismatch reports member and install stage.
    let bad = write_abi_source(
        &sources,
        "bad-hash",
        "0.1.0",
        "fixture/bad",
        "ok",
        true,
        None,
    );
    fs::write(bad.join("bin/plugin"), b"#!/bin/sh\nexit 0\n").unwrap();
    let bad_add = wisp(&["plugin", "add", bad.to_str().unwrap(), "--name", "bad-hash"]);
    assert!(
        !bad_add.status.success(),
        "checksum mismatch refuses: {bad_add:?}"
    );
    let bad_stderr = String::from_utf8_lossy(&bad_add.stderr);
    assert!(
        bad_stderr.contains("local plugin \"bad-hash\" stage=install:"),
        "{bad_stderr}"
    );
    assert!(bad_stderr.contains("checksum mismatch"), "{bad_stderr}");
    assert!(
        !store.join("bad-hash").exists(),
        "a refused install commits nothing"
    );

    // Remote sources are refused without any fetch: distribution stays local.
    let remote = wisp(&[
        "plugin",
        "add",
        "https://example.invalid/plugin",
        "--name",
        "remote",
    ]);
    assert!(
        !remote.status.success(),
        "a remote source is not a local path: {remote:?}"
    );
    assert!(
        !store.join("remote").exists(),
        "no remote fetch or installation happens"
    );

    // Approval: an unapproved build refuses enable at the approval stage,
    // approve-build runs it, and a changed script voids the approval.
    let pending = write_abi_source(
        &sources,
        "pending",
        "0.1.0",
        "fixture/pending",
        "ok",
        true,
        Some("printf built > build.marker"),
    );
    let pending_add = wisp(&[
        "plugin",
        "add",
        pending.to_str().unwrap(),
        "--name",
        "pending",
    ]);
    assert_success("plugin add pending", &pending_add);
    let pending_stdout = String::from_utf8_lossy(&pending_add.stdout);
    assert!(
        pending_stdout.contains("next: wisp plugin approve-build pending"),
        "{pending_stdout}"
    );
    let pending_enable = wisp(&["plugin", "enable", "pending"]);
    assert!(
        !pending_enable.status.success(),
        "unapproved build refuses enable: {pending_enable:?}"
    );
    let pending_error = String::from_utf8_lossy(&pending_enable.stderr);
    assert!(
        pending_error.contains("local plugin \"pending\" stage=approval:"),
        "{pending_error}"
    );
    assert!(pending_error.contains("build approval"), "{pending_error}");
    assert!(
        !enabled_contains(&store, "pending"),
        "a refused enable changes no state"
    );
    assert!(
        !store.join("pending/build.marker").exists(),
        "the build script never ran"
    );
    let approved = wisp(&["plugin", "approve-build", "pending"]);
    assert_success("plugin approve-build pending", &approved);
    assert!(String::from_utf8_lossy(&approved.stdout).contains("approved build for plugin pending"));
    assert!(
        store.join("pending/build.marker").exists(),
        "approval ran the declared build"
    );
    let pending_enabled = wisp(&["plugin", "enable", "pending"]);
    assert_success("plugin enable pending after approval", &pending_enabled);
    assert!(enabled_contains(&store, "pending"));

    let pending_manifest = store.join("pending/wisp-plugin.json");
    let original_manifest = fs::read_to_string(&pending_manifest).unwrap();
    assert!(
        original_manifest.contains("printf built > build.marker"),
        "{original_manifest}"
    );
    fs::write(
        &pending_manifest,
        original_manifest.replacen(
            "printf built > build.marker",
            "printf tampered > build.marker",
            1,
        ),
    )
    .unwrap();
    let tampered = wisp(&["plugin", "approve-build", "pending"]);
    assert!(
        !tampered.status.success(),
        "a changed script voids approval: {tampered:?}"
    );
    let tampered_error = String::from_utf8_lossy(&tampered.stderr);
    assert!(
        tampered_error.contains("local plugin \"pending\" stage=approval:"),
        "{tampered_error}"
    );
    assert!(
        tampered_error.contains("approval voided"),
        "{tampered_error}"
    );
    let tampered_enable = wisp(&["plugin", "enable", "pending"]);
    assert!(
        !tampered_enable.status.success(),
        "a changed script blocks enable: {tampered_enable:?}"
    );
    assert!(
        String::from_utf8_lossy(&tampered_enable.stderr)
            .contains("local plugin \"pending\" stage=approval:"),
        "{}",
        String::from_utf8_lossy(&tampered_enable.stderr)
    );

    // Contribution discovery: unknown, legacy, and invalid manifests are
    // inert and report member and discovery stage.
    let ghost = wisp(&["plugin", "status", "ghost"]);
    assert!(!ghost.status.success());
    let ghost_error = String::from_utf8_lossy(&ghost.stderr);
    assert!(
        ghost_error.contains("local plugin \"ghost\" stage=discovery:"),
        "{ghost_error}"
    );
    assert!(ghost_error.contains("unknown plugin"), "{ghost_error}");

    let legacy = write_abi_source(
        &sources,
        "legacy",
        "0.1.0",
        "fixture/legacy",
        "ok",
        false,
        None,
    );
    let legacy_add = wisp(&[
        "plugin",
        "add",
        legacy.to_str().unwrap(),
        "--name",
        "legacy",
    ]);
    assert_success("plugin add legacy", &legacy_add);
    let legacy_enable = wisp(&["plugin", "enable", "legacy"]);
    assert!(!legacy_enable.status.success());
    let legacy_error = String::from_utf8_lossy(&legacy_enable.stderr);
    assert!(
        legacy_error.contains("local plugin \"legacy\" stage=discovery:"),
        "{legacy_error}"
    );
    assert!(legacy_error.contains("static ABI-v0"), "{legacy_error}");
    assert!(!enabled_contains(&store, "legacy"));

    let invalid = store.join("invalid");
    fs::create_dir_all(&invalid).unwrap();
    fs::write(invalid.join("wisp-plugin.json"), b"{not-json").unwrap();
    let listed = wisp(&["plugin", "list"]);
    assert_success("plugin list with invalid manifest", &listed);
    let listed_stdout = String::from_utf8_lossy(&listed.stdout);
    assert!(
        listed_stdout.contains("invalid\t<invalid>"),
        "{listed_stdout}"
    );
    assert!(listed_stdout.contains("validation="), "{listed_stdout}");
    let invalid_enable = wisp(&["plugin", "enable", "invalid"]);
    assert!(!invalid_enable.status.success());
    assert!(
        String::from_utf8_lossy(&invalid_enable.stderr)
            .contains("local plugin \"invalid\" stage=discovery:"),
        "{}",
        String::from_utf8_lossy(&invalid_enable.stderr)
    );

    // Update: an upgrade keeps the rollback copy; older and tampered
    // updates stop at the update stage and preserve the current copy.
    let v2 = write_abi_source(&sources, "alpha", "0.2.0", "fixture/echo", "ok", true, None);
    let updated = wisp(&["plugin", "update", "alpha", v2.to_str().unwrap()]);
    assert_success("plugin update alpha v2", &updated);
    assert!(String::from_utf8_lossy(&updated.stdout).contains("updated plugin alpha to 0.2.0"));
    assert!(fs::read_to_string(store.join("alpha/wisp-plugin.json"))
        .unwrap()
        .contains("0.2.0"));
    assert!(
        store.join(".backup/alpha/wisp-plugin.json").is_file(),
        "an upgrade retains the previous copy"
    );

    let downgraded = wisp(&["plugin", "update", "alpha", v1.to_str().unwrap()]);
    assert!(
        !downgraded.status.success(),
        "an older update refuses by default: {downgraded:?}"
    );
    let downgrade_error = String::from_utf8_lossy(&downgraded.stderr);
    assert!(
        downgrade_error.contains("local plugin \"alpha\" stage=update:"),
        "{downgrade_error}"
    );
    assert!(
        downgrade_error.contains("is older than installed"),
        "{downgrade_error}"
    );
    assert!(fs::read_to_string(store.join("alpha/wisp-plugin.json"))
        .unwrap()
        .contains("0.2.0"));

    let bad_update = write_abi_source(&sources, "alpha", "0.3.0", "fixture/echo", "ok", true, None);
    fs::write(bad_update.join("bin/plugin"), b"#!/bin/sh\nexit 0\n").unwrap();
    let tampered_update = wisp(&["plugin", "update", "alpha", bad_update.to_str().unwrap()]);
    assert!(!tampered_update.status.success());
    let tampered_update_error = String::from_utf8_lossy(&tampered_update.stderr);
    assert!(
        tampered_update_error.contains("local plugin \"alpha\" stage=update:"),
        "{tampered_update_error}"
    );
    assert!(
        tampered_update_error.contains("checksum mismatch"),
        "{tampered_update_error}"
    );
    assert!(fs::read_to_string(store.join("alpha/wisp-plugin.json"))
        .unwrap()
        .contains("0.2.0"));
    assert!(
        store.join(".backup/alpha/wisp-plugin.json").is_file(),
        "a refused update keeps rollback material"
    );

    // Rollback/recovery: a crashed store repairs from the retained backup
    // and reports member and rollback stage; the library rollback works
    // across processes and keeps one generation.
    fs::remove_dir_all(store.join("alpha")).unwrap();
    let recovered = wisp(&["plugin", "disable", "alpha"]);
    assert_success("recovery sweep on reopen", &recovered);
    let recovered_stderr = String::from_utf8_lossy(&recovered.stderr);
    assert!(
        recovered_stderr.contains(
            "recovered: local plugin \"alpha\" stage=rollback: restored alpha from backup"
        ),
        "{recovered_stderr}"
    );
    let rolled_status = wisp(&["plugin", "status", "alpha"]);
    assert_success("status after backup restore", &rolled_status);
    assert!(
        String::from_utf8_lossy(&rolled_status.stdout).contains("0.1.0"),
        "{}",
        String::from_utf8_lossy(&rolled_status.stdout)
    );

    let updated_again = wisp(&["plugin", "update", "alpha", v2.to_str().unwrap()]);
    assert_success("plugin update alpha v2 again", &updated_again);
    {
        let (mut installer, recovery) = Installer::open(&store).unwrap();
        assert!(recovery.restored_from_backup.is_empty());
        let back = installer.rollback("alpha").expect("library rollback works");
        assert_eq!(
            back,
            install::RollbackOutcome::RolledBack {
                version: "0.1.0".to_string()
            }
        );
    }
    let after_rollback = wisp(&["plugin", "status", "alpha"]);
    assert_success("status after library rollback", &after_rollback);
    assert!(String::from_utf8_lossy(&after_rollback.stdout).contains("0.1.0"));

    // Removal: removing an enabled plugin disables it first, an absent
    // removal is idempotent, and a reserved name reports the removal stage.
    let enabled_alpha = wisp(&["plugin", "enable", "alpha"]);
    assert_success("plugin enable alpha", &enabled_alpha);
    assert!(enabled_contains(&store, "alpha"));
    let removed = wisp(&["plugin", "remove", "alpha"]);
    assert_success("plugin remove alpha", &removed);
    assert!(String::from_utf8_lossy(&removed.stdout).contains("removed plugin alpha"));
    assert!(
        !store.join("alpha").exists(),
        "the installed tree is removed"
    );
    assert!(
        !store.join(".backup/alpha").exists(),
        "remove clears retained rollback material"
    );
    assert!(
        !enabled_contains(&store, "alpha"),
        "removing an enabled plugin disables it first"
    );
    let absent = wisp(&["plugin", "remove", "alpha"]);
    assert_success("plugin remove absent", &absent);
    assert!(String::from_utf8_lossy(&absent.stdout).contains("plugin alpha was not installed"));
    let reserved = wisp(&["plugin", "remove", "enabled"]);
    assert!(!reserved.status.success());
    let reserved_error = String::from_utf8_lossy(&reserved.stderr);
    assert!(
        reserved_error.contains("local plugin \"enabled\" stage=removal:"),
        "{reserved_error}"
    );
    assert!(
        reserved_error.contains("reserved by the store"),
        "{reserved_error}"
    );
}

/// RD-35: session-path fixture plugins cover contribution discovery,
/// failed handshake (exit, rejection, timeout), crash during a call with
/// the journaled settle reason, restart after update, and the preserved
/// ambient-authority and local-distribution guarantees.
#[test]
fn local_plugin_session_lifecycle_diagnostics_cover_handshake_crash_restart_and_authority() {
    let _serial = STORE_FIXTURES.lock().unwrap_or_else(|err| err.into_inner());
    let temp = TempDir::new("session-lifecycle");
    let project = temp.path().join("project");
    let home = temp.path().join("home");
    let store = temp.path().join("store");
    let sources = temp.path().join("sources");
    let config = temp.path().join("config");
    let trust = temp.path().join("trust");
    let credentials = temp.path().join("credentials.json");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&home).unwrap();
    write_private(&credentials, b"");
    fs::write(
        temp.path().join("catalog-mock.json"),
        br#"{"ids":["mock-model"],"fetched_at":1,"source":"loopback"}"#,
    )
    .unwrap();
    ensure_loadout_binaries();

    install_abi_plugin(&store, &sources, "a-healthy", "fixture/healthy", "ok", true);
    install_abi_plugin(
        &store,
        &sources,
        "bad-handshake",
        "fixture/bad",
        "fail",
        true,
    );
    install_abi_plugin(
        &store,
        &sources,
        "bad-proto",
        "fixture/proto",
        "bad-handshake",
        true,
    );
    install_abi_plugin(
        &store,
        &sources,
        "hang",
        "fixture/hang",
        "hang-handshake",
        true,
    );
    install_abi_plugin(&store, &sources, "collide", "fs/read", "ok", true);
    install_abi_plugin(
        &store,
        &sources,
        "crashy",
        "fixture/crashy",
        "crash-call",
        true,
    );
    {
        let mut installer = Installer::open(&store).unwrap().0;
        for name in [
            "a-healthy",
            "bad-handshake",
            "bad-proto",
            "hang",
            "collide",
            "crashy",
        ] {
            installer.enable(name).unwrap();
        }
    }
    let allow = |names: &str| {
        write_config(
            &config,
            &format!(
                "plugins.dir = {}\nplugins.allow = {names}\npolicy.destructive_ask = false\n",
                store.display()
            ),
        );
    };
    let marker = temp.path().join("marker");

    // Contribution discovery: a colliding tool descriptor names both
    // members and the discovery stage before any child starts.
    allow("collide");
    let conflict_marker = temp.path().join("conflict-marker");
    let conflict = run_wisp(
        &project,
        &home,
        &config,
        &trust,
        Some(&conflict_marker),
        None,
        &[
            "exec",
            temp.path().join("conflict-session").to_str().unwrap(),
            "--",
            "hello",
        ],
    );
    assert!(!conflict.status.success());
    let conflict_error = String::from_utf8_lossy(&conflict.stderr);
    assert!(
        conflict_error.contains(
            "conflict: tool contribution \"fs/read\" is claimed by collide (local plugin), fs (eve-fs) [stage=discovery]"
        ),
        "{conflict_error}"
    );
    assert!(
        !conflict_marker.exists(),
        "contribution discovery refuses before the first spawn"
    );

    // Failed handshake (exit before handshake): the error reports the
    // member, the handshake and activation stages, the bounded stderr
    // tail, and the rollback of the members already activated.
    allow("a-healthy,bad-handshake");
    let handshake_marker = temp.path().join("handshake-marker");
    let failed = run_wisp(
        &project,
        &home,
        &config,
        &trust,
        Some(&handshake_marker),
        None,
        &[
            "exec",
            temp.path().join("handshake-session").to_str().unwrap(),
            "--",
            "hello",
        ],
    );
    assert!(!failed.status.success());
    let failed_error = String::from_utf8_lossy(&failed.stderr);
    assert!(
        failed_error.contains("local plugin \"bad-handshake\" stage=handshake:"),
        "{failed_error}"
    );
    assert!(
        failed_error.contains("local plugin \"bad-handshake\" stage=activation:"),
        "{failed_error}"
    );
    assert!(
        failed_error.contains("exited during handshake"),
        "{failed_error}"
    );
    assert!(
        failed_error.contains("(stderr tail: fail-fixture-exited-before-handshake)"),
        "{failed_error}"
    );
    assert!(
        failed_error.contains("activation rollback completed (rolled back:"),
        "{failed_error}"
    );
    let handshake_modes = marker_text(&handshake_marker);
    assert!(handshake_modes.contains("ok:"), "{handshake_modes}");
    assert!(handshake_modes.contains("fail:"), "{handshake_modes}");
    #[cfg(target_os = "linux")]
    if let Some(pid) = handshake_modes
        .lines()
        .find_map(|line| line.strip_prefix("ok:"))
        .and_then(|pid| pid.parse::<u32>().ok())
    {
        assert!(
            !Path::new(&format!("/proc/{pid}")).exists(),
            "rollback left healthy member {pid} running"
        );
    }

    // Failed handshake (protocol rejection) is fast and names the member.
    allow("bad-proto");
    let rejected = run_wisp(
        &project,
        &home,
        &config,
        &trust,
        None,
        None,
        &[
            "exec",
            temp.path().join("proto-session").to_str().unwrap(),
            "--",
            "hello",
        ],
    );
    assert!(!rejected.status.success());
    let rejected_error = String::from_utf8_lossy(&rejected.stderr);
    assert!(
        rejected_error.contains("local plugin \"bad-proto\" stage=handshake:"),
        "{rejected_error}"
    );
    assert!(
        rejected_error.contains("handshake rejected"),
        "{rejected_error}"
    );

    // Failed handshake (deadline): the 5-second production bound fires,
    // the child is killed, and the captured stderr tail is shown.
    allow("hang");
    let hang_marker = temp.path().join("hang-marker");
    let started = Instant::now();
    let timed_out = run_wisp(
        &project,
        &home,
        &config,
        &trust,
        Some(&hang_marker),
        None,
        &[
            "exec",
            temp.path().join("hang-session").to_str().unwrap(),
            "--",
            "hello",
        ],
    );
    let elapsed = started.elapsed();
    assert!(!timed_out.status.success());
    let timeout_error = String::from_utf8_lossy(&timed_out.stderr);
    assert!(
        timeout_error.contains("local plugin \"hang\" stage=handshake:"),
        "{timeout_error}"
    );
    assert!(
        timeout_error.contains("handshake timed out after 5s"),
        "{timeout_error}"
    );
    assert!(
        timeout_error.contains("(stderr tail: hang-handshake-fixture)"),
        "{timeout_error}"
    );
    assert!(
        elapsed < Duration::from_secs(20),
        "the handshake deadline stays bounded: {elapsed:?}"
    );
    #[cfg(target_os = "linux")]
    if let Some(pid) = marker_text(&hang_marker)
        .lines()
        .find_map(|line| line.strip_prefix("hang-handshake:"))
        .and_then(|pid| pid.parse::<u32>().ok())
    {
        assert!(
            !Path::new(&format!("/proc/{pid}")).exists(),
            "the timed-out child {pid} was killed and reaped"
        );
    }

    // Crash during a call: the failed call settles with member, call
    // stage, and bounded stderr tail; the follow-up model request and the
    // journal both carry the same diagnostic.
    allow("crashy");
    let (base_url, requests, server) = start_provider(vec![
        tool_response("fixture/crashy"),
        text_response("crash follow-up done"),
    ]);
    let session = temp.path().join("crash-session");
    let policy = run_wisp(
        &project,
        &home,
        &config,
        &trust,
        Some(&marker),
        Some((&credentials, &base_url)),
        &["exec", session.to_str().unwrap(), "--", "/policy allow"],
    );
    assert_success("authorize crash session tools", &policy);
    let crashed = run_wisp(
        &project,
        &home,
        &config,
        &trust,
        Some(&marker),
        Some((&credentials, &base_url)),
        &["exec", session.to_str().unwrap(), "--", "call local"],
    );
    assert!(
        !crashed.status.success(),
        "a crashed tool call fails the run: {crashed:?}"
    );
    let request_text = requests.try_iter().collect::<Vec<_>>().join("\n");
    server.join().unwrap().expect("provider fixture");
    assert!(
        request_text.contains("fixture/crashy"),
        "the call reached the fixture: {request_text}"
    );
    assert!(
        request_text.contains("stage=call:"),
        "the follow-up carries member and stage: {request_text}"
    );
    assert!(
        request_text.contains("crash-fixture-boom"),
        "the follow-up carries the stderr tail: {request_text}"
    );
    let exported = temp.path().join("crash.jsonl");
    let session_id = corelib::SessionId::new("chat").unwrap();
    corelib::export::export_session_jsonl(&session.join("segments"), &session_id, &exported)
        .unwrap();
    let dump = fs::read_to_string(&exported).unwrap();
    let mut settle_text = String::new();
    for line in dump.lines() {
        let envelope =
            corelib::envelope::decode_envelope(line.as_bytes()).expect("envelope decodes");
        if envelope.kind == corelib::EventKind::CallSettled {
            settle_text.push_str(&String::from_utf8_lossy(&envelope.payload));
            settle_text.push('\n');
        }
    }
    assert!(
        settle_text.contains("local plugin \"crashy\" stage=call:"),
        "{settle_text}"
    );
    assert!(settle_text.contains("lost its child"), "{settle_text}");
    assert!(settle_text.contains("crash-fixture-boom"), "{settle_text}");

    // Restart: update the crashed plugin to a healthy copy and reopen the
    // session; the new process activates the updated member and the call
    // succeeds, while the earlier failed call remains in the journal.
    let marker_before_update = marker_text(&marker);
    let healthy = write_abi_source(
        &sources,
        "crashy",
        "0.2.0",
        "fixture/crashy",
        "ok",
        true,
        None,
    );
    let updated = run_wisp(
        &project,
        &home,
        &config,
        &trust,
        Some(&marker),
        None,
        &["plugin", "update", "crashy", healthy.to_str().unwrap()],
    );
    assert_success("update crashy to healthy v2", &updated);
    assert!(String::from_utf8_lossy(&updated.stdout).contains("updated plugin crashy to 0.2.0"));
    let (base_url, requests, server) = start_provider(vec![
        tool_response_with_id("call-local-restart", "fixture/crashy"),
        text_response("restart follow-up done"),
    ]);
    let restarted = run_wisp(
        &project,
        &home,
        &config,
        &trust,
        Some(&marker),
        Some((&credentials, &base_url)),
        &[
            "exec",
            session.to_str().unwrap(),
            "--",
            "call local after update",
        ],
    );
    assert_success("restarted session call", &restarted);
    let restarted_stdout = String::from_utf8_lossy(&restarted.stdout);
    assert!(
        restarted_stdout.contains("restart follow-up done"),
        "stdout={restarted_stdout} stderr={}",
        String::from_utf8_lossy(&restarted.stderr)
    );
    let restart_requests = requests.try_iter().collect::<Vec<_>>().join("\n");
    server.join().unwrap().expect("restarted provider fixture");
    assert!(
        restart_requests.contains("fixture/crashy"),
        "{restart_requests}"
    );
    let marker_after_update = marker_text(&marker);
    let before_lines = marker_before_update.lines().count();
    let after_lines: Vec<&str> = marker_after_update.lines().collect();
    assert!(
        after_lines.len() > before_lines,
        "the restarted session spawned the updated plugin: {marker_before_update:?} -> {marker_after_update:?}"
    );
    assert!(
        after_lines[before_lines..]
            .iter()
            .all(|line| line.starts_with("ok:")),
        "the restarted session runs the updated healthy copy: {marker_after_update:?}"
    );

    // The effective loadout keeps the explicit ambient-authority and
    // local-store wording after the lifecycle activity.
    let loadout = run_wisp(
        &project,
        &home,
        &config,
        &trust,
        None,
        None,
        &["plugin", "loadout"],
    );
    assert_success("plugin loadout after restart", &loadout);
    let loadout_text = String::from_utf8_lossy(&loadout.stdout);
    assert!(loadout_text.contains("crashy 0.2.0 ->"), "{loadout_text}");
    assert!(
        loadout_text.contains("source: local plugin store"),
        "{loadout_text}"
    );
    assert!(
        loadout_text.contains(
            "trust: enabled in store; user-allowlisted (plugins.allow); subprocess runs with ambient user authority"
        ),
        "{loadout_text}"
    );
    assert!(loadout_text.contains("version 0.2.0"), "{loadout_text}");
}

/// RD-33: the effective loadout explains each selected member's
/// source, trust, capabilities, and compatibility; local profiles
/// preview and activate composition atomically; invalid updates keep
/// the active profile and a previous journal keeps replaying.
#[test]
fn local_profile_explains_composition_previews_activates_and_preserves_catalog_and_replay() {
    let _serial = STORE_FIXTURES.lock().unwrap_or_else(|err| err.into_inner());
    let temp = TempDir::new("local-profile");
    let project = temp.path().join("project");
    let home = temp.path().join("home");
    let store = temp.path().join("store");
    let source_root = temp.path().join("sources");
    let config = temp.path().join("config");
    let trust = temp.path().join("trust");
    let credentials = temp.path().join("credentials.json");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&home).unwrap();
    write_private(&credentials, b"");
    ensure_loadout_binaries();

    install_abi_plugin(&store, &source_root, "alpha", "fixture/echo", "ok", true);
    install_abi_plugin(&store, &source_root, "beta", "fixture/beta", "ok", true);
    install_abi_plugin(&store, &source_root, "fs-clash", "fs/read", "ok", true);
    install_abi_plugin(&store, &source_root, "hidden", "fixture/hidden", "ok", true);
    install_abi_plugin(&store, &source_root, "dup-a", "fixture/dup", "ok", true);
    install_abi_plugin(&store, &source_root, "dup-z", "fixture/dup", "ok", true);
    {
        let mut installer = Installer::open(&store).unwrap().0;
        for name in ["alpha", "beta", "fs-clash", "hidden", "dup-a", "dup-z"] {
            installer.enable(name).unwrap();
        }
    }
    write_config(
        &config,
        &format!(
            "plugins.dir = {}\nplugins.allow = alpha\npolicy.destructive_ask = false\n",
            store.display()
        ),
    );
    let marker = temp.path().join("profile-marker");

    let report = run_wisp(
        &project,
        &home,
        &config,
        &trust,
        Some(&marker),
        None,
        &["plugin", "loadout"],
    );
    assert_success("effective loadout report", &report);
    let report_text = String::from_utf8_lossy(&report.stdout);
    for needle in [
        "default loadout (abi v0):",
        "profile: default (built-in;",
        "source: embedded dist/loadout/default.json (bundle default)",
        "trust: linked first-party crate corelib (built into wisp; not replaceable through the protocol)",
        "capabilities: tools fs/read, fs/list, fs/write, fs/edit",
        "compatibility: ABI v0; version pin 0.1.0 matches workspace",
        "alpha 0.1.0 ->",
        "(local)",
        "trust: enabled in store; user-allowlisted (plugins.allow); subprocess runs with ambient user authority",
        "capabilities: tools fixture/echo",
        "compatibility: static ABI descriptor protocol v0 valid; checksum verified; entry executable; version 0.1.0",
        "beta: enabled in store but not allowlisted in user layer (plugins.allow)",
        "conflicts: none",
    ] {
        assert!(
            report_text.contains(needle),
            "effective loadout is missing {needle:?}:\n{report_text}"
        );
    }
    assert!(
        !marker.exists(),
        "effective loadout discovery never starts plugin code"
    );

    let profile_one = temp.path().join("profile-one.json");
    write_private(
        &profile_one,
        br#"{"profile":"coding-lite","base":"default","members":["core","fs","provider","skills"],"plugins":["alpha"]}"#,
    );
    let preview = run_wisp(
        &project,
        &home,
        &config,
        &trust,
        Some(&marker),
        None,
        &[
            "plugin",
            "loadout",
            "preview",
            profile_one.to_str().unwrap(),
        ],
    );
    assert_success("profile preview", &preview);
    let preview_text = String::from_utf8_lossy(&preview.stdout);
    for needle in [
        "profile preview: active default -> candidate coding-lite",
        "bundled members: added=[] removed=[bash, git] unchanged=[core, fs, provider, skills]",
        "local plugins: added=[] removed=[] unchanged=[alpha]",
        "candidate valid: 5 member(s), 5 tool(s)",
    ] {
        assert!(
            preview_text.contains(needle),
            "profile preview is missing {needle:?}:\n{preview_text}"
        );
    }
    let active_profile = temp.path().join("loadout.json");
    assert!(
        !active_profile.exists(),
        "preview never writes the active local profile"
    );
    assert!(!marker.exists(), "preview never starts plugin code");

    let activated = run_wisp(
        &project,
        &home,
        &config,
        &trust,
        Some(&marker),
        None,
        &[
            "plugin",
            "loadout",
            "activate",
            profile_one.to_str().unwrap(),
        ],
    );
    assert_success("profile activate", &activated);
    assert!(
        String::from_utf8_lossy(&activated.stdout)
            .contains("activated local profile coding-lite at"),
        "{}",
        String::from_utf8_lossy(&activated.stdout)
    );
    assert_eq!(
        fs::read(&active_profile).unwrap(),
        fs::read(&profile_one).unwrap(),
        "activation commits the candidate bytes"
    );
    assert!(!marker.exists(), "activation never starts plugin code");

    let after = run_wisp(
        &project,
        &home,
        &config,
        &trust,
        Some(&marker),
        None,
        &["plugin", "loadout"],
    );
    assert_success("effective loadout after activation", &after);
    let after_text = String::from_utf8_lossy(&after.stdout);
    assert!(
        after_text.contains("profile: coding-lite (source:"),
        "{after_text}"
    );
    assert!(
        after_text.contains("bash: bundled member not selected by local profile"),
        "{after_text}"
    );
    assert!(after_text.contains("alpha 0.1.0 ->"), "{after_text}");
    assert!(
        after_text.contains("capabilities: tools fixture/echo"),
        "{after_text}"
    );

    // The active composition drives a real loopback tool call and
    // leaves a durable journal that later profile updates must not
    // break.
    fs::write(
        temp.path().join("catalog-mock.json"),
        br#"{"ids":["mock-model"],"fetched_at":1,"source":"loopback"}"#,
    )
    .unwrap();
    let (base_url, requests, server) = start_provider(vec![
        tool_response("fixture/echo"),
        text_response("profile follow-up done"),
    ]);
    let session = temp.path().join("profile-session");
    let policy = run_wisp(
        &project,
        &home,
        &config,
        &trust,
        Some(&marker),
        Some((&credentials, &base_url)),
        &["exec", session.to_str().unwrap(), "--", "/policy allow"],
    );
    assert_success("authorize profile session tools", &policy);
    let called = run_wisp(
        &project,
        &home,
        &config,
        &trust,
        Some(&marker),
        Some((&credentials, &base_url)),
        &["exec", session.to_str().unwrap(), "--", "call profile"],
    );
    assert_success("profile local tool call", &called);
    let called_stdout = String::from_utf8_lossy(&called.stdout);
    assert!(
        called_stdout.contains("profile follow-up done"),
        "stdout={called_stdout} stderr={}",
        String::from_utf8_lossy(&called.stderr)
    );
    let request_text = requests.try_iter().collect::<Vec<_>>().join("\n");
    assert!(request_text.contains("fixture/echo"), "{request_text}");
    server.join().unwrap().expect("provider fixture");
    assert!(marker_text(&marker).contains("ok:"), "local child started");

    // An untrusted profile update is refused and leaves the active
    // profile and its catalog untouched.
    let profile_hidden = temp.path().join("profile-hidden.json");
    write_private(
        &profile_hidden,
        br#"{"profile":"hidden-profile","base":"default","members":["core","fs"],"plugins":["hidden"]}"#,
    );
    let hidden_preview = run_wisp(
        &project,
        &home,
        &config,
        &trust,
        None,
        None,
        &[
            "plugin",
            "loadout",
            "preview",
            profile_hidden.to_str().unwrap(),
        ],
    );
    assert!(!hidden_preview.status.success());
    let hidden_preview_stdout = String::from_utf8_lossy(&hidden_preview.stdout);
    assert!(
        hidden_preview_stdout.contains("candidate refused:"),
        "{hidden_preview_stdout}"
    );
    assert!(
        hidden_preview_stdout.contains(
            "local plugin \"hidden\" is not allowlisted in the user layer (plugins.allow)"
        ),
        "{hidden_preview_stdout}"
    );
    let active_before = fs::read(&active_profile).unwrap();
    let hidden_activate = run_wisp(
        &project,
        &home,
        &config,
        &trust,
        None,
        None,
        &[
            "plugin",
            "loadout",
            "activate",
            profile_hidden.to_str().unwrap(),
        ],
    );
    assert!(!hidden_activate.status.success());
    let hidden_error = String::from_utf8_lossy(&hidden_activate.stderr);
    assert!(
        hidden_error.contains("profile activation refused")
            && hidden_error.contains("not allowlisted in the user layer"),
        "{hidden_error}"
    );
    assert_eq!(
        fs::read(&active_profile).unwrap(),
        active_before,
        "an invalid update preserves the active profile bytes"
    );
    let still_active = run_wisp(
        &project,
        &home,
        &config,
        &trust,
        None,
        None,
        &["plugin", "loadout"],
    );
    assert_success("active loadout after refused update", &still_active);
    let still_text = String::from_utf8_lossy(&still_active.stdout);
    assert!(
        still_text.contains("profile: coding-lite (source:"),
        "{still_text}"
    );
    assert!(still_text.contains("alpha 0.1.0 ->"), "{still_text}");

    let replay_session = |label: &str| {
        let replay = run_wisp(
            &project,
            &home,
            &config,
            &trust,
            None,
            None,
            &["replay", session.join("segments").to_str().unwrap(), "chat"],
        );
        assert_success(label, &replay);
        let replay_text = String::from_utf8_lossy(&replay.stdout);
        for witness in [
            "call-admitted call=call-local",
            "call-settled call=call-local",
            "high-water=",
        ] {
            assert!(
                replay_text.contains(witness),
                "replay keeps {witness}: {replay_text}"
            );
        }
    };
    replay_session("replay after refused update");

    // Conflicting compositions are refused deterministically regardless
    // of the order plugins appear in the profile file.
    write_config(
        &config,
        &format!(
            "plugins.dir = {}\nplugins.allow = alpha,beta,fs-clash,dup-a,dup-z\npolicy.destructive_ask = false\n",
            store.display()
        ),
    );
    let conflict_a = temp.path().join("conflict-a.json");
    let conflict_b = temp.path().join("conflict-b.json");
    write_private(
        &conflict_a,
        br#"{"profile":"conflict","members":["core","fs"],"plugins":["dup-z","fs-clash","dup-a"]}"#,
    );
    write_private(
        &conflict_b,
        br#"{"profile":"conflict","members":["core","fs"],"plugins":["fs-clash","dup-a","dup-z"]}"#,
    );
    let refused_a = run_wisp(
        &project,
        &home,
        &config,
        &trust,
        None,
        None,
        &[
            "plugin",
            "loadout",
            "activate",
            conflict_a.to_str().unwrap(),
        ],
    );
    let refused_b = run_wisp(
        &project,
        &home,
        &config,
        &trust,
        None,
        None,
        &[
            "plugin",
            "loadout",
            "activate",
            conflict_b.to_str().unwrap(),
        ],
    );
    assert!(!refused_a.status.success());
    assert!(!refused_b.status.success());
    let error_a = String::from_utf8_lossy(&refused_a.stderr);
    let error_b = String::from_utf8_lossy(&refused_b.stderr);
    assert_eq!(
        error_a, error_b,
        "conflict refusals do not depend on profile plugin order"
    );
    for needle in [
        "conflict: tool contribution \"fixture/dup\" is claimed by dup-a (local plugin), dup-z (local plugin)",
        "conflict: tool contribution \"fs/read\" is claimed by fs (eve-fs), fs-clash (local plugin)",
    ] {
        assert!(
            error_a.contains(needle),
            "conflict refusal is missing {needle:?}: {error_a}"
        );
    }
    assert_eq!(
        fs::read(&active_profile).unwrap(),
        active_before,
        "a conflicting update preserves the active profile"
    );

    // A valid update is atomic and still leaves the previous journal
    // replayable.
    let profile_two = temp.path().join("profile-two.json");
    write_private(
        &profile_two,
        br#"{"profile":"coding-next","base":"default","members":["core","fs","bash","git","provider","skills"],"plugins":["beta"]}"#,
    );
    let preview_two = run_wisp(
        &project,
        &home,
        &config,
        &trust,
        None,
        None,
        &[
            "plugin",
            "loadout",
            "preview",
            profile_two.to_str().unwrap(),
        ],
    );
    assert_success("profile two preview", &preview_two);
    let preview_two_text = String::from_utf8_lossy(&preview_two.stdout);
    for needle in [
        "bundled members: added=[bash, git] removed=[] unchanged=[core, fs, provider, skills]",
        "local plugins: added=[beta] removed=[alpha] unchanged=[]",
        "candidate valid:",
    ] {
        assert!(
            preview_two_text.contains(needle),
            "profile two preview missing {needle:?}:\n{preview_two_text}"
        );
    }
    let activate_two = run_wisp(
        &project,
        &home,
        &config,
        &trust,
        None,
        None,
        &[
            "plugin",
            "loadout",
            "activate",
            profile_two.to_str().unwrap(),
        ],
    );
    assert_success("profile two activate", &activate_two);
    assert_eq!(
        fs::read(&active_profile).unwrap(),
        fs::read(&profile_two).unwrap()
    );
    let final_report = run_wisp(
        &project,
        &home,
        &config,
        &trust,
        None,
        None,
        &["plugin", "loadout"],
    );
    assert_success("final effective loadout", &final_report);
    let final_text = String::from_utf8_lossy(&final_report.stdout);
    assert!(
        final_text.contains("profile: coding-next (source:"),
        "{final_text}"
    );
    assert!(final_text.contains("beta 0.1.0 ->"), "{final_text}");
    assert!(
        final_text.contains("capabilities: tools fixture/beta"),
        "{final_text}"
    );
    assert!(
        final_text.contains("alpha: local plugin not selected by local profile"),
        "{final_text}"
    );
    replay_session("replay after valid update");
}

/// `wisp models` answers a contributed provider from its static
/// manifest against a real scratch store: the declared ids on
/// stdout, the plugin provenance on stderr — no credential, no
/// fetch, no cache file.
#[test]
fn models_lists_a_contributed_providers_declared_catalog() {
    let _serial = STORE_FIXTURES.lock().unwrap_or_else(|err| err.into_inner());
    let temp = TempDir::new("contributed-models");
    let project = temp.path().join("project");
    let home = temp.path().join("home");
    let store = temp.path().join("store");
    let source_root = temp.path().join("sources");
    let config = temp.path().join("config");
    let trust = temp.path().join("trust");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&home).unwrap();

    install_provider_plugin(
        &store,
        &source_root,
        "atlas",
        "atlas",
        &["atlas-1", "atlas-2"],
    );
    write_config(
        &config,
        &format!("plugins.dir = {}\nplugins.allow = atlas\n", store.display()),
    );

    let enabled = run_wisp(
        &project,
        &home,
        &config,
        &trust,
        None,
        None,
        &["plugin", "enable", "atlas"],
    );
    assert_success("plugin enable", &enabled);

    let models = run_wisp(
        &project,
        &home,
        &config,
        &trust,
        None,
        None,
        &["models", "atlas"],
    );
    assert_success("models atlas", &models);
    assert_eq!(
        String::from_utf8_lossy(&models.stdout),
        "atlas-1\natlas-2\n",
        "the manifest-ordered catalog prints on stdout"
    );
    assert!(
        String::from_utf8_lossy(&models.stderr).contains(
            "2 model(s) contributed by plugin atlas (static manifest; no fetch, no cache)"
        ),
        "provenance rides stderr: {}",
        String::from_utf8_lossy(&models.stderr)
    );
}

/// The four declared kinds the extension projection is asserted on,
/// shared with `scripts/web-smoke.cjs` so the browser check and this
/// production-path check cannot drift onto different fixtures.
const CONTRIB_FIXTURE: &str = include_str!("fixtures/contrib.json");

/// Panel and status-item are granted; the prompt widget is the
/// deliberate ungranted kind (its content must stay inert, with a
/// reason naming the missing capability), and an unknown tag must be
/// refused rather than rendered. The rows are owned by the id the
/// fixture itself declares — the host derives owner validity from the
/// contribution set it projects, so no plugin has to be installed for
/// this surface.
#[test]
fn fixture_frontend_projects_panel_status_item_and_prompt_widget_inertly() {
    // The guard reads the fixture as JSON, so a formatting change is not
    // a coverage change: only a kind that is really absent fails here.
    let declared: BTreeSet<String> = match parse_json(CONTRIB_FIXTURE.as_bytes()) {
        Ok(JVal::Arr(items)) => items
            .iter()
            .filter_map(|item| item.get("kind").and_then(JVal::as_str).map(str::to_owned))
            .collect(),
        other => panic!("the fixture must be a JSON array of contributions: {other:?}"),
    };
    for kind in ["panel", "status-item", "prompt-widget", "custom-html"] {
        assert!(
            declared.contains(kind),
            "the fixture declares every kind this test asserts on: missing {kind} (declared: {declared:?})"
        );
    }

    let temp = TempDir::new("contrib-kinds");
    let workspace = temp.path().join("workspace");
    // `discover` treats a child with `.wisp-chat` as a project.
    let project = workspace.join("alpha");
    fs::create_dir_all(project.join(".wisp-chat")).expect("project marker");
    let home = temp.path().join("home");
    fs::create_dir_all(&home).expect("home");
    let fixture_path = temp.path().join("contrib.json");
    fs::write(&fixture_path, CONTRIB_FIXTURE).expect("write fixture");

    let credentials = home.join("no-creds.env");
    write_private(&credentials, b"");
    let mut command = Command::new(WISP_BIN);
    command
        .current_dir(&workspace)
        .args([
            "web",
            workspace.to_str().expect("workspace path"),
            "--port",
            "0",
            "--demo",
        ])
        .env_clear()
        .env(
            "PATH",
            std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into()),
        )
        .env("HOME", &home)
        .env(
            "RUSTUP_HOME",
            std::env::var("RUSTUP_HOME").unwrap_or_else(|_| {
                format!("{}/.rustup", std::env::var("HOME").unwrap_or_default())
            }),
        )
        .env(
            "CARGO_HOME",
            std::env::var("CARGO_HOME").unwrap_or_else(|_| {
                format!("{}/.cargo", std::env::var("HOME").unwrap_or_default())
            }),
        )
        .env("WISP_CONFIG_FILE", home.join("config"))
        .env("WISP_PROJECT_CONFIG_FILE", home.join("project-config"))
        .env("WISP_CREDENTIALS_FILE", &credentials)
        .env("WISP_WEB_STATE_DIR", home.join("web-state"))
        .env("WISP_WEB_CONTRIB_FIXTURE", &fixture_path)
        .env("WISP_NO_OPEN", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = command.spawn().expect("spawn wisp web");
    let mut web = WebChild::spawn(child);
    let (origin, token) = web.listening_url(&home);
    let addr = origin.strip_prefix("http://").expect("http origin");

    let (status, raw) = http_get(addr, "/api/v0/extensions?project=alpha", &token);
    assert_eq!(status, 200, "extensions route: {raw}");
    let doc = parse_json(raw.as_bytes()).expect("extensions json");
    assert_eq!(
        doc.get("schema").and_then(JVal::as_str),
        Some("eve/web-extensions-v0")
    );
    let items = match doc.get("items") {
        Some(JVal::Arr(arr)) => arr.clone(),
        other => panic!("expected items: {other:?}"),
    };
    let item = |id: &str| {
        items
            .iter()
            .find(|it| it.get("id").and_then(JVal::as_str) == Some(id))
            .unwrap_or_else(|| panic!("missing item {id}"))
    };
    let text = |it: &JVal, field: &str| {
        it.get(field)
            .and_then(JVal::as_str)
            .unwrap_or_default()
            .to_owned()
    };

    let panel = item("echo-tool/summary");
    assert_eq!(text(panel, "kind"), "panel");
    assert_eq!(text(panel, "capability"), "ui.panel");
    assert_eq!(text(panel, "owner"), "echo-tool");
    assert_eq!(panel.get("available"), Some(&JVal::Bool(true)));
    assert_eq!(
        text(panel, "body"),
        "<script>window.__wispXss=1</script>0 warnings",
        "the panel body is text, never rendered markup"
    );

    let badge = item("echo-tool/badge");
    assert_eq!(text(badge, "kind"), "status-item");
    assert_eq!(text(badge, "capability"), "ui.status-item");
    assert_eq!(badge.get("available"), Some(&JVal::Bool(true)));
    assert_eq!(text(badge, "body"), "clean");

    let widget = item("echo-tool/ask");
    assert_eq!(text(widget, "kind"), "prompt-widget");
    assert_eq!(text(widget, "capability"), "ui.prompt-widget");
    assert_eq!(widget.get("available"), Some(&JVal::Bool(false)));
    assert!(
        text(widget, "reason").contains("ui.prompt-widget"),
        "the refusal names the missing capability: {}",
        text(widget, "reason")
    );
    assert_eq!(text(widget, "body"), "", "ungranted content stays inert");

    let unknown = item("echo-tool/future");
    assert_eq!(unknown.get("available"), Some(&JVal::Bool(false)));
    assert!(
        text(unknown, "reason").contains("Unknown contribution kind"),
        "an unsupported kind is refused, not rendered: {}",
        text(unknown, "reason")
    );
    assert_eq!(text(unknown, "body"), "");
    assert_eq!(items.len(), 4, "no contribution is projected twice");
}

fn install_abi_plugin(
    store: &Path,
    source_root: &Path,
    name: &str,
    method: &str,
    mode: &str,
    abi: bool,
) {
    let source = source_root.join(name);
    fs::create_dir_all(source.join("bin")).unwrap();
    fs::write(source.join("bin/plugin"), FIXTURE).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(source.join("bin/plugin"), fs::Permissions::from_mode(0o755)).unwrap();
    }
    let hash = install::sha256_hex(&source.join("bin/plugin")).unwrap();
    let abi_json = if abi {
        format!(
            ",\"abi\":{{\"protocol\":\"v0\",\"contributions\":[{{\"kind\":\"tool\",\"name\":{}}}],\"tools\":[{{\"name\":{},\"description\":\"local lifecycle fixture\",\"params\":{{\"required\":[],\"optional\":[]}}}}],\"args\":[{}]}}",
            json_string(method),
            json_string(method),
            json_string(mode),
        )
    } else {
        String::new()
    };
    let manifest = format!(
        "{{\"name\":{},\"version\":\"0.1.0\",\"entry\":\"bin/plugin\",\"files\":[{{\"path\":\"bin/plugin\",\"sha256\":\"{}\"}}]{}}}",
        json_string(name),
        hash,
        abi_json
    );
    fs::write(source.join("wisp-plugin.json"), manifest).unwrap();
    let (mut installer, _) = Installer::open(store).unwrap();
    installer
        .install_local(name, &source, &InstallOpts::default())
        .unwrap();
}

/// Writes one local plugin source directory with a chosen version,
/// ABI descriptor, and optional build script, ready for `wisp plugin
/// add` or `update`.
fn write_abi_source(
    source_root: &Path,
    name: &str,
    version: &str,
    method: &str,
    mode: &str,
    abi: bool,
    build: Option<&str>,
) -> PathBuf {
    let source = source_root.join(format!("{name}-{version}"));
    fs::create_dir_all(source.join("bin")).unwrap();
    fs::write(
        source.join("Cargo.toml"),
        format!("[package]\nname = \"{name}\"\nversion = \"{version}\"\n"),
    )
    .unwrap();
    fs::write(source.join("bin/plugin"), FIXTURE).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(source.join("bin/plugin"), fs::Permissions::from_mode(0o755)).unwrap();
    }
    let hash = install::sha256_hex(&source.join("bin/plugin")).unwrap();
    let abi_json = if abi {
        format!(
            ",\"abi\":{{\"protocol\":\"v0\",\"contributions\":[{{\"kind\":\"tool\",\"name\":{}}}],\"tools\":[{{\"name\":{},\"description\":\"local lifecycle fixture\",\"params\":{{\"required\":[],\"optional\":[]}}}}],\"args\":[{}]}}",
            json_string(method),
            json_string(method),
            json_string(mode),
        )
    } else {
        String::new()
    };
    let build_json = match build {
        Some(script) => format!(",\"build\":{{\"script\":{}}}", json_string(script)),
        None => String::new(),
    };
    let manifest = format!(
        "{{\"name\":{},\"version\":{},\"entry\":\"bin/plugin\",\"files\":[{{\"path\":\"bin/plugin\",\"sha256\":\"{}\"}}]{}{}}}",
        json_string(name),
        json_string(version),
        hash,
        abi_json,
        build_json
    );
    fs::write(source.join("wisp-plugin.json"), manifest).unwrap();
    source
}

/// A provider contribution with a static declared catalog: the
/// plugin answers no calls in this test — `wisp models` reads the
/// manifest, never the process.
fn install_provider_plugin(
    store: &Path,
    source_root: &Path,
    name: &str,
    provider: &str,
    models: &[&str],
) {
    let source = source_root.join(name);
    fs::create_dir_all(source.join("bin")).unwrap();
    fs::write(source.join("bin/plugin"), FIXTURE).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(source.join("bin/plugin"), fs::Permissions::from_mode(0o755)).unwrap();
    }
    let hash = install::sha256_hex(&source.join("bin/plugin")).unwrap();
    let catalog = models
        .iter()
        .map(|model| json_string(model))
        .collect::<Vec<_>>()
        .join(",");
    let manifest = format!(
        "{{\"name\":{},\"version\":\"0.1.0\",\"entry\":\"bin/plugin\",\"files\":[{{\"path\":\"bin/plugin\",\"sha256\":\"{}\"}}],\"abi\":{{\"protocol\":\"v0\",\"contributions\":[{{\"kind\":\"provider\",\"name\":{},\"models\":[{catalog}]}}],\"tools\":[],\"args\":[]}}}}",
        json_string(name),
        hash,
        json_string(provider),
    );
    fs::write(source.join("wisp-plugin.json"), manifest).unwrap();
    let (mut installer, _) = Installer::open(store).unwrap();
    installer
        .install_local(name, &source, &InstallOpts::default())
        .unwrap();
}

fn install_legacy_plugin(store: &Path, source_root: &Path, name: &str) {
    let source = source_root.join(name);
    fs::create_dir_all(source.join("bin")).unwrap();
    fs::write(source.join("bin/plugin"), b"legacy\n").unwrap();
    let hash = install::sha256_hex(&source.join("bin/plugin")).unwrap();
    fs::write(
        source.join("wisp-plugin.json"),
        format!(
            "{{\"name\":\"{name}\",\"version\":\"0.1.0\",\"entry\":\"bin/plugin\",\"files\":[{{\"path\":\"bin/plugin\",\"sha256\":\"{hash}\"}}]}}"
        ),
    )
    .unwrap();
    let (mut installer, _) = Installer::open(store).unwrap();
    installer
        .install_local(name, &source, &InstallOpts::default())
        .unwrap();
}

fn run_wisp(
    project: &Path,
    home: &Path,
    config: &Path,
    trust: &Path,
    marker: Option<&Path>,
    provider: Option<(&Path, &str)>,
    args: &[&str],
) -> Output {
    let mut command = Command::new(WISP_BIN);
    command
        .current_dir(project)
        .args(args)
        .env_clear()
        .env(
            "PATH",
            std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_owned()),
        )
        .env("HOME", home)
        .env(
            "RUSTUP_HOME",
            std::env::var("RUSTUP_HOME").unwrap_or_else(|_| {
                format!("{}/.rustup", std::env::var("HOME").unwrap_or_default())
            }),
        )
        .env(
            "CARGO_HOME",
            std::env::var("CARGO_HOME").unwrap_or_else(|_| {
                format!("{}/.cargo", std::env::var("HOME").unwrap_or_default())
            }),
        )
        .env("WISP_CONFIG_FILE", config)
        .env("WISP_TRUST_FILE", trust)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(marker) = marker {
        command.env("WISP_TEST_PLUGIN_MARKER", marker);
    }
    if let Some((credentials, base_url)) = provider {
        command
            .env("WISP_CREDENTIALS_FILE", credentials)
            .env("WISP_PROVIDER_MOCK_API_KEY", "loopback-key")
            .env("WISP_PROVIDER_MOCK_BASE_URL", base_url);
    }
    let mut child = command.spawn().expect("spawn wisp");
    let deadline = Instant::now() + PROCESS_TIMEOUT;
    loop {
        match child.try_wait().expect("poll wisp") {
            Some(_) => break,
            None if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
            None => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("wisp timed out after {PROCESS_TIMEOUT:?}: {args:?}");
            }
        }
    }
    child.wait_with_output().expect("collect wisp output")
}

/// The newest modification time under a directory, or `None` when it
/// cannot be read.
fn newest_mtime(dir: &Path) -> Option<std::time::SystemTime> {
    let mut newest = None;
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&next) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
                continue;
            }
            if let Ok(modified) = entry.metadata().and_then(|m| m.modified()) {
                newest = Some(match newest {
                    Some(seen) if seen >= modified => seen,
                    _ => modified,
                });
            }
        }
    }
    newest
}

fn ensure_loadout_binaries() {
    let profile = Path::new(WISP_BIN).parent().expect("wisp profile");
    let target = profile.parent().expect("cargo target");
    // Rebuilt when a plugin source is newer than the binary, never
    // "the file exists, skip": a stale binary from an earlier revision
    // makes every plugin-behaviour test pass against code that no longer
    // exists. Rebuilding unconditionally would serialise every test binary
    // behind cargo's build lock, so the mtime comparison decides.
    let crates = ["fs", "bash", "git"];
    let bins = ["wisp-fs", "wisp-bash", "wisp-git"];
    let newest_source = crates
        .iter()
        .filter_map(|name| {
            let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../..")
                .join("crates")
                .join(name)
                .join("src");
            newest_mtime(&dir)
        })
        .max();
    let stale = match newest_source {
        Some(source) => bins.iter().any(|name| {
            let binary = profile.join(name);
            match std::fs::metadata(&binary).and_then(|m| m.modified()) {
                Ok(built) => built <= source,
                Err(_) => true,
            }
        }),
        None => true,
    };
    if !stale {
        return;
    }
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut build = Command::new(cargo);
    build
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .args([
            "build",
            "--locked",
            "--offline",
            "--bins",
            "-p",
            "fs",
            "-p",
            "bash",
            "-p",
            "git",
            "--target-dir",
        ])
        .arg(target)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = build.spawn().expect("spawn sibling build");
    let deadline = Instant::now() + Duration::from_secs(180);
    loop {
        match child.try_wait().expect("poll sibling build") {
            Some(_) => break,
            None if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
            None => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("sibling build exceeded 180 seconds");
            }
        }
    }
    let output = child.wait_with_output().expect("collect sibling build");
    assert!(
        output.status.success(),
        "sibling build failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn start_provider(
    responses: Vec<String>,
) -> (String, Receiver<String>, JoinHandle<Result<(), String>>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind provider");
    let address = listener.local_addr().expect("provider address");
    let (requests, received) = mpsc::channel();
    let handle = thread::spawn(move || serve_provider(listener, responses, requests));
    (format!("http://{address}"), received, handle)
}

fn serve_provider(
    listener: TcpListener,
    responses: Vec<String>,
    requests: mpsc::Sender<String>,
) -> Result<(), String> {
    listener
        .set_nonblocking(true)
        .map_err(|error| error.to_string())?;
    let deadline = Instant::now() + SERVER_DEADLINE;
    for (index, body) in responses.into_iter().enumerate() {
        let stream = loop {
            if Instant::now() >= deadline {
                return Err(format!("provider request {index} timed out"));
            }
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(2));
                }
                Err(error) => return Err(error.to_string()),
            }
        };
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .map_err(|error| error.to_string())?;
        stream
            .set_write_timeout(Some(Duration::from_secs(10)))
            .map_err(|error| error.to_string())?;
        let request = read_http_request(&stream).map_err(|error| error.to_string())?;
        requests
            .send(request)
            .map_err(|error| format!("record provider request: {error}"))?;
        let response = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let mut stream = stream;
        stream
            .write_all(response.as_bytes())
            .map_err(|error| error.to_string())?;
        stream.flush().map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn read_http_request(mut stream: &TcpStream) -> std::io::Result<String> {
    let mut request = Vec::new();
    let mut buffer = [0_u8; 4096];
    let header_end = loop {
        let count = stream.read(&mut buffer)?;
        if count == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "request ended before headers",
            ));
        }
        request.extend_from_slice(&buffer[..count]);
        if let Some(position) = request.windows(4).position(|value| value == b"\r\n\r\n") {
            break position + 4;
        }
    };
    let headers = String::from_utf8_lossy(&request[..header_end]).to_ascii_lowercase();
    let content_length = headers
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|value| value.trim().parse::<usize>().ok())
        .ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, "missing content-length")
        })?;
    while request.len() < header_end + content_length {
        let count = stream.read(&mut buffer)?;
        if count == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "request ended in body",
            ));
        }
        request.extend_from_slice(&buffer[..count]);
    }
    Ok(String::from_utf8_lossy(&request[header_end..header_end + content_length]).into_owned())
}

fn text_response(text: &str) -> String {
    let content = json_string(text);
    format!(
        "data: {{\"choices\":[{{\"delta\":{{\"content\":{content}}},\"finish_reason\":null}}]}}\n\ndata: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\ndata: [DONE]\n\n"
    )
}

fn tool_response(method: &str) -> String {
    tool_response_with_id("call-local", method)
}

fn tool_response_with_id(id: &str, method: &str) -> String {
    let id = json_string(id);
    let name = json_string(method);
    format!(
        "data: {{\"choices\":[{{\"delta\":{{\"tool_calls\":[{{\"index\":0,\"id\":{id},\"function\":{{\"name\":{name},\"arguments\":\"{{}}\"}}}}]}},\"finish_reason\":null}}]}}\n\ndata: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"tool_calls\"}}]}}\n\ndata: [DONE]\n\n"
    )
}

fn json_string(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len() + 2);
    escaped.push('"');
    for character in value.chars() {
        match character {
            '"' => escaped.push_str("\\\""),
            '\\' => escaped.push_str("\\\\"),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            character if character.is_control() => {
                escaped.push_str(&format!("\\u{:04x}", character as u32));
            }
            character => escaped.push(character),
        }
    }
    escaped.push('"');
    escaped
}

fn write_config(path: &Path, text: &str) {
    write_private(path, text.as_bytes());
}

fn write_private(path: &Path, bytes: &[u8]) {
    fs::write(path, bytes).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }
}

fn marker_text(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_default()
}

fn enabled_contains(store: &Path, name: &str) -> bool {
    fs::read_to_string(store.join("enabled"))
        .unwrap_or_default()
        .lines()
        .any(|line| line.trim() == name)
}

fn assert_success(label: &str, output: &Output) {
    assert!(
        output.status.success(),
        "{label} failed: status={:?}\nstdout={}\nstderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// One JSON GET against the web companion's own origin, using the same
/// header the browser carries. The server closes each connection, so
/// reading to EOF is the response.
fn http_get(addr: &str, path_query: &str, token: &str) -> (u16, String) {
    let request =
        format!("GET {path_query} HTTP/1.1\r\nHost: {addr}\r\nX-Wisp-Token: {token}\r\n\r\n");
    // The listener is bound before the link is printed, so a connection
    // queues behind accept() rather than racing it: one attempt, and a
    // transport failure fails the test instead of being retried over a
    // dead child.
    http_exchange(addr, &request).unwrap_or_else(|error| panic!("GET {path_query} failed: {error}"))
}

fn http_exchange(addr: &str, request: &str) -> Result<(u16, String), String> {
    let mut stream = TcpStream::connect(addr).map_err(|error| error.to_string())?;
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .map_err(|error| error.to_string())?;
    stream
        .write_all(request.as_bytes())
        .map_err(|error| error.to_string())?;
    let mut raw = Vec::new();
    stream
        .read_to_end(&mut raw)
        .map_err(|error| error.to_string())?;
    let text = String::from_utf8_lossy(&raw).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").ok_or("no header terminator")?;
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or("no status code")?;
    Ok((status, body.to_owned()))
}

/// A spawned `wisp web` child that never outlives its test.
///
/// The stdout pipe stays owned here for the child's lifetime. The
/// companion keeps printing after its link line (`Workspace root: …`),
/// so dropping the read end early turns that `println!` into
/// `Broken pipe`, which panics the server (rc=101) just before the
/// request the test is about to make — an intermittent ECONNREFUSED
/// that no client-side retry can recover.
struct WebChild {
    child: std::process::Child,
    stdout: Option<BufReader<std::process::ChildStdout>>,
}

impl WebChild {
    fn spawn(mut child: std::process::Child) -> Self {
        let stdout = child.stdout.take().map(BufReader::new);
        Self { child, stdout }
    }

    /// Reads the private link the server prints first, failing with the
    /// child's stderr rather than hanging when startup dies.
    fn listening_url(&mut self, home: &Path) -> (String, String) {
        let reader = self.stdout.as_mut().expect("stdout pipe");
        let deadline = Instant::now() + SERVER_DEADLINE;
        let mut line = String::new();
        loop {
            line.clear();
            let read = reader.read_line(&mut line).expect("read listening line");
            if read == 0 {
                let mut stderr = String::new();
                if let Some(mut err) = self.child.stderr.take() {
                    let _ = err.read_to_string(&mut stderr);
                }
                panic!("wisp web exited before printing its link (home {home:?}): {stderr}");
            }
            let Some(url) = line.trim().strip_prefix("Wisp web companion listening at ") else {
                assert!(
                    Instant::now() < deadline,
                    "wisp web printed no link before {SERVER_DEADLINE:?}: {line:?}"
                );
                continue;
            };
            let (origin, token) = url.split_once("/#").expect("token fragment");
            return (origin.to_owned(), token.to_owned());
        }
    }
}

impl Drop for WebChild {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let unique = format!(
            "{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let path = std::env::temp_dir().join("wisp-local-plugins").join(unique);
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}
