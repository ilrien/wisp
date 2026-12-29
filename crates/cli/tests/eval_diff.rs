//! CLI gate for `wisp eval diff`: a session recorded through the demo
//! provider replays identically, a doctored journal copy diverges at
//! the right frame, `--json` carries the `eve/replay-diff-v0` shape,
//! and bad input exits 2.

use provider::{parse_json, JVal};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

fn wisp() -> PathBuf {
    testsupport::binaries::probe_binary(env!("CARGO_BIN_EXE_wisp"))
}

fn scratch(tag: &str) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let id = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("wisp-evaldiff-{tag}-{}-{id}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

fn run_wisp(dir: &Path, args: &[&str]) -> Output {
    Command::new(wisp())
        .args(args)
        .current_dir(dir)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").expect("PATH"))
        .env("HOME", dir)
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
        .env("WISP_CONFIG_FILE", dir.join("config"))
        .env("WISP_PROJECT_CONFIG_FILE", dir.join("project-config"))
        .env("WISP_CREDENTIALS_FILE", dir.join("no-credentials.env"))
        .output()
        .expect("wisp runs")
}

/// Records one real session through the demo (mock) provider path:
/// `wisp exec --demo <root> -- hello` journals session `chat`.
fn record_demo_session(dir: &Path) -> PathBuf {
    let root = dir.join("sess");
    let out = run_wisp(
        dir,
        &[
            "exec",
            "--demo",
            root.to_str().expect("root path"),
            "--",
            "hello",
        ],
    );
    assert!(
        out.status.success(),
        "the demo exec turn runs: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    root.join("segments")
}

fn copy_segments(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("copy destination");
    for entry in std::fs::read_dir(from).expect("segments readable") {
        let entry = entry.expect("segment entry");
        std::fs::copy(entry.path(), to.join(entry.file_name())).expect("segment copied");
    }
}

/// Rewrites one envelope payload of a doctored copy: the terminal turn
/// marker's outcome word becomes `quota-halted`, which the replayed
/// provider surface cannot reproduce.
fn doctor_marker_outcome(segments: &Path) {
    let mut changed = false;
    for entry in std::fs::read_dir(segments).expect("segments readable") {
        let entry = entry.expect("segment entry");
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with("seg-") || !name.ends_with(".wispj") {
            continue;
        }
        let bytes = std::fs::read(&path).expect("segment bytes");
        let version = u32::from_be_bytes(bytes[4..8].try_into().expect("version"));
        let session_len =
            u16::from_be_bytes(bytes[8..10].try_into().expect("session len")) as usize;
        let mut cursor = 10 + session_len;
        if version == 2 {
            let extension_len =
                u16::from_be_bytes(bytes[cursor..cursor + 2].try_into().expect("ext len")) as usize;
            cursor += 2 + extension_len;
        }
        let mut out = bytes[..cursor].to_vec();
        while cursor < bytes.len() {
            let len = u32::from_be_bytes(bytes[cursor..cursor + 4].try_into().expect("frame len"))
                as usize;
            cursor += 4;
            let raw = &bytes[cursor..cursor + len];
            cursor += len;
            let mut envelope = corelib::decode_envelope(raw).expect("envelope decodes");
            if !changed && envelope.kind == corelib::EventKind::Custom {
                let text = String::from_utf8_lossy(&envelope.payload).to_string();
                if text.starts_with("eve/loop-turn-v0\n") && text.contains("outcome=completed") {
                    envelope.payload = text
                        .replace("outcome=completed", "outcome=quota-halted")
                        .into_bytes();
                    changed = true;
                }
            }
            let encoded = corelib::encode_envelope(&envelope).into_bytes();
            out.extend_from_slice(&(encoded.len() as u32).to_be_bytes());
            out.extend_from_slice(&encoded);
        }
        std::fs::write(&path, out).expect("segment rewritten");
    }
    assert!(changed, "the terminal turn marker was altered");
}

#[test]
fn a_recorded_demo_session_diffs_identical_and_renders_json() {
    let dir = scratch("identical");
    let segments = record_demo_session(&dir);
    let seg = segments.to_str().expect("segments path");

    let out = run_wisp(&dir, &["eval", "diff", seg, "chat"]);
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    assert_eq!(
        out.status.code(),
        Some(0),
        "identical diff exits 0: {stdout} {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.starts_with("MATCH session=chat turn=- normalization=1"),
        "{stdout}"
    );

    let turn = run_wisp(&dir, &["eval", "diff", seg, "chat", "--turn", "1"]);
    assert_eq!(
        turn.status.code(),
        Some(0),
        "turn 1 replays identically: {}",
        String::from_utf8_lossy(&turn.stdout)
    );
    assert!(
        String::from_utf8_lossy(&turn.stdout).contains("turn=1"),
        "{}",
        String::from_utf8_lossy(&turn.stdout)
    );

    let json = run_wisp(&dir, &["eval", "diff", seg, "chat", "--json"]);
    assert_eq!(json.status.code(), Some(0));
    let text = String::from_utf8(json.stdout).expect("json output is text");
    let doc = parse_json(text.trim().as_bytes()).expect("diff output is JSON");
    assert_eq!(
        doc.get("schema").and_then(JVal::as_str),
        Some("eve/replay-diff-v0")
    );
    assert_eq!(doc.get("session").and_then(JVal::as_str), Some("chat"));
    assert_eq!(doc.get("verdict").and_then(JVal::as_str), Some("identical"));
    assert_eq!(doc.get("turn").and_then(JVal::as_u64), None);
    assert_eq!(doc.get("normalization").and_then(JVal::as_u64), Some(1));
    assert_eq!(doc.get("divergence_count").and_then(JVal::as_u64), Some(0));
    match doc.get("divergences") {
        Some(JVal::Arr(items)) => assert!(items.is_empty(), "no divergences"),
        other => panic!("divergences is an array: {other:?}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_doctored_recorded_session_diverges_at_the_right_frame() {
    let dir = scratch("diverged");
    let segments = record_demo_session(&dir);
    let doctored = dir.join("doctored");
    copy_segments(&segments, &doctored);
    doctor_marker_outcome(&doctored);
    let seg = doctored.to_str().expect("segments path");

    let out = run_wisp(&dir, &["eval", "diff", seg, "chat"]);
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    assert_eq!(
        out.status.code(),
        Some(1),
        "a divergence exits 1: {stdout} {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(stdout.starts_with("MISMATCH session=chat"), "{stdout}");
    assert!(stdout.contains("expected outcome:4"), "{stdout}");
    assert!(stdout.contains("observed outcome:1"), "{stdout}");
    assert!(stdout.contains("derived tail"), "{stdout}");

    let json = run_wisp(&dir, &["eval", "diff", seg, "chat", "--json"]);
    assert_eq!(json.status.code(), Some(1));
    let text = String::from_utf8(json.stdout).expect("json output is text");
    let doc = parse_json(text.trim().as_bytes()).expect("diff output is JSON");
    assert_eq!(doc.get("verdict").and_then(JVal::as_str), Some("diverged"));
    assert!(
        doc.get("divergence_count")
            .and_then(JVal::as_u64)
            .is_some_and(|count| count >= 1),
        "{text}"
    );
    match doc.get("divergences") {
        Some(JVal::Arr(items)) => assert!(!items.is_empty(), "{text}"),
        other => panic!("divergences is an array: {other:?}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn missing_journals_unsupported_schemas_and_bad_args_exit_2() {
    let dir = scratch("errors");
    let segments = record_demo_session(&dir);
    let seg = segments.to_str().expect("segments path");

    // Missing segments directory.
    let missing = dir.join("does-not-exist");
    let out = run_wisp(
        &dir,
        &["eval", "diff", missing.to_str().expect("path"), "chat"],
    );
    assert_eq!(out.status.code(), Some(2), "missing journal exits 2");

    // Missing session id in the journal.
    let out = run_wisp(&dir, &["eval", "diff", seg, "no-such-session"]);
    assert_eq!(out.status.code(), Some(2), "missing session exits 2");

    // Missing turn.
    let out = run_wisp(&dir, &["eval", "diff", seg, "chat", "--turn", "7"]);
    assert_eq!(out.status.code(), Some(2), "missing turn exits 2");

    // Usage errors.
    for args in [
        vec!["eval", "diff"],
        vec!["eval", "diff", seg],
        vec!["eval", "diff", seg, "chat", "--turn", "zero"],
        vec!["eval", "diff", seg, "chat", "--turn", "0"],
        vec!["eval", "diff", seg, "chat", "--frobnicate"],
    ] {
        let out = run_wisp(&dir, &args);
        assert_eq!(out.status.code(), Some(2), "{args:?} exits 2");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("wisp eval diff"),
            "{args:?} shows usage"
        );
    }

    // A journal recorded under a schema the normalization cannot read
    // reports cleanly instead of comparing under a guess.
    let future = dir.join("future");
    copy_segments(&segments, &future);
    let mut replaced = false;
    for entry in std::fs::read_dir(&future).expect("segments readable") {
        let entry = entry.expect("segment entry");
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with("seg-") || !name.ends_with(".wispj") {
            continue;
        }
        let bytes = std::fs::read(&path).expect("segment bytes");
        let needle = b"\"schema\":\"0.1\"";
        let replacement = b"\"schema\":\"2.0\"";
        let mut out = Vec::with_capacity(bytes.len());
        let mut index = 0;
        while index < bytes.len() {
            if bytes[index..].starts_with(needle) {
                out.extend_from_slice(replacement);
                index += needle.len();
                replaced = true;
            } else {
                out.push(bytes[index]);
                index += 1;
            }
        }
        std::fs::write(&path, out).expect("segment rewritten");
    }
    assert!(replaced, "a recorded schema version was rewritten");
    let out = run_wisp(
        &dir,
        &["eval", "diff", future.to_str().expect("path"), "chat"],
    );
    assert_eq!(out.status.code(), Some(2), "future schema exits 2");
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(
        stderr.contains("schema"),
        "the refusal names the schema: {stderr}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
