//! `wisp hooks list` through the shipped binary
//! (`docs/design/hooks-v1.md`).
//!
//! The listing is read-only: it parses `.wisp-chat/hooks/*.md`, shows
//! each declaration's event map and channel scope, reports invalid
//! files, creates nothing, and starts no session or hook.

use std::path::{Path, PathBuf};
use std::process::Command;

fn wisp() -> PathBuf {
    testsupport::binaries::probe_binary(env!("CARGO_BIN_EXE_wisp"))
}

fn scratch(name: &str) -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let id = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path =
        std::env::temp_dir().join(format!("wisp-hooks-cli-{name}-{}-{id}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("scratch root");
    path
}

fn wisp_run(cwd: &Path, args: &[&str]) -> std::process::Output {
    Command::new(wisp())
        .current_dir(cwd)
        .args(args)
        .env("WISP_CREDENTIALS_FILE", cwd.join("no-credentials.env"))
        .output()
        .expect("wisp runs")
}

fn hook_file(project: &Path, file: &str, body: &str) -> PathBuf {
    let dir = project.join(".wisp-chat").join("hooks");
    std::fs::create_dir_all(&dir).expect("hooks dir");
    let path = dir.join(file);
    std::fs::write(&path, body).expect("hook writes");
    path
}

#[test]
fn hooks_list_shows_event_maps_and_channel_scopes_and_creates_nothing() {
    let project = scratch("list");
    hook_file(
        &project,
        "audit.md",
        "---\nname: audit\nclass: advisory\nevents: session_started, turn_completed\nchannel: slack:thread\ndescription: Audit trail\n---\nOperator notes only.\n",
    );
    hook_file(
        &project,
        "watcher.md",
        "---\nname: watcher\nclass: observer\nevents: \"*\"\nenabled: false\n---\n",
    );

    let output = wisp_run(&project, &["hooks", "list", project.to_str().unwrap()]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "status {:?}: {stdout}{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains(
            "audit class=advisory events=session_started,turn_completed channel=slack:thread enabled=true"
        ),
        "{stdout}"
    );
    assert!(
        stdout.contains("watcher class=observer events=* channel=* enabled=false"),
        "{stdout}"
    );

    let json = wisp_run(
        &project,
        &["hooks", "list", project.to_str().unwrap(), "--json"],
    );
    let json_out = String::from_utf8_lossy(&json.stdout);
    assert!(json.status.success(), "{json_out}");
    assert!(json_out.contains("\"name\":\"audit\""), "{json_out}");
    assert!(
        json_out.contains("\"events\":[\"session_started\",\"turn_completed\"]"),
        "{json_out}"
    );
    assert!(
        json_out.contains("\"channel\":\"slack:thread\""),
        "{json_out}"
    );
    assert!(json_out.contains("\"channel\":\"*\""), "{json_out}");
    assert!(json_out.contains("\"events\":[\"*\"]"), "{json_out}");
    assert!(json_out.contains("\"enabled\":false"), "{json_out}");
    assert!(json_out.contains("\"invalid\":[]"), "{json_out}");

    let empty = scratch("list-empty");
    let output = wisp_run(&empty, &["hooks", "list"]);
    assert!(output.status.success(), "{:?}", output.status);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("no hooks under"), "{stdout}");
    assert!(!empty.join(".wisp-chat").exists(), "list creates nothing");

    let json = wisp_run(&empty, &["hooks", "list", "--json"]);
    assert_eq!(
        String::from_utf8_lossy(&json.stdout).trim(),
        "{\"hooks\":[],\"invalid\":[]}"
    );
}

#[test]
fn hooks_list_refuses_permission_classes_duplicates_and_unknown_events() {
    let project = scratch("invalid");
    hook_file(
        &project,
        "gate.md",
        "---\nname: gate\nclass: permission\nevents: call_admitted\n---\n",
    );
    hook_file(
        &project,
        "typo.md",
        "---\nname: typo\nclass: advisory\nevents: session_startd\n---\n",
    );
    hook_file(
        &project,
        "one.md",
        "---\nname: twice\nclass: observer\nevents: message\n---\n",
    );
    hook_file(
        &project,
        "two.md",
        "---\nname: twice\nclass: observer\nevents: message\n---\n",
    );
    hook_file(
        &project,
        "badscope.md",
        "---\nname: badscope\nclass: observer\nevents: \"*\"\nchannel: slack:room\n---\n",
    );

    let output = wisp_run(&project, &["hooks", "list", project.to_str().unwrap()]);
    assert_eq!(output.status.code(), Some(1), "{:?}", output.status);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("invalid "), "{stdout}");
    assert!(stdout.contains("class permission"), "{stdout}");
    assert!(stdout.contains("typo.md"), "{stdout}");
    assert!(stdout.contains("twice"), "{stdout}");
    assert!(stdout.contains("badscope.md"), "{stdout}");

    let json = wisp_run(
        &project,
        &["hooks", "list", project.to_str().unwrap(), "--json"],
    );
    assert_eq!(json.status.code(), Some(1), "{:?}", json.status);
    let json_out = String::from_utf8_lossy(&json.stdout);
    assert!(json_out.contains("\"invalid\":[\""), "{json_out}");
    assert!(!json_out.contains("\"invalid\":[]"), "{json_out}");
}

