//! `wisp-fs` against temporary workspaces through the supervised
//! subprocess path: exact edits, stale/ambiguous conflicts, denial
//! before dispatch, limits, and failures. No sleeps: every wait is a
//! supervisor-side deadline.
#![allow(clippy::unwrap_used)]

use corelib::ids::PluginId;
use fs::{descriptors, manifest, MAX_LIST_ENTRIES, MAX_READ_BYTES, MAX_WRITE_BYTES, METHODS};
use pluginapi::approval::{ApprovalGate, ApprovalPolicy, PolicyRule, ToolCatalog};
use pluginapi::registry::{Activator, Disposable, Registry};
use std::path::{Path, PathBuf};
use std::time::Duration;
use supervise::{CallFailure, SuperviseConfig, Supervisor};

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_wisp-fs"))
}

fn plugin() -> PluginId {
    PluginId::new("p-fs").unwrap()
}

fn config() -> SuperviseConfig {
    SuperviseConfig {
        handshake_deadline: Duration::from_secs(5),
        shutdown_grace: Duration::from_secs(1),
        stderr_cap_bytes: 4096,
        max_restarts: 0,
        restart_base: Duration::ZERO,
        restart_max: Duration::ZERO,
    }
}

fn workspace(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "wisp-fs-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn spawn(root: &Path) -> Supervisor {
    let mut supervised = Supervisor::new(config());
    supervised
        .spawn(plugin(), &bin(), &[root.display().to_string()])
        .expect("wisp-fs spawns");
    supervised
}

fn call(supervised: &mut Supervisor, method: &str, params: &str) -> Result<Vec<u8>, i32> {
    call_failure(supervised, method, params).map_err(|failure| failure.code)
}

/// The vocabulary a denial can be written in: grammatical negation, the
/// negative auxiliaries ("n't " covers won't, isn't, doesn't, can't) and the
/// predicates that deny a thing outright. Both denial rules read this one
/// list, so a word added here works wherever a denial can appear.
const DENIALS: [&str; 16] = [
    "not ",
    "n't ",
    "never ",
    "cannot",
    "unsupported",
    "disallowed",
    "invalid",
    "rejected",
    "refused",
    "forbidden",
    "prohibited",
    "banned",
    "unusable",
    "unavailable",
    "useless",
    "fails",
];

/// The same call, keeping the whole error reply. A `path` is
/// caller-controlled text that lands inside a frame message, and
/// `Frame::validate` rejects a message over 1024 bytes or holding
/// `"`, `\\`, or a byte outside 32..=126 — so this is what tells
/// `-32010` apart from an uncorrelated `-32603`.
fn call_failure(
    supervised: &mut Supervisor,
    method: &str,
    params: &str,
) -> Result<Vec<u8>, CallFailure> {
    supervised
        .call(&plugin(), method, params.as_bytes(), Duration::from_secs(5))
        .expect("transport works")
}

