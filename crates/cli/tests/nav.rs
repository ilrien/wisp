//! EVE-35 CLI navigation: `wisp list` and `wisp resume --headless`
//! over scripted sessions. No sleeps; every run is fully scripted.

use std::path::PathBuf;
use std::process::Command;

fn wisp() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_wisp"))
}

fn root(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "wisp-m35cli-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn run_headless(root: &PathBuf, session: &str) {
    let run = Command::new(wisp())
        .args(["run", "--headless"])
        .arg(root)
        .arg(session)
        .output()
        .expect("wisp runs");
    assert!(
        run.status.success(),
        "run failed: {}",
        String::from_utf8_lossy(&run.stderr)
    );
}

#[test]
fn list_shows_session_after_run() {
    let root = root("list");
    run_headless(&root, "s-navlist");
    let list = Command::new(wisp())
        .args(["list"])
        .arg(root.join("segments"))
        .output()
        .expect("wisp lists");
    assert!(
        list.status.success(),
        "list failed: {}",
        String::from_utf8_lossy(&list.stderr)
    );
    let out = String::from_utf8(list.stdout).expect("list output is text");
    assert_eq!(out.trim(), "s-navlist", "one session per line: {out:?}");
    let err = String::from_utf8(list.stderr).expect("stderr is text");
    assert!(err.contains("sessions=1"), "count on stderr: {err}");
    assert!(err.contains("skipped=0"), "clean set skips nothing: {err}");
}

/// `wisp resume --headless` resumes a journal a **live** session wrote.
///
/// It used to compare the whole replay against two copies of its own
/// seven-event script, so it could only ever resume a journal it had
/// written itself — and refused every session `wisp chat` had produced,
/// printing `replay mismatch` and exiting 1. That is the one thing a
/// resume exists for, and the matrix met it with a real session.
///
/// The journal here is written by hand to the same shape a live turn
/// leaves behind, so the test needs no provider: a RUNNING phase, a user
/// fact, an assistant message, a usage record, a turn marker, then a
/// terminal phase.
#[test]
fn resume_accepts_a_journal_a_live_turn_wrote() {
    use corelib::quota::QuotaConfig;
    use corelib::segments::{LockedSegmentWriter, SegmentConfig};
    use corelib::writer::WriteMode;
    use corelib::{
        encode_envelope, BranchId, EventEnvelope, EventKind, SchemaVersion, Sequence, SessionId,
    };

    let root = root("resume-live");
    let session = SessionId::new("chat").expect("a usable session id");
    let (mut writer, _) = LockedSegmentWriter::create_or_recover_with_quota(
        &root.join("segments"),
        session.clone(),
        WriteMode::Strict,
        SegmentConfig {
            max_segment_bytes: 1 << 20,
        },
        QuotaConfig {
            budget_bytes: 1 << 20,
        },
    )
    .expect("the journal opens");
    let mut seq = 0u64;
    let mut push = |writer: &mut LockedSegmentWriter, kind: EventKind, body: &[u8]| {
        seq += 1;
        let envelope = EventEnvelope {
            session: session.clone(),
            branch: BranchId::new("b").expect("a usable branch"),
            sequence: Sequence::new(seq).expect("a non-zero sequence"),
            parent: if seq > 1 {
                Some(Sequence::new(seq - 1).expect("a non-zero sequence"))
            } else {
                None
            },
            kind,
            call: None,
            // A custom fact carries the plugin that wrote it; the
            // journal refuses one without provenance.
            plugin: if kind == EventKind::Custom {
                Some(corelib::PluginId::new("loop").expect("a usable plugin id"))
            } else {
                None
            },
            schema: SchemaVersion::V0,
            payload: body.to_vec(),
        };
        writer
            .append(&encode_envelope(&envelope).into_bytes())
            .expect("append works");
    };
    push(
        &mut writer,
        EventKind::Custom,
        b"eve/session-phase-v0\n{\"v\":1,\"phase\":\"RUNNING\"}",
    );
    push(
        &mut writer,
        EventKind::Custom,
        b"eve/chat-user-v0\nsay hello",
    );
    push(&mut writer, EventKind::Message, b"hello");
    push(&mut writer, EventKind::Usage, b"{}");
    push(
        &mut writer,
        EventKind::Custom,
        b"eve/loop-turn-v0\nturn=1 outcome=completed parent=root",
    );
    push(
        &mut writer,
        EventKind::Custom,
        b"eve/session-phase-v0\n{\"v\":1,\"phase\":\"DONE\"}",
    );
    drop(writer);

    let resume = Command::new(wisp())
        .args(["resume", "--headless"])
        .arg(&root)
        .arg("chat")
        .output()
        .expect("wisp resumes");
    assert!(
        resume.status.success(),
        "resume must accept a live journal: {}",
        String::from_utf8_lossy(&resume.stderr)
    );
    let stdout = String::from_utf8(resume.stdout).expect("resume output is text");
    assert!(
        stdout.contains("outcome=Some(Completed)"),
        "the resumed run completes: {stdout}"
    );
    // It replayed the live history and then appended its own script.
    assert!(
        !stdout.contains("replayed=7 "),
        "the resume replayed the history as well as its own run: {stdout}"
    );
}

#[test]
fn list_counts_strays_and_missing_dir_is_empty() {
    let root = root("stray");
    run_headless(&root, "s-stray");
    std::fs::write(root.join("segments").join("notes.txt"), b"stray").unwrap();
    let list = Command::new(wisp())
        .args(["list"])
        .arg(root.join("segments"))
        .output()
        .expect("wisp lists");
    assert!(list.status.success(), "strays are never fatal");
    let err = String::from_utf8(list.stderr).expect("stderr is text");
    assert!(err.contains("skipped=1"), "stray counted: {err}");

    let missing = Command::new(wisp())
        .args(["list"])
        .arg(root.join("no-such-dir"))
        .output()
        .expect("wisp lists");
    assert!(
        missing.status.success(),
        "missing dir is empty, not fatal: {}",
        String::from_utf8_lossy(&missing.stderr)
    );
    let err = String::from_utf8(missing.stderr).expect("stderr is text");
    assert!(err.contains("sessions=0"), "nothing to resume: {err}");
}

#[test]
fn resume_continues_existing_session_and_refuses_empty() {
    let root = root("resume");
    run_headless(&root, "s-resume");
    let resume = Command::new(wisp())
        .args(["resume", "--headless"])
        .arg(&root)
        .arg("s-resume")
        .output()
        .expect("wisp resumes");
    assert!(
        resume.status.success(),
        "resume failed: {}",
        String::from_utf8_lossy(&resume.stderr)
    );
    let stdout = String::from_utf8(resume.stdout).expect("resume output is text");
    assert!(
        stdout.contains("outcome=Some(Completed)"),
        "resumed run completes: {stdout}"
    );

    // History grew: two scripted runs journaled back to back, each
    // with RUNNING and terminal phase facts around the five loop facts.
    let replay = Command::new(wisp())
        .args(["replay"])
        .arg(root.join("segments"))
        .arg("s-resume")
        .output()
        .expect("wisp replays");
    let out = String::from_utf8(replay.stdout).expect("replay output is text");
    assert!(
        out.contains("high-water=14"),
        "two runs, fourteen facts: {out}"
    );

    let empty = Command::new(wisp())
        .args(["resume", "--headless"])
        .arg(&root)
        .arg("s-never-ran")
        .output()
        .expect("wisp resumes");
    assert!(
        !empty.status.success(),
        "resuming nothing is an error, not a fresh session in disguise"
    );
}