#[test]
fn hooks_usage_and_help_are_argv_only() {
    for args in [&["hooks", "--help"][..], &["hooks", "list", "--help"][..]] {
        let output = wisp_run(&scratch("help"), args);
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "{args:?}: {stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            stdout.contains("wisp hooks list [project-dir] [--json]"),
            "{stdout}"
        );
    }
    for args in [
        &["hooks"][..],
        &["hooks", "bogus"][..],
        &["hooks", "list", "--bogus"][..],
        &["hooks", "list", "a", "b"][..],
    ] {
        let output = wisp_run(&scratch("usage"), args);
        assert_eq!(
            output.status.code(),
            Some(2),
            "{args:?}: {:?}",
            output.status
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("wisp hooks list"), "{stderr}");
    }
}

#[test]
fn hooks_receipts_replays_the_session_journal_in_text_and_json() {
    use corelib::{BranchId, SessionId};
    use hooks::{HookReceipt, ReceiptJournal, ReceiptKind, ReceiptOutcome, HOOK_RECEIPTS_DIR};
    let root = scratch("receipts");
    let session = SessionId::new("s-cli-receipts").expect("session id");
    let mut journal = ReceiptJournal::open(
        &root.join(HOOK_RECEIPTS_DIR),
        session.clone(),
        BranchId::new("b").expect("branch"),
    )
    .expect("journal opens");
    journal
        .append(&HookReceipt::new(
            "gate".to_string(),
            ReceiptKind::PreTool,
            "pre_tool",
            "*",
            ReceiptOutcome::Deny,
            0,
            "no writes",
        ))
        .expect("append");
    journal
        .append(&HookReceipt::new(
            "obs".to_string(),
            ReceiptKind::Observe,
            "tool_completed",
            "slack:thread",
            ReceiptOutcome::ObserveNoop,
            1,
            "",
        ))
        .expect("append");
    drop(journal);

    let root_text = root.to_str().expect("utf8 path");
    let text = wisp_run(
        &root,
        &[
            "hooks",
            "receipts",
            root_text,
            "--session",
            "s-cli-receipts",
        ],
    );
    assert!(
        text.status.success(),
        "{}{}",
        String::from_utf8_lossy(&text.stdout),
        String::from_utf8_lossy(&text.stderr)
    );
    let stdout = String::from_utf8_lossy(&text.stdout);
    assert!(
        stdout.contains(
            "1 gate kind=pre_tool fact=pre_tool scope=* outcome=deny order=0 text=no writes"
        ),
        "{stdout}"
    );
    assert!(
        stdout.contains(
            "2 obs kind=observe fact=tool_completed scope=slack:thread outcome=observe-noop order=1 text="
        ),
        "{stdout}"
    );

    let json = wisp_run(
        &root,
        &[
            "hooks",
            "receipts",
            root_text,
            "--session",
            "s-cli-receipts",
            "--json",
        ],
    );
    assert!(json.status.success());
    let json_out = String::from_utf8_lossy(&json.stdout);
    assert!(
        json_out.contains("\"session\":\"s-cli-receipts\""),
        "{json_out}"
    );
    assert!(
        json_out.contains(
            "{\"sequence\":1,\"hook\":\"gate\",\"kind\":\"pre_tool\",\"fact\":\"pre_tool\",\"scope\":\"*\",\"outcome\":\"deny\",\"order\":0,\"text\":\"no writes\"}"
        ),
        "{json_out}"
    );
    assert!(
        json_out.contains("\"outcome\":\"observe-noop\""),
        "{json_out}"
    );

    // A journal belonging to another session is refused, never shown as
    // this session's receipts.
    let foreign = wisp_run(
        &root,
        &["hooks", "receipts", root_text, "--session", "s-other"],
    );
    assert_eq!(foreign.status.code(), Some(1), "{foreign:?}");
    let foreign_err = String::from_utf8_lossy(&foreign.stderr);
    assert!(foreign_err.contains("receipt journal"), "{foreign_err}");

    // A root with no receipt journal prints the empty notice in text,
    // and an empty list in JSON.
    let bare = scratch("receipts-empty");
    let bare_text = bare.to_str().expect("utf8 path");
    let empty = wisp_run(
        &bare,
        &["hooks", "receipts", bare_text, "--session", "s-other"],
    );
    assert!(empty.status.success());
    let empty_out = String::from_utf8_lossy(&empty.stdout);
    assert!(
        empty_out.contains("no hook receipts for s-other"),
        "{empty_out}"
    );
    let empty_json = wisp_run(
        &bare,
        &[
            "hooks",
            "receipts",
            bare_text,
            "--session",
            "s-other",
            "--json",
        ],
    );
    assert!(empty_json.status.success());
    assert_eq!(
        String::from_utf8_lossy(&empty_json.stdout).trim(),
        "{\"session\":\"s-other\",\"receipts\":[]}"
    );

    for args in [
        &["hooks", "receipts"][..],
        &["hooks", "receipts", root_text][..],
        &["hooks", "receipts", root_text, "--session"][..],
        &["hooks", "receipts", root_text, "--session", "not a session"][..],
        &["hooks", "receipts", root_text, "--bogus"][..],
    ] {
        let output = wisp_run(&root, args);
        assert_eq!(
            output.status.code(),
            Some(2),
            "{args:?}: {:?}",
            output.status
        );
    }
    let help = wisp_run(&root, &["hooks", "receipts", "--help"]);
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout)
        .contains("wisp hooks receipts <session-root> --session <id> [--json]"));
}