/// Escapes a path for the hand-built JSON param object. A raw control
/// byte is refused by the params parser as `-32602`, so a hostile
/// path reaches the plugin only through its JSON escape forms.
fn json_path(path: &Path) -> String {
    path.display()
        .to_string()
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

fn read_file(root: &Path, name: &str) -> Vec<u8> {
    std::fs::read(root.join(name)).expect("fixture reads back")
}

#[test]
fn write_edit_read_roundtrip_is_exact() {
    let root = workspace("roundtrip");
    let mut supervised = spawn(&root);
    let path = root.join("note.txt").display().to_string();
    let receipt = call(
        &mut supervised,
        "fs/write",
        &format!(r#"{{"path": "{path}", "content": "alpha\nbeta\ngamma\n"}}"#),
    )
    .expect("write works");
    assert_eq!(receipt, b"wrote 17 bytes");
    let out = call(
        &mut supervised,
        "fs/edit",
        &format!(r#"{{"path": "{path}", "expected": "beta", "replacement": "BETA"}}"#),
    )
    .expect("edit works");
    assert_eq!(out, b"replaced 1 occurrence");
    assert_eq!(read_file(&root, "note.txt"), b"alpha\nBETA\ngamma\n");
    let out = call(
        &mut supervised,
        "fs/read",
        &format!(r#"{{"path": "{path}", "offset": 6, "limit": 4}}"#),
    )
    .expect("read works");
    assert_eq!(out, b"BETA");
    let out = call(
        &mut supervised,
        "fs/list",
        &format!(r#"{{"path": "{}"}}"#, root.display()),
    )
    .expect("list works");
    assert_eq!(out, b"note.txt");
}

#[test]
fn stale_and_ambiguous_edits_conflict_without_writing() {
    let root = workspace("conflict");
    let mut supervised = spawn(&root);
    let path = root.join("f.txt").display().to_string();
    call(
        &mut supervised,
        "fs/write",
        &format!(r#"{{"path": "{path}", "content": "one two one"}}"#),
    )
    .expect("write works");
    // Changed underneath: expected text gone.
    let code = call(
        &mut supervised,
        "fs/edit",
        &format!(r#"{{"path": "{path}", "expected": "three", "replacement": "3"}}"#),
    )
    .expect_err("stale edit conflicts");
    assert_eq!(code, -32012);
    // Present twice: ambiguous.
    let code = call(
        &mut supervised,
        "fs/edit",
        &format!(r#"{{"path": "{path}", "expected": "one", "replacement": "1"}}"#),
    )
    .expect_err("ambiguous edit conflicts");
    assert_eq!(code, -32012);
    assert_eq!(read_file(&root, "f.txt"), b"one two one");
}

/// An absolute path outside the root is refused *with a way forward*.
///
/// The bare `outside-root: path escapes the plugin root` told a model
/// nothing it could act on: a live session asked for `/`, got that
/// refusal, retried the same spelling, and then answered `unknown`. The
/// message now names the accepted form, and this pins it — a message the
/// model can read is a message worth testing.
#[test]
fn an_absolute_path_outside_the_root_names_the_accepted_form() {
    let root = workspace("hint");
    let mut supervised = spawn(&root);
    let failure = call_failure(&mut supervised, "fs/list", r#"{"path": "/"}"#)
        .expect_err("the filesystem root is not the plugin root");
    assert_eq!(failure.code, -32011, "still the outside-root code");
    // The refusal has to be actionable, not a fixed phrase: it must say
    // the accepted form is a path relative to the plugin root and show
    // one. A rewording that still does both passes; a bare "denied"
    // does not.
    assert!(
        file_raw_refusal_hints(&failure.message),
        "the refusal names the accepted form and gives an example: {}",
        failure.message
    );
    // And the form it names really works, so the hint is not a lie.
    std::fs::write(root.join("note.txt"), b"inside").unwrap();
    assert_eq!(read_file(&root, "note.txt"), b"inside");
    assert_eq!(
        call(&mut supervised, "fs/list", r#"{"path": "."}"#).expect("the root lists"),
        {
            let mut names = std::fs::read_dir(&root)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect::<Vec<_>>();
            names.sort();
            names.join("\n").into_bytes()
        }
    );
}

#[test]
fn escapes_are_refused_and_relative_paths_resolve_under_the_root() {
    let root = workspace("escape");
    let outside = workspace("escape-out");
    std::fs::write(outside.join("secret.txt"), b"secret").unwrap();
    std::fs::write(root.join("note.txt"), b"inside").unwrap();
    // Symlink inside the root pointing outside.
    #[cfg(unix)]
    std::os::unix::fs::symlink(outside.join("secret.txt"), root.join("link.txt")).unwrap();
    let mut supervised = spawn(&root);
    let evil = outside.join("secret.txt").display().to_string();
    // Absolute outside path: refused even though it exists.
    let code = call(
        &mut supervised,
        "fs/read",
        &format!(r#"{{"path": "{evil}"}}"#),
    )
    .expect_err("outside absolute refused");
    assert_eq!(code, -32011);
    // A path relative to the root resolves: the tool descriptions
    // promise "a file under the plugin root", the model is never told
    // what that root's absolute path is, and a model therefore cannot
    // spell anything else. This assertion used to say "relative
    // refused", but it only ever exercised a file that did not exist,
    // so the refusal it pinned was about the spelling rather than the
    // escape it was meant to protect. The escape assertions below are
    // the contract that actually matters, and they are unchanged.
    assert_eq!(read_file(&root, "note.txt"), b"inside");
    assert_eq!(
        call(&mut supervised, "fs/read", r#"{"path": "note.txt"}"#).expect("relative inside reads"),
        b"inside".to_vec()
    );
    // Relative traversal that escapes: refused, not folded.
    let code = call(
        &mut supervised,
        "fs/read",
        r#"{"path": "../escape-out/secret.txt"}"#,
    )
    .expect_err("relative traversal refused");
    assert_eq!(code, -32011);
    // Parent traversal that escapes: refused.
    let traversal = format!(
        "{}/../{}/secret.txt",
        root.display(),
        outside.file_name().unwrap().display()
    );
    let code = call(
        &mut supervised,
        "fs/read",
        &format!(r#"{{"path": "{traversal}"}}"#),
    )
    .expect_err("traversal refused");
    assert_eq!(code, -32011);
    #[cfg(unix)]
    {
        let link = root.join("link.txt").display().to_string();
        let code = call(
            &mut supervised,
            "fs/read",
            &format!(r#"{{"path": "{link}"}}"#),
        )
        .expect_err("symlink escape refused");
        assert_eq!(code, -32011);
    }
}

#[cfg(unix)]
#[test]
fn absolute_paths_through_symlinked_ancestors_resolve_under_the_root() {
    let parent = workspace("alias-parent");
    let root = parent.join("root");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("note.txt"), b"before\n").unwrap();
    let alias = parent.join("alias");
    std::os::unix::fs::symlink(&root, &alias).unwrap();
    let mut supervised = spawn(&root);
    // macOS temp roots are symlinks (/var -> /private/var), so an absolute
    // path can name the canonical root through a symlinked ancestor.
    let through_alias = alias.join("note.txt");
    assert_eq!(
        call(
            &mut supervised,
            "fs/read",
            &format!(r#"{{"path": "{}"}}"#, json_path(&through_alias)),
        )
        .expect("absolute path through a symlinked ancestor reads"),
        b"before\n".to_vec()
    );
    let edit = call(
        &mut supervised,
        "fs/edit",
        &format!(
            r#"{{"path": "{}", "expected": "before", "replacement": "after"}}"#,
            json_path(&through_alias)
        ),
    )
    .expect("absolute path through a symlinked ancestor edits");
    assert_eq!(edit, b"replaced 1 occurrence");
    assert_eq!(read_file(&root, "note.txt"), b"after\n");
    let created = alias.join("created.txt");
    call(
        &mut supervised,
        "fs/write",
        &format!(r#"{{"path": "{}", "content": "new"}}"#, json_path(&created)),
    )
    .expect("absolute path through a symlinked ancestor writes");
    assert_eq!(read_file(&root, "created.txt"), b"new");
    let outside = workspace("alias-outside");
    std::fs::write(outside.join("secret.txt"), b"secret").unwrap();
    let escape = parent.join("escape");
    std::os::unix::fs::symlink(&outside, &escape).unwrap();
    let failure = call_failure(
        &mut supervised,
        "fs/read",
        &format!(r#"{{"path": "{}"}}"#, json_path(&escape.join("secret.txt"))),
    )
    .expect_err("symlinked absolute path outside the root is refused");
    assert_eq!(failure.code, -32011);
}

#[test]
fn denied_write_never_reaches_the_plugin() {
    let root = workspace("deny");
    std::fs::write(root.join("keep.txt"), b"keep").unwrap();
    // Host-side policy denies fs/write before any dispatch.
    #[derive(Debug)]
    struct NullHandle;
    impl Disposable for NullHandle {
        fn describe(&self) -> String {
            "null".to_string()
        }
        fn dispose(self: Box<Self>) -> Result<(), String> {
            Ok(())
        }
    }
    let staged_manifest = manifest();
    let mut registry = Registry::new();
    let staged = registry
        .stage(staged_manifest.id, staged_manifest.contributions)
        .expect("shapes are valid");
    let activators: Vec<Activator> = (0..4)
        .map(|_| {
            let maker: Activator =
                Box::new(move || Ok(Box::new(NullHandle) as Box<dyn Disposable>));
            maker
        })
        .collect();
    registry.activate(staged, activators).expect("commits");
    let catalog =
        ToolCatalog::build(&registry, descriptors()).expect("catalog builds from descriptors");
    // All four served methods have catalog entries.
    for method in METHODS {
        assert!(catalog.get(method).is_some(), "{method} is approved-shape");
    }
    let policy =
        ApprovalPolicy::new(PolicyRule::Allow).with_rule("fs/write".to_string(), PolicyRule::Deny);
    let mut gate = ApprovalGate::new(catalog, policy);
    let path = root.join("keep.txt").display().to_string();
    let args = format!(r#"{{"path": "{path}", "content": "changed"}}"#);
    let error = gate.check("fs/write", args.as_bytes()).unwrap_err();
    assert!(
        matches!(error, pluginapi::approval::ApprovalError::Denied { .. }),
        "write denies, got {error:?}"
    );
    assert_eq!(read_file(&root, "keep.txt"), b"keep");
}

#[test]
fn limits_and_failures_map_to_taxonomy() {
    let root = workspace("limits");
    let mut supervised = spawn(&root);
    let path = root.join("big.txt").display().to_string();
    // Read limit over the cap.
    let code = call(
        &mut supervised,
        "fs/read",
        &format!(r#"{{"path": "{path}", "limit": {}}}"#, MAX_READ_BYTES + 1),
    )
    .expect_err("over-cap read refused");
    assert_eq!(code, -32013);
    // Write content over the cap.
    let big = "x".repeat(MAX_WRITE_BYTES + 1);
    let code = call(
        &mut supervised,
        "fs/write",
        &format!(r#"{{"path": "{path}", "content": "{big}"}}"#),
    )
    .expect_err("over-cap write refused");
    assert_eq!(code, -32013);
    assert!(
        !root.join("big.txt").exists(),
        "refused write creates nothing"
    );
    // Missing file.
    let code = call(
        &mut supervised,
        "fs/read",
        &format!(r#"{{"path": "{path}"}}"#),
    )
    .expect_err("missing read fails");
    assert_eq!(code, -32010);
    // Missing parent on write.
    let nested = root.join("nope").join("f.txt").display().to_string();
    let code = call(
        &mut supervised,
        "fs/write",
        &format!(r#"{{"path": "{nested}", "content": "x"}}"#),
    )
    .expect_err("missing parent fails");
    assert_eq!(code, -32010);
    // Offset past end.
    call(
        &mut supervised,
        "fs/write",
        &format!(r#"{{"path": "{path}", "content": "abc"}}"#),
    )
    .expect("small write works");
    let code = call(
        &mut supervised,
        "fs/read",
        &format!(r#"{{"path": "{path}", "offset": 4}}"#),
    )
    .expect_err("offset past end fails");
    assert_eq!(code, -32013);
    // Directory listed as file and vice versa.
    let code = call(
        &mut supervised,
        "fs/read",
        &format!(r#"{{"path": "{}"}}"#, root.display()),
    )
    .expect_err("dir-as-file fails");
    assert_eq!(code, -32014);
    let code = call(
        &mut supervised,
        "fs/list",
        &format!(r#"{{"path": "{path}"}}"#),
    )
    .expect_err("file-as-dir fails");
    assert_eq!(code, -32014);
    // Malformed params and unknown method.
    let code = call(&mut supervised, "fs/read", r#"{"path": 7}"#).expect_err("bad params fail");
    assert_eq!(code, -32602);
    let code = call(
        &mut supervised,
        "fs/rm",
        &format!(r#"{{"path": "{path}"}}"#),
    )
    .expect_err("unknown method fails");
    assert_eq!(code, -32601);
}

#[test]
fn list_overflow_stops_at_the_cap() {
    let root = workspace("listcap");
    for n in 0..=MAX_LIST_ENTRIES {
        std::fs::write(root.join(format!("f{n:05}")), b"x").unwrap();
    }
    let mut supervised = spawn(&root);
    let code = call(
        &mut supervised,
        "fs/list",
        &format!(r#"{{"path": "{}"}}"#, root.display()),
    )
    .expect_err("over-cap list refused");
    assert_eq!(code, -32013);
}

/// The shared conformance suite runs the production binary:
/// protocol + clean shutdown + one read roundtrip. Semantic
/// edge cases stay in the tests above; the suite pins the
/// common contract so drift fails here first.
#[test]
fn shared_conformance_suite() {
    use conformance::{PluginTarget, Suite, ToolCase, ToolExpect};
    let root = workspace("conform");
    std::fs::write(root.join("note.txt"), b"alpha\n").unwrap();
    let target = PluginTarget::new(bin(), vec![root.display().to_string()]);
    let params = format!(r#"{{"path": "{}"}}"#, root.join("note.txt").display());
    let report = Suite::new(Default::default())
        .protocol()
        .lifecycle()
        .tools(vec![ToolCase {
            method: "fs/read".to_string(),
            params_json: params,
            expect: ToolExpect::OkEquals(b"alpha\n".to_vec()),
        }])
        .run(&target);
    assert_eq!(report.failed(), 0, "{}", report.render(&target));
}

/// Planted temp siblings never hijack a write: `create_new` turns
/// every collision into a retry, so sentinels stay intact and the
/// call either lands exactly or refuses cleanly with no temp left.
#[cfg(unix)]
#[test]
fn planted_temp_symlinks_never_hijack_writes() {
    use std::os::unix::fs::symlink;
    let root = workspace("hijack");
    let pid = std::process::id();
    let mut sentinels = Vec::new();
    for k in 0..110 {
        let sentinel = root.join(format!("sentinel-{k}"));
        std::fs::write(&sentinel, format!("untouched-{k}")).unwrap();
        symlink(&sentinel, root.join(format!(".wisp-fs-{pid}-{k}.tmp"))).unwrap();
        sentinels.push(sentinel);
    }
    let mut supervised = spawn(&root);
    let target = root.join("file.txt").display().to_string();
    let outcome = call(
        &mut supervised,
        "fs/write",
        &format!(r#"{{"path": "{target}", "content": "landed"}}"#),
    );
    for (k, sentinel) in sentinels.iter().enumerate() {
        assert_eq!(
            std::fs::read(sentinel).unwrap(),
            format!("untouched-{k}").into_bytes(),
            "sentinel {k} never received the write"
        );
    }
    match outcome {
        Ok(_) => assert_eq!(
            std::fs::read(root.join("file.txt")).unwrap(),
            b"landed",
            "winning attempt lands exactly"
        ),
        Err(_) => assert!(
            !root.join("file.txt").exists(),
            "refused write leaves no target"
        ),
    }
    // Leftover scan excludes exactly the planted symlinks: any
    // other temp file is a real leftover from the write itself.
    let planted: std::collections::HashSet<String> = (0..110)
        .map(|k| format!(".wisp-fs-{pid}-{k}.tmp"))
        .collect();
    let leftovers: Vec<_> = std::fs::read_dir(&root)
        .unwrap()
        .filter_map(|entry| entry.ok().map(|entry| entry.file_name()))
        .filter(|name| {
            let name = name.to_string_lossy();
            name.ends_with(".tmp") && !planted.contains(name.as_ref())
        })
        .collect();
    assert!(leftovers.is_empty(), "no temp left: {leftovers:?}");
    let _ = std::fs::remove_dir_all(&root);
}

/// Concurrent writers never interleave: rename atomicity means the
/// final bytes equal exactly one full payload, never a mixture.
#[test]
fn concurrent_writes_land_whole() {
    let root = workspace("racer");
    let target = root.join("shared.txt").display().to_string();
    let handles: Vec<_> = (0..16)
        .map(|n| {
            let root = root.clone();
            let target = target.clone();
            std::thread::spawn(move || {
                let mut supervised = spawn(&root);
                let payload = format!("payload-{n:02}-{}", "x".repeat(1000));
                call(
                    &mut supervised,
                    "fs/write",
                    &format!(r#"{{"path": "{target}", "content": "{payload}"}}"#),
                )
                .expect("write lands");
                payload
            })
        })
        .collect();
    let mut payloads = Vec::new();
    for handle in handles {
        payloads.push(handle.join().expect("writer joins"));
    }
    let final_bytes = std::fs::read(root.join("shared.txt")).unwrap();
    assert!(
        payloads.iter().any(|p| p.as_bytes() == final_bytes),
        "final bytes are one whole payload, never mixed"
    );
    let leftovers: Vec<_> = std::fs::read_dir(&root)
        .unwrap()
        .filter_map(|entry| entry.ok().map(|entry| entry.file_name()))
        .filter(|name| name.to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "no temp left: {leftovers:?}");
    let _ = std::fs::remove_dir_all(&root);
}

/// Reads window quadratically-large files: seek plus take returns
/// the exact window without loading the file.
#[test]
fn read_windows_large_files() {
    let root = workspace("window");
    let body: Vec<u8> = (0..262_144u32).map(|n| (n % 251) as u8).collect();
    std::fs::write(root.join("big.bin"), &body).unwrap();
    let mut supervised = spawn(&root);
    let path = root.join("big.bin").display().to_string();
    let window = call(
        &mut supervised,
        "fs/read",
        &format!(r#"{{"path": "{path}", "offset": 200000, "limit": 100}}"#),
    )
    .expect("window reads");
    assert_eq!(window, body[200000..200100], "exact window bytes");
    let _ = std::fs::remove_dir_all(&root);
}

/// Edits refuse inputs over the output cap without scanning them:
/// the file is untouched and the refusal names the bound.
#[test]
fn edit_refuses_oversize_inputs() {
    let root = workspace("editcap");
    let mut body = vec![b'y'; MAX_WRITE_BYTES + 1];
    body[100..107].copy_from_slice(b"needle!");
    std::fs::write(root.join("huge.txt"), &body).unwrap();
    let mut supervised = spawn(&root);
    let path = root.join("huge.txt").display().to_string();
    let code = call(
        &mut supervised,
        "fs/edit",
        &format!(r#"{{"path": "{path}", "expected": "needle!", "replacement": "x"}}"#),
    )
    .expect_err("oversize input refused");
    assert_eq!(code, -32013, "too-large refusal");
    assert_eq!(
        std::fs::read(root.join("huge.txt")).unwrap(),
        body,
        "refused edit writes nothing"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// A `path` is caller-controlled text that the plugin pastes into its
/// `-32010` message, and `Frame::validate` rejects a message over
/// 1024 bytes or holding `"`, `\`, or a byte outside 32..=126.
/// Nothing asserted that path was folded or capped, so all three
/// hostile shapes answered an uncorrelated `-32603
/// invalid_handler_output` and lost both the code and the path. Every
/// earlier fixture used a short, tame name under a temp root.
///
/// The three shapes are distinct causes, so all three are pinned: a
/// quote in one component, a backslash in one component, and a
/// nested path over the message limit (legal — each component stays
/// well under `NAME_MAX`, so the kernel accepts it and the reply is
/// what breaks).
#[test]
fn a_hostile_fs_path_still_answers_not_found() {
    /// The frame layer's own predicate, restated so this test fails
    /// with the offending message rather than as a bare -32603.
    fn encodes_as_a_token(message: &str) -> bool {
        !message.is_empty()
            && message.len() <= 1024
            && message
                .bytes()
                .all(|b| (32..=126).contains(&b) && b != b'"' && b != b'\\')
    }

    let root = workspace("hostile");
    let mut supervised = spawn(&root);

    let quote = root.join("qu\"ote");
    let backslash = root.join("back\\slash");
    let nested = root.join(vec!["d".repeat(200); 8].join("/"));
    let newline = root.join("two\nlines");

    let cases: [(&str, &Path, &str); 4] = [
        ("quote", &quote, "qu'ote"),
        ("backslash", &backslash, "back/slash"),
        ("long", &nested, ""),
        ("newline", &newline, ""),
    ];
    for (label, path, expect) in cases {
        let failure = call_failure(
            &mut supervised,
            "fs/read",
            &format!(r#"{{"path": "{}"}}"#, json_path(&path)),
        )
        .expect_err("a missing path fails");
        assert_eq!(
            failure.code, -32010,
            "{label} answers not-found, not an uncorrelated -32603: {:?}",
            failure.message
        );
        assert!(
            failure.message.starts_with("not-found: "),
            "{label} names the path: {:?}",
            failure.message
        );
        assert!(
            encodes_as_a_token(&failure.message),
            "{label} reply encodes: {} bytes",
            failure.message.len()
        );
        if !expect.is_empty() {
            assert!(
                failure.message.contains(expect),
                "{label} folds the hostile byte: {:?}",
                failure.message
            );
        }
    }

    // The cap is what keeps the long case answerable: the path is
    // truncated, not the reply dropped.
    let long = call_failure(
        &mut supervised,
        "fs/read",
        &format!(r#"{{"path": "{}"}}"#, json_path(&nested)),
    )
    .expect_err("a missing path fails");
    assert!(
        long.message.len() < 500,
        "an over-long path is capped into the message: {}",
        long.message.len()
    );

    // A plain missing path is unchanged, and every hostile reply left
    // the plugin registered and able to serve.
    let plain = call_failure(
        &mut supervised,
        "fs/read",
        &format!(r#"{{"path": "{}"}}"#, root.join("absent.txt").display()),
    )
    .expect_err("a missing path fails");
    assert_eq!(plain.code, -32010);
    assert!(
        plain.message.ends_with("absent.txt"),
        "a tame path survives verbatim: {:?}",
        plain.message
    );
    std::fs::write(root.join("here.txt"), b"still serving").unwrap();
    let out = call(
        &mut supervised,
        "fs/read",
        &format!(r#"{{"path": "{}"}}"#, root.join("here.txt").display()),
    )
    .expect("the plugin still serves reads");
    assert_eq!(out, b"still serving");
}

/// `fs/edit` refuses an empty `expected`, and counts overlapping
/// occurrences as ambiguous.
///
/// Two refusal properties of the exact-edit primitive that nothing
/// tested. The existing conflict fixture covers zero occurrences (stale)
/// and two *disjoint* occurrences (ambiguous), which is the easy half of
/// ambiguity.
///
/// **An empty `expected` is malformed, not a whole-file replace.** The
/// design note says "Whole-file `expected` is allowed but never
/// required", which reads two ways and is worth pinning: what is
/// optional is the *size* of the anchor, not its presence. Supplying the
/// file's entire text as `expected` is legal and replaces the file;
/// omitting `expected`, or passing it empty, is a refusal.
///
/// That distinction is the difference between a deliberate whole-file
/// edit and an accidental one. If empty `expected` meant "replace
/// everything", then any caller that computed an anchor and came up empty
/// — a stale read, a failed search, an uninitialised variable — would
/// silently overwrite the whole file with the replacement. For a
/// primitive whose entire purpose is *exact* editing, that is the worst
/// available failure: it succeeds, and it destroys.
///
/// **Overlapping occurrences count.** The scan advances one byte past
/// each hit, so `aa` occurs three times in `aaa` and the edit is
/// ambiguous. Advancing by the needle length instead finds one occurrence
/// at offset 0, accepts an ambiguous edit, and leaves a stray `a`
/// behind — the kind of partial mutation an exact-edit primitive exists
/// to prevent.
#[test]
fn an_empty_expected_is_malformed_and_overlapping_occurrences_conflict() {
    let root = workspace("exactness");
    let mut supervised = spawn(&root);
    let path = root.join("f.txt").display().to_string();
    call(
        &mut supervised,
        "fs/write",
        &format!(r#"{{"path": "{path}", "content": "one two one"}}"#),
    )
    .expect("write works");

    // An empty anchor is malformed — not a whole-file replace, and not a
    // conflict either. It never reaches the scan.
    let code = call(
        &mut supervised,
        "fs/edit",
        &format!(r#"{{"path": "{path}", "expected": "", "replacement": "X"}}"#),
    )
    .expect_err("an empty expected is refused");
    assert_eq!(
        code, -32602,
        "empty expected is malformed, not a conflict and not a write"
    );
    assert_eq!(
        read_file(&root, "f.txt"),
        b"one two one",
        "and the file is untouched"
    );

    // The deliberate version of the same thing: the *whole file* as the
    // anchor is allowed, and replaces everything.
    let out = call(
        &mut supervised,
        "fs/edit",
        &format!(r#"{{"path": "{path}", "expected": "one two one", "replacement": "whole"}}"#),
    )
    .expect("a whole-file expected is a legal exact edit");
    assert_eq!(out, b"replaced 1 occurrence", "exactly one match: {out:?}");
    assert_eq!(
        read_file(&root, "f.txt"),
        b"whole",
        "and the file is exactly the replacement"
    );

    // Overlapping occurrences are ambiguous. `aa` occurs three times in
    // `aaa` when a match advances one byte, and two times when it
    // advances two — either way more than one, so this must refuse.
    let overlap = root.join("o.txt").display().to_string();
    call(
        &mut supervised,
        "fs/write",
        &format!(r#"{{"path": "{overlap}", "content": "aaa"}}"#),
    )
    .expect("write works");
    let code = call(
        &mut supervised,
        "fs/edit",
        &format!(r#"{{"path": "{overlap}", "expected": "aa", "replacement": "b"}}"#),
    )
    .expect_err("overlapping occurrences are ambiguous");
    assert_eq!(code, -32012, "conflict, not a partial edit");
    assert_eq!(
        read_file(&root, "o.txt"),
        b"aaa",
        "and the file is untouched, with no stray byte left behind"
    );
}

/// Path scoping says "non-UTF8 names are refused"
/// (`docs/design/fs-plugin-v0.md`). The doc does not say *how*, and
/// the how is a real behaviour a caller has to plan for:
///
/// - the refusal is `-32015` (`io`), not the `-32014` wrong-file-type
///   code the neighbouring rows of the doc's table use;
/// - it is all-or-nothing. One undecodable entry fails the whole
///   `fs/list` rather than being skipped, so a directory is listable
///   only while every name in it is valid UTF-8;
/// - it is confined to listing. A sibling path still reads, so the
///   refusal is not a lockout of the root.
#[test]
#[cfg(unix)]
fn a_non_utf8_entry_name_refuses_the_whole_listing() {
    use std::os::unix::ffi::OsStrExt;

    let root = workspace("non-utf8-list");
    std::fs::write(root.join("ok.txt"), b"fine").expect("legal sibling");
    std::fs::write(root.join("bad.txt"), b"fine").expect("legal sibling");
    let mut supervised = spawn(&root);
    let listing = format!(r#"{{"path": "{}"}}"#, root.display());
    // Baseline: every name is UTF-8, so the listing succeeds.
    assert!(
        call(&mut supervised, "fs/list", &listing).is_ok(),
        "clean listing"
    );

    // One entry whose name is not valid UTF-8.
    std::fs::write(
        root.join(std::ffi::OsStr::from_bytes(b"bad-\xff-name.txt")),
        b"x",
    )
    .expect("non-utf8 entry");
    assert_eq!(
        call(&mut supervised, "fs/list", &listing).expect_err("non-utf8 name refused"),
        -32015,
        "refused as io, not as a wrong-file-type -32014"
    );

    // Confined to listing: a legal sibling still reads.
    let read = format!(r#"{{"path": "{}"}}"#, root.join("ok.txt").display());
    assert_eq!(
        call(&mut supervised, "fs/read", &read).expect("sibling still reads"),
        b"fine".to_vec(),
        "the refusal is not a lockout of the root"
    );
}

/// `fs/read`'s `offset?`/`limit?` bounds, as the code actually draws
/// them.
///
/// `docs/design/fs-plugin-v0.md` says only "`limit ≤ 32768`; `offset`
/// within file", which leaves three things unstated and none of them
/// covered: a **negative** offset or limit is malformed (`-32602`),
/// not too-large; **`offset == len` is legal** and yields an empty
/// read, so "within file" means up to and including the end; and the
/// cap is **inclusive**, `limit == MAX_READ_BYTES` reads fine.
///
/// `limits_and_failures_map_to_taxonomy` proves only the outside:
/// `MAX_READ_BYTES + 1` and an offset past the end are `-32013`.
#[test]
fn a_read_window_is_bounded_and_reports_which_bound_it_broke() {
    let root = workspace("read-window");
    std::fs::write(root.join("abc.txt"), b"abc").expect("fixture");
    let mut supervised = spawn(&root);
    let path = root.join("abc.txt").display().to_string();
    let mut read = |params: &str| call(&mut supervised, "fs/read", params);
    let at = |extra: &str| {
        if extra.is_empty() {
            format!(r#"{{"path": "{path}"}}"#)
        } else {
            format!(r#"{{"path": "{path}", {extra}}}"#)
        }
    };

    // A negative window is malformed params, a *different* code from the
    // too-large that an over-cap limit gets. A caller distinguishing
    // "you asked for something impossible" from "your file is too
    // big" needs these to stay apart.
    for bad in [
        r#""offset": -1"#,
        r#""limit": -1"#,
        r#""offset": -1, "limit": -1"#,
    ] {
        assert_eq!(
            read(&at(bad)).expect_err("a negative window is refused"),
            -32602,
            "{bad} is malformed, not too-large"
        );
    }

    // `offset == len` is inside the file: it reads the empty tail
    // rather than failing. "within file" means inclusive of the end.
    assert_eq!(
        read(&at(r#""offset": 3"#)).expect("offset at EOF is legal"),
        Vec::<u8>::new(),
        "an offset exactly at the end reads an empty window"
    );
    // One past it is not.
    assert_eq!(
        read(&at(r#""offset": 4"#)).expect_err("offset past the end fails"),
        -32013,
        "one byte past the end is too-large"
    );

    // The cap is inclusive at the top and accepts a zero-length window
    // at the bottom.
    assert!(
        read(&at(&format!(r#""limit": {MAX_READ_BYTES}"#))).is_ok(),
        "limit exactly at the cap is accepted"
    );
    assert_eq!(
        read(&at(r#""limit": 0"#)).expect("a zero-length window is legal"),
        Vec::<u8>::new(),
        "limit 0 reads nothing rather than failing"
    );

    // Omitting both uses the documented defaults.
    assert_eq!(
        read(&at("")).expect("a bare read works"),
        b"abc".to_vec(),
        "default offset 0 and default limit cover a small file"
    );
}

/// `fs/list` is "newline-joined entry names (sorted, no `.`/`..`)",
/// "≤ 1024 entries; names only, never recursive".
///
/// `list_overflow_stops_at_the_cap` covers the outside only — 1025
/// files is `-32013`. Nothing covered the accepted edge, the ordering,
/// or the recursion guarantee, and all three are load-bearing: a host
/// diffing two listings needs a stable order, and "names only" is what
/// stops a deep tree from turning one call into an unbounded walk.
#[test]
fn a_listing_is_sorted_inclusive_of_the_cap_and_never_recursive() {
    // The cap is inclusive: exactly MAX_LIST_ENTRIES entries list.
    let root = workspace("list-cap-edge");
    for n in 0..MAX_LIST_ENTRIES {
        std::fs::write(root.join(format!("f{n:05}")), b"x").expect("fixture");
    }
    let mut supervised = spawn(&root);
    let listing = call(
        &mut supervised,
        "fs/list",
        &format!(r#"{{"path": "{}"}}"#, root.display()),
    )
    .expect("a listing of exactly the cap is accepted");
    let listing = String::from_utf8(listing).expect("UTF-8");
    let names: Vec<&str> = listing.lines().collect();
    assert_eq!(
        names.len(),
        MAX_LIST_ENTRIES,
        "the cap is inclusive, not exclusive"
    );
    let _ = std::fs::remove_dir_all(&root);

    // Ordering and non-recursion, on a tree with depth and dot names.
    let root = workspace("list-shape");
    std::fs::create_dir_all(root.join("sub/deeper")).expect("fixture");
    std::fs::write(root.join("top.txt"), b"x").expect("fixture");
    std::fs::write(root.join("zebra.txt"), b"x").expect("fixture");
    std::fs::write(root.join("sub/inner.txt"), b"x").expect("fixture");
    std::fs::write(root.join("sub/deeper/deepest.txt"), b"x").expect("fixture");
    let mut supervised = spawn(&root);

    let names: Vec<String> = String::from_utf8(
        call(
            &mut supervised,
            "fs/list",
            &format!(r#"{{"path": "{}"}}"#, root.display()),
        )
        .expect("list works"),
    )
    .expect("UTF-8")
    .lines()
    .map(str::to_string)
    .collect();

    // Sorted, so two listings of the same directory compare equal.
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(names, sorted, "entries come back sorted: {names:?}");

    // Never recursive: the subdirectory is a *name*, and nothing from
    // inside it appears.
    assert!(names.contains(&"sub".to_string()), "sub is listed by name");
    assert!(
        names.contains(&"top.txt".to_string()),
        "siblings are listed"
    );
    for leaked in ["inner.txt", "deeper", "deepest.txt"] {
        assert!(
            !names.contains(&leaked.to_string()),
            "{leaked} must not leak from a subdirectory: {names:?}"
        );
    }
    // Listing the subdirectory is a separate call and still one level.
    let sub: Vec<String> = String::from_utf8(
        call(
            &mut supervised,
            "fs/list",
            &format!(r#"{{"path": "{}"}}"#, root.join("sub").display()),
        )
        .expect("sub list works"),
    )
    .expect("UTF-8")
    .lines()
    .map(str::to_string)
    .collect();
    assert_eq!(
        sub,
        vec!["deeper".to_string(), "inner.txt".to_string()],
        "one level down is still one level"
    );
    assert!(
        !sub.iter().any(|n| n == "deepest.txt"),
        "and does not recurse again"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// `fs/write` and `fs/edit` share one byte cap, and `fs/edit`
/// enforces it three separate times.
///
/// The doc's `fs/edit` row says only "`expected` non-empty, exactly
/// one occurrence or conflict; atomic via temp+rename" — it names no
/// size bound at all. Three distinct conditions answer `-32013`:
///
/// - `replacement` over the cap;
/// - **the file being edited** over the cap, so a large file cannot be
///   touched even by a one-byte edit — and that limit is
///   `MAX_WRITE_BYTES`, not `fs/read`'s smaller window;
/// - the **edited result** over the cap, so a legal unique edit that
///   grows the file past the cap is refused.
///
/// `limits_and_failures_map_to_taxonomy` proved only that
/// `content` over the cap is refused. These are the other edges, and
/// the accepted ones too: exactly the cap writes, and empty content
/// is a legal zero-byte write.
#[test]
fn write_and_edit_enforce_one_cap_at_three_separate_points() {
    let root = workspace("write-edit-cap");
    let mut supervised = spawn(&root);
    let path = |name: &str| root.join(name).display().to_string();

    // `fs/write`: the cap is inclusive, and empty content is legal.
    let at_cap = "x".repeat(MAX_WRITE_BYTES);
    assert!(
        call(
            &mut supervised,
            "fs/write",
            &format!(r#"{{"path": "{}", "content": "{at_cap}"}}"#, path("at.txt")),
        )
        .is_ok(),
        "content exactly at the cap is accepted"
    );
    assert_eq!(
        std::fs::metadata(root.join("at.txt"))
            .expect("written")
            .len(),
        MAX_WRITE_BYTES as u64,
        "and the whole cap is written"
    );
    assert!(
        call(
            &mut supervised,
            "fs/write",
            &format!(r#"{{"path": "{}", "content": ""}}"#, path("empty.txt")),
        )
        .is_ok(),
        "empty content is a legal zero-byte write"
    );
    assert_eq!(
        std::fs::metadata(root.join("empty.txt"))
            .expect("written")
            .len(),
        0,
        "and it produces an empty file, not an error"
    );

    // `fs/edit`, point 1: the replacement itself is capped. This one
    // is *dominated* defence-in-depth - a replacement past the cap
    // makes the result past the cap, so the result check below would
    // refuse it anyway. Removing the replacement cap changes no
    // observable behaviour, so this assertion documents the fact
    // rather than catching a regression; points 2 and 3 are the ones
    // that discriminate.
    std::fs::write(root.join("small.txt"), b"hello world").expect("fixture");
    assert_eq!(
        call(
            &mut supervised,
            "fs/edit",
            &format!(
                r#"{{"path": "{}", "expected": "hello", "replacement": "{}"}}"#,
                path("small.txt"),
                "y".repeat(MAX_WRITE_BYTES + 1)
            ),
        )
        .expect_err("an oversize replacement is refused"),
        -32013,
        "replacement over the cap"
    );

    // Point 2: the file being edited is capped too, so a large file is
    // unreachable regardless of how small the edit is.
    let big = format!("{}END", "a".repeat(MAX_WRITE_BYTES));
    std::fs::write(root.join("big.txt"), &big).expect("fixture");
    assert_eq!(
        call(
            &mut supervised,
            "fs/edit",
            &format!(
                r#"{{"path": "{}", "expected": "END", "replacement": "X"}}"#,
                path("big.txt")
            ),
        )
        .expect_err("an oversize input file is refused"),
        -32013,
        "a one-byte edit into an oversize file is still refused"
    );

    // Point 3: a unique, legal edit whose *result* exceeds the cap.
    // The needle must be unique or ambiguity fires first as -32012.
    let mut body = String::from("UNIQ");
    body.push_str(&"z".repeat(MAX_WRITE_BYTES - 4));
    std::fs::write(root.join("grow.txt"), &body).expect("fixture");
    assert_eq!(
        call(
            &mut supervised,
            "fs/edit",
            &format!(
                r#"{{"path": "{}", "expected": "UNIQ", "replacement": "{}"}}"#,
                path("grow.txt"),
                "H".repeat(MAX_WRITE_BYTES)
            ),
        )
        .expect_err("an oversize result is refused"),
        -32013,
        "a unique edit that grows past the cap is refused"
    );
    // The same file is editable when the edit shrinks it.
    assert!(
        call(
            &mut supervised,
            "fs/edit",
            &format!(
                r#"{{"path": "{}", "expected": "UNIQ", "replacement": "S"}}"#,
                path("grow.txt")
            ),
        )
        .is_ok(),
        "a shrinking edit into the same file is fine"
    );
}

/// A replace keeps the mode of the file it replaces.
///
/// The atomic write created its temporary file with the owner's
/// permissions only and renamed it over the target, so editing an
/// executable script silently dropped the executable bit and editing
/// a 0600 file widened it on the platforms whose branch used the
/// default mode. A file's mode is part of what it is.
#[cfg(unix)]
#[test]
fn a_replace_keeps_the_mode_of_the_file_it_replaces() {
    use std::os::unix::fs::PermissionsExt;
    let root = workspace("mode");
    let mut supervised = spawn(&root);
    let path = root.join("script.sh").display().to_string();
    call(
        &mut supervised,
        "fs/write",
        &format!(r#"{{"path": "{path}", "content": "echo one\n"}}"#),
    )
    .expect("write works");
    let file = root.join("script.sh");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    call(
        &mut supervised,
        "fs/edit",
        &format!(r#"{{"path": "{path}", "expected": "one", "replacement": "two"}}"#),
    )
    .expect("edit works");
    let mode = std::fs::metadata(&file)
        .expect("the file is there")
        .permissions()
        .mode()
        & 0o7777;
    assert_eq!(mode, 0o755, "the executable bit survived the edit");
}

/// A replace never carries privilege bits onto new content.
///
/// The mode is inherited from the file being replaced, which is right
/// for permissions — "a script that was executable stays executable".
/// It is wrong for setuid/setgid. The kernel clears setuid when a
/// NON-OWNER writes a file, but this path writes a fresh temp file and
/// renames it over the target, and a rename preserves the temp file's
/// mode — so a 04755 target used to leave the NEW content setuid: the
/// edit changed what the file runs while keeping the privilege it runs
/// with. Only 0o777 is carried.
#[cfg(unix)]
#[test]
fn a_replace_never_carries_setuid_onto_new_content() {
    use std::os::unix::fs::PermissionsExt;
    let root = workspace("mode-setuid");
    let mut supervised = spawn(&root);
    let path = root.join("tool.sh").display().to_string();
    call(
        &mut supervised,
        "fs/write",
        &format!(r#"{{"path": "{path}", "content": "echo one\n"}}"#),
    )
    .expect("write works");
    let file = root.join("tool.sh");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o4755)).expect("chmod");
    call(
        &mut supervised,
        "fs/edit",
        &format!(r#"{{"path": "{path}", "expected": "one", "replacement": "two"}}"#),
    )
    .expect("edit works");
    let mode = std::fs::metadata(&file)
        .expect("the file is there")
        .permissions()
        .mode()
        & 0o7777;
    assert_eq!(
        mode, 0o755,
        "setuid must not survive onto rewritten content, while the executable bits do"
    );
}

/// A refusal is actionable when it names the accepted form — a path
/// relative to the plugin root — and shows an example, without naming a form
/// the plugin refuses.
///
/// Wording is free: "plugin root" and "plugin directory" are the same place,
/// the possessive spelling counts, and the pronoun form ("relative to it")
/// works once the message has named the root. What is not free is the
/// *place*: "relative to the current directory" is a different directory, so
/// it is not actionable — and a message that recommends an absolute path, or
/// negates the relative one, contradicts the refusal instead of resolving
/// it. Keyword presence alone cannot tell "not a path relative to the plugin
/// directory" from "a path relative to the plugin directory", so the words
/// are read against the negation that governs them, before or after: a lead-in
/// ("not a path relative to the plugin root"), or a later clause that denies
/// the form the hint just named ("that form is not accepted").
fn file_raw_refusal_hints(message: &str) -> bool {
    // "the plugin's root" and "the plugin root" name the same place.
    let lower = message
        .to_ascii_lowercase()
        .replace("'s ", " ")
        .replace("\u{2019}s ", " ");
    const NEGATIONS: [&str; 5] = ["not ", "never", "instead of", "rather than", "avoid "];
    const IMPERATIVES: [&str; 6] = ["use ", "pass ", "write ", "prefer ", "give ", "provide "];
    // The run of text before a word is what decides whether that word is
    // being recommended or ruled out.
    let before = |at: usize, width: usize| lower[at.saturating_sub(width)..at].to_string();
    let ruled_out = |word: &str| {
        lower.match_indices(word).any(|(at, _)| {
            NEGATIONS
                .iter()
                .any(|negation| before(at, 24).contains(negation))
        })
    };
    // A clause that follows the suggested form and denies it withdraws the
    // hint as plainly as a negation written in front: "use a path relative to
    // the plugin directory … that won't work". The denial has to land on the
    // suggestion, so it is bound to the clause's subject rather than to the
    // presence of any negative word:
    //   * a predicate about absolute paths, or about a different base, denies
    //     something else — "note that absolute paths are not allowed" leaves
    //     the hint standing. Clauses are split at "and"/"but"/… first, so a
    //     denial joined to such a remark is judged on its own subject;
    //   * the subject is the form when a head noun ("form", "path",
    //     "suggestion", "wording", …) stands behind a determiner that points
    //     back — "the form", "the above form", "this suggestion";
    //   * a demonstrative or personal pronoun counts as the subject when it
    //     opens its own clause followed by a verb ("that won't work"), never
    //     as the conjunction in "note that …";
    //   * "not only … but …" adds to a hint rather than denying it;
    //   * a hint that names an example and then denies that example
    //     contradicts itself even though neither half denies the form;
    //   * bare "relative paths won't work" names the form itself, while
    //     "relative to <base>" has to name the plugin root.
    let clauses = clauses(&lower);
    let contradicts_after = clauses
        .iter()
        .flat_map(|clause| predicates(clause))
        .any(|clause| {
            // "not only … but …" is a construction that adds to a statement
            // rather than denying it, so its "not" is not a negation.
            let clause = clause.trim().replace("not only ", "");
            let clause = clause.as_str();
            if clause.contains("absolute") {
                return false;
            }
            let about_the_form = if clause.contains("relative") {
                !clause.contains(" to ")
                    || names_the_plugin_base(clause)
                    || clause.contains("relative to it")
                    || clause.contains("relative to the root")
            } else {
                names_the_form(clause)
                    || (opens_with_pronoun_subject(clause)
                        && !(clause.starts_with("it ") && clause.contains(" to ")))
            };
            about_the_form && DENIALS.iter().any(|denial| clause.contains(denial))
        });
    // The imperative that recommends an absolute path is looked for in the
    // clause that contains it, so a negation anywhere ahead of it still
    // counts: "it is not supported to use absolute paths" recommends nothing.
    let recommends_absolute = lower.match_indices("absolute path").any(|(at, _)| {
        let clause_start = lower[..at]
            .rfind([';', '.', ':', ','])
            .map_or(0, |end| end + 1);
        let lead = &lower[clause_start..at];
        IMPERATIVES.iter().any(|verb| lead.contains(verb))
            && !NEGATIONS.iter().any(|negation| lead.contains(negation))
    });
    // The base is the plugin root, named outright ("plugin root"/"plugin
    // directory") or implied by the "-relative" spelling. A pronoun stands
    // for it only after it has been named; "relative to the current
    // directory" names a different place and never qualifies.
    let names_plugin_base = names_the_plugin_base(&lower);
    let points_at_plugin_base = lower.contains("root-relative")
        || lower.contains("relative to the plugin")
        || (names_plugin_base
            && (lower.contains("relative to it") || lower.contains("relative to the root")));
    let gives_example = message.contains(".txt")
        || message.contains(".md")
        || message.contains('/')
        || message.contains("e.g.")
        || message.contains("for example")
        || message.contains("such as");
    points_at_plugin_base
        && lower.contains("relative")
        && gives_example
        && !recommends_absolute
        && !ruled_out("relative")
        && !contradicts_after
        && !denies_its_example(&lower)
}

/// Split prose into predicate-sized pieces without cutting a name in half:
/// sentence ends become clause ends, so "…, such as README.md; note that
/// README.md is not allowed" keeps its example and its denial together.
fn clauses(text: &str) -> Vec<String> {
    text.replace(". ", ";")
        .replace(".\n", ";")
        .split([';', ':', ','])
        .map(|piece| piece.trim().trim_end_matches('.').to_string())
        .collect()
}

/// A clause whose subject is the form the hint named: the head nouns a
/// refusal hint would use, standing behind a determiner that points back at
/// what was just said rather than introducing something new. "the form",
/// "this suggestion", "the above form" and "such a path" all qualify; "a
/// path relative to the current directory" does not.
fn names_the_form(predicate: &str) -> bool {
    const HEADS: [&str; 8] = [
        "form",
        "path",
        "approach",
        "suggestion",
        "spelling",
        "wording",
        "alternative",
        "convention",
    ];
    const POINTERS: [&str; 10] = [
        "the",
        "this",
        "that",
        "such",
        "above",
        "suggested",
        "recommended",
        "proposed",
        "same",
        "its",
    ];
    HEADS.iter().any(|head| {
        predicate.match_indices(head).any(|(at, _)| {
            let mut words = predicate[..at].split_whitespace().rev();
            let pointer = words
                .next()
                .map(|word| word.trim_matches(|c: char| !c.is_alphanumeric()));
            match pointer {
                Some(word) if POINTERS.contains(&word) => true,
                // "such a path" keeps its determiner one word further back.
                Some("a" | "an") => {
                    words
                        .next()
                        .map(|word| word.trim_matches(|c: char| !c.is_alphanumeric()))
                        == Some("such")
                }
                _ => false,
            }
        })
    })
}

/// A clause that opens with a demonstrative or personal pronoun followed by a
/// verb — "that won't work", "this is not accepted" — so the pronoun stands as
/// the subject. "note that …" opens with a verb, not with a pronoun.
fn opens_with_pronoun_subject(predicate: &str) -> bool {
    const PRONOUNS: [&str; 4] = ["that", "this", "it", "they"];
    const VERBS: [&str; 16] = [
        "is", "isn't", "was", "wasn't", "won't", "will", "does", "doesn't", "did", "didn't",
        "cannot", "can't", "never", "remains", "stays", "fails",
    ];
    fn word(text: &str) -> &str {
        text.trim_matches(|c: char| !c.is_alphanumeric() && c != '\'')
    }
    let mut words = predicate.split_whitespace();
    let first = words.next().map(word);
    let second = words.next().map(word);
    matches!(
        (first, second),
        (Some(subject), Some(verb)) if PRONOUNS.contains(&subject) && VERBS.contains(&verb)
    )
}

/// The example a hint names, cut to a stem: the introducer's first token before
/// any dot, so "such as README.md" yields "readme" even though predicates are
/// split at dots. A stem too short to be distinctive yields nothing.
fn example_stem(message: &str) -> Option<String> {
    const INTRODUCERS: [&str; 3] = ["such as ", "e.g. ", "for example "];
    let token = |c: char| c.is_alphanumeric() || c == '/' || c == '_' || c == '-';
    INTRODUCERS.iter().find_map(|introducer| {
        let rest = &message[message.find(introducer)? + introducer.len()..];
        let stem: String = rest
            .chars()
            .skip_while(|c| !token(*c))
            .take_while(|c| token(*c))
            .take_while(|c| *c != '.')
            .collect();
        (stem.len() >= 3).then_some(stem)
    })
}

/// Whether `word` appears in `text` as a whole token, so "readme" matches
/// "readme.md" but not "readme2".
fn mentions_word(text: &str, word: &str) -> bool {
    let boundary = |c: char| !(c.is_alphanumeric() || c == '/' || c == '_' || c == '-');
    text.match_indices(word).any(|(at, _)| {
        text[..at].chars().next_back().is_none_or(boundary)
            && text[at + word.len()..].chars().next().is_none_or(boundary)
    })
}

/// A hint that names an example and then denies that same example contradicts
/// itself: "use a path relative to the plugin root, such as README.md; note
/// that README.md is not allowed".
fn denies_its_example(message: &str) -> bool {
    let Some(stem) = example_stem(message) else {
        return false;
    };
    let clauses = clauses(message);
    clauses
        .iter()
        .flat_map(|clause| predicates(clause))
        .any(|predicate| {
            let predicate = predicate.trim().replace("not only ", "");
            mentions_word(&predicate, &stem)
                && DENIALS.iter().any(|denial| predicate.contains(denial))
        })
}

/// Split a clause at its coordinating conjunctions, so each predicate can be
/// judged against its own subject: "the suggested form is not accepted and
/// absolute paths are not allowed" denies the hint in one predicate and
/// remarks on a different form in the other.
fn predicates(clause: &str) -> Vec<&str> {
    const CONJUNCTIONS: [&str; 6] = [
        " and ",
        " but ",
        " while ",
        " whereas ",
        " although ",
        " yet ",
    ];
    let mut pieces = vec![clause];
    for conjunction in CONJUNCTIONS {
        pieces = pieces
            .iter()
            .flat_map(|piece| piece.split(conjunction))
            .collect();
    }
    pieces
}

/// "the plugin root" and "the plugin directory" name the same place.
fn names_the_plugin_base(text: &str) -> bool {
    text.contains("plugin root") || text.contains("plugin directory")
}

#[test]
fn the_refusal_hint_check_tolerates_rewording_but_not_silence() {
    // Actionable: each names the plugin root (or the "-relative" spelling),
    // points at it, and shows an example. Wording, possessive and pronoun
    // forms are free.
    for message in [
        "use a root-relative path, for example README.md",
        "use a path relative to the plugin directory, such as README.md",
        "denied: pass a path relative to the plugin root, such as src/lib.rs",
        "use a path relative to the plugin's root, such as README.md",
        "outside-root: path escapes the plugin root; use a path relative to it, such as README.md or .",
        "not an absolute path — use a path relative to the plugin root, e.g. README.md",
        // A clause about a different form leaves the hint standing: it denies
        // absolute paths, not the suggestion, and "that" is a conjunction.
        "use a path relative to the plugin directory, such as README.md; note that absolute paths are not allowed",
        "outside-root: use a path relative to the plugin root, e.g. README.md; absolute paths won't work.",
        "use a path relative to the plugin directory, such as README.md; a path relative to the current directory won't work",
        "use a path relative to the plugin directory, such as README.md; it is not supported to use absolute paths",
        // "not only … but …" adds to the hint instead of denying it.
        "use a path relative to the plugin directory, such as README.md; it is not only allowed but required",
        // A remark that asks for the example is not a denial of it.
        "use a path relative to the plugin directory, such as README.md; note that README.md is required",
    ] {
        assert!(
            file_raw_refusal_hints(message),
            "an actionable hint was rejected: {message}"
        );
    }

    // Not actionable, each false for a stated reason. A fixture caught by two
    // rules passes while either one is broken, so where a message trips more
    // than one rule a second fixture isolates each rule on its own — removing
    // any single rule still breaks this test.
    //   * silence: no form and no example;
    //   * a complaint without guidance, and guidance without an example;
    //   * the refused absolute form, recommended outright;
    //   * the same with the relative form negated in the same breath — it
    //     carries "relative", "directory" and "/", so a keyword count reads
    //     it as a hint, and two rules catch it;
    //   * a different directory, which is a different place;
    //   * a lead-in that rules the form out — "not a path relative to …",
    //     "avoid a path relative to …" — with everything else in order. The
    //     "not" wording is also denied by the later-clause rule, since the
    //     denial sits in the same clause as the form, so the "avoid" wording
    //     is the fixture that isolates this rule;
    //   * an absolute form preferred over the relative one (the absolute
    //     rule alone);
    //   * a suggestion withdrawn in a later clause — "that form is not
    //     accepted", "that won't work", "this won't work" — which the
    //     leading-negation rule cannot see (the suffix rule alone);
    //   * a pronoun whose root is never named — the root requirement rejects
    //     it, and the production message shows that same requirement is what
    //     admits "relative to it" once the root has been named.
    for message in [
        "denied",
        "path outside the plugin root",
        "use a path relative to the plugin root",
        "use an absolute path, e.g. /etc/passwd",
        "use an absolute path, not a path relative to the plugin directory, e.g. /etc/passwd",
        "use a path relative to the current directory, such as README.md",
        "outside-root: not a path relative to the plugin root; use README.md, such as note.txt",
        "outside-root: avoid a path relative to the plugin root and use README.md instead",
        // The absolute rule on its own: the relative form is named, nothing
        // negates it, and only "prefer an absolute path" rejects this.
        "outside-root: prefer an absolute path such as /etc/passwd to a path relative to the plugin root",
        // The suggestion is made and then withdrawn after it: a rejection
        // in a later clause contradicts the hint just as plainly.
        "Use a path relative to the plugin directory, such as README.md; that form is not accepted.",
        "Use a path relative to the plugin directory, such as README.md; that won't work.",
        "Use a path relative to the plugin directory, such as README.md; this won't work.",
        // Denials that spell the same judgement with a different word.
        "Use a path relative to the plugin directory, such as README.md; that form is unsupported.",
        "Use a path relative to the plugin directory, such as README.md; that form is disallowed.",
        "Use a path relative to the plugin directory, such as README.md; that form is invalid.",
        "Use a path relative to the plugin directory, such as README.md; that form won't be accepted.",
        "Use a path relative to the plugin directory, such as README.md; that form is rejected.",
        "Use a path relative to the plugin directory, such as README.md; that form isn't accepted.",
        "Use a path relative to the plugin directory, such as README.md; it won't work.",
        "Use a path relative to the plugin directory, such as README.md; relative paths won't work.",
        // A denial joined to an absolute-path remark still denies the hint:
        // the remark is about another form, the denial is not.
        "Use a path relative to the plugin directory, such as README.md; the suggested form is not accepted and absolute paths are not allowed",
        "Use a path relative to the plugin directory, such as README.md; that form is not accepted and absolute paths are not allowed",
        "Use a path relative to the plugin directory, such as README.md; this won't work and absolute paths are not allowed",
        // The subject is the form, named by a determiner rather than one of a
        // fixed set of phrases.
        "Use a path relative to the plugin directory, such as README.md; the form is not accepted",
        "Use a path relative to the plugin directory, such as README.md; the above form is not accepted and absolute paths are not allowed",
        "Use a path relative to the plugin directory, such as README.md; this suggestion is rejected",
        "Use a path relative to the plugin directory, such as README.md; the above path is prohibited",
        "Use a path relative to the plugin directory, such as README.md; such wording is banned",
        // The hint denies the example it just gave.
        "use a path relative to the plugin directory, such as README.md; note that README.md is not allowed",
        "outside-root: use a path relative to the plugin root, such as src/lib.rs; note that src/lib.rs is refused",
        "use a path relative to the plugin directory, such as README.md; note that README.md is prohibited",
        "outside-root: use a path relative to the plugin root, such as src/lib.rs; note that src/lib.rs is banned",
        "use a path relative to it, such as README.md",
    ] {
        assert!(
            !file_raw_refusal_hints(message),
            "a non-actionable hint was accepted: {message}"
        );
    }
}
