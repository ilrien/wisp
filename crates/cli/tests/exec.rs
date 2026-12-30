//! `wisp exec` headless runs: exit codes and sandbox levels
//! with an isolated profile, explicit demo turns, and loopback providers.

use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

/// The wisp binary under test plus an isolated credentials path so
/// provider discovery finds nothing unless a test supplies credentials.
///
/// Each call gets a private root, created O_EXCL and retried on
/// collision. A clock-only name is not unique enough: two harness
/// threads can read the same nanosecond, and a shared root lets two
/// `wisp` children contend for one session kernel lock — the loser
/// fails with `session kernel lock held` instead of exercising its
/// own sandbox.
fn wisp() -> (std::path::PathBuf, std::path::PathBuf) {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let base = std::env::temp_dir();
    let pid = std::process::id();
    let dir = loop {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let attempt = COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = base.join(format!("wisp-exec-{pid}-{nanos}-{attempt}"));
        match std::fs::create_dir(&candidate) {
            Ok(()) => break candidate,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => panic!("scratch root {}: {error}", candidate.display()),
        }
    };
    let creds = dir.join("no-credentials.env");
    (dir, creds)
}

fn run(dir: &std::path::Path, creds: &std::path::Path, args: &[&str]) -> std::process::Output {
    let exe = testsupport::binaries::probe_binary(env!("CARGO_BIN_EXE_wisp"));
    Command::new(exe)
        .arg("exec")
        .args(args)
        .current_dir(dir)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").expect("Git is on PATH"))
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
        .env("WISP_CREDENTIALS_FILE", creds)
        .output()
        .expect("wisp runs")
}

fn authorize_tools(dir: &std::path::Path, creds: &std::path::Path, root: &std::path::Path) {
    let output = run(
        dir,
        creds,
        &[
            "--session-root",
            root.to_str().unwrap(),
            "--",
            "/policy allow",
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// The same child, with a project config that denies a tool by name.
///
/// Wisp ships no deny list of its own, so a denial is always the
/// operator's own `policy.deny_tools`. These fixtures write one.
fn run_with_denied_tools(
    dir: &std::path::Path,
    creds: &std::path::Path,
    denied: &str,
    args: &[&str],
) -> std::process::Output {
    let exe = testsupport::binaries::probe_binary(env!("CARGO_BIN_EXE_wisp"));
    let config = dir.join("deny-config");
    std::fs::write(&config, format!("policy.deny_tools = {denied}\n")).expect("fixture writes");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o600))
            .expect("config file is made private");
    }
    Command::new(exe)
        .arg("exec")
        .args(args)
        .current_dir(dir)
        .env("WISP_CREDENTIALS_FILE", creds)
        .env("WISP_PROJECT_CONFIG_FILE", &config)
        .output()
        .expect("wisp runs")
}

/// The same child, same isolated credentials, some other subcommand.
/// `run` hardcodes `exec`, and the claim below is about what the exec
/// session is worth to the *rest* of the CLI.
fn run_other(
    dir: &std::path::Path,
    creds: &std::path::Path,
    args: &[&str],
) -> std::process::Output {
    let exe = testsupport::binaries::probe_binary(env!("CARGO_BIN_EXE_wisp"));
    Command::new(exe)
        .args(args)
        .current_dir(dir)
        .env("WISP_CREDENTIALS_FILE", creds)
        .output()
        .expect("wisp runs")
}

#[test]
fn exec_roots_are_unique_per_test() {
    // Pins the fixture invariant the kernel lock depends on: two roots
    // must never coincide, or sibling `wisp` children serialize on one
    // session lock instead of running their own sandbox.
    let (first, _) = wisp();
    let (second, _) = wisp();
    assert_ne!(first, second, "each test gets a private session root");
    assert!(first.is_dir() && second.is_dir(), "roots exist");
}

/// The session root is the first POSITIONAL, wherever the flags sit.
///
/// The documented grammar is `wisp exec [session-root] [--sandbox
/// LEVEL] [--] <prompt...>`, so putting `--sandbox` first must not
/// change which word is the root. The parser tested `index == 0`
/// instead, so any flag ahead of the root disqualified it and the
/// root was silently swallowed into the prompt: `--sandbox off myroot
/// -- hi` journalled under `.wisp-chat/` and prompted with "myroot
/// hi", which is a wrong directory AND a wrong prompt, with no
/// diagnostic. F9 may still create `.wisp-chat/memory/` for the
/// project's cross-session facts; that directory is not a session
/// root, so the pin checks for journal segments, not bare existence.
#[test]
fn the_session_root_is_the_first_positional_wherever_the_flags_sit() {
    for args in [
        vec!["--demo", "myroot", "--sandbox", "off", "--", "hi"],
        vec!["--demo", "--sandbox", "off", "myroot", "--", "hi"],
    ] {
        let (dir, creds) = wisp();
        let output = run(&dir, &creds, &args);
        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        assert!(
            dir.join("myroot").is_dir(),
            "the root named in the prompt is the session root for {args:?}:              created {:?}",
            std::fs::read_dir(&dir)
                .expect("root lists")
                .filter_map(|entry| entry.ok().map(|e| e.file_name()))
                .collect::<Vec<_>>()
        );
        assert!(
            !dir.join(".wisp-chat/segments").exists(),
            "the default root has no journal when one was named: {args:?}"
        );
        assert!(
            stdout.contains("hi") && !stdout.contains("myroot hi"),
            "the root is not part of the prompt: {stdout:?}"
        );
    }
}

/// Crossing `--` ends the session-root position.
///
/// The grammar is `wisp exec [session-root] [--sandbox LEVEL] [--]
/// <prompt...>`, so everything after `--` is the prompt. The root
/// branch tested neither `--` nor "a prompt has started", so `wisp exec
/// -- fix the bug` took `fix` as the root: the model was asked "the
/// bug" (a truncated question) and a stray `<cwd>/fix` session root got
/// its own journal, with nothing on stderr to say what happened.
#[test]
fn a_prompt_after_the_separator_is_never_the_session_root() {
    let (dir, creds) = wisp();
    let out = run(&dir, &creds, &["--demo", "--", "fix", "the", "bug"]);
    assert!(
        out.status.success(),
        "the turn ran: {} ",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(
        stdout.contains("echo: fix the bug"),
        "the whole prompt reaches the model: {stdout:?}"
    );
    assert!(
        !dir.join("fix").exists(),
        "no session root is minted from a prompt word: {:?}",
        std::fs::read_dir(&dir)
            .expect("root lists")
            .filter_map(|entry| entry.ok().map(|e| e.file_name()))
            .collect::<Vec<_>>()
    );
    assert!(
        dir.join(".wisp-chat").is_dir(),
        "the turn journals under the default root"
    );
}

#[test]
fn exec_turn_prints_reply_and_exits_zero() {
    let (dir, creds) = wisp();
    let root = dir.join("sess");
    let out = run(
        &dir,
        &creds,
        &["--demo", root.to_str().unwrap(), "--", "hello"],
    );
    assert!(
        out.status.success(),
        "exit 0: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("echo: hello"),
        "reply on stdout: {:?}",
        String::from_utf8_lossy(&out.stdout)
    );
}

#[test]
fn exec_final_json_is_one_typed_result_with_a_stable_outcome() {
    let (dir, creds) = wisp();
    let root = dir.join("final");
    let out = run(
        &dir,
        &creds,
        &[
            "--demo",
            "--format",
            "final-json",
            "--session-root",
            root.to_str().unwrap(),
            "--",
            "hello",
        ],
    );
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let value: provider::JVal = provider::parse_json(&out.stdout).expect("one JSON final result");
    let provider::JVal::Obj(fields) = value else {
        panic!("final result is an object");
    };
    let field = |name: &str| fields.iter().find(|(key, _)| key == name);
    assert_eq!(
        field("schema").and_then(|(_, value)| value.as_str()),
        Some("eve/final-result-v0")
    );
    assert_eq!(
        field("outcome").and_then(|(_, value)| value.as_str()),
        Some("completed")
    );
    assert!(field("session_id").is_some());
    assert!(field("event_end").is_some());
    assert_eq!(
        field("demo").map(|(_, value)| value),
        Some(&provider::JVal::Bool(true))
    );
    assert!(field("reply")
        .and_then(|(_, value)| value.as_str())
        .is_some_and(|reply| reply.contains("echo: hello")));
}

#[test]
fn exec_final_json_reports_a_session_root_creation_failure() {
    let (dir, creds) = wisp();
    let root = dir.join("occupied");
    std::fs::write(&root, b"file blocks session directory").unwrap();
    let out = run(
        &dir,
        &creds,
        &[
            "--format",
            "final-json",
            "--session-root",
            root.to_str().unwrap(),
            "--",
            "hello",
        ],
    );
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let value = provider::parse_json(&out.stdout).expect("one failure result");
    assert_eq!(value.get("session_id"), Some(&provider::JVal::Null));
    assert_eq!(value.get("reply"), Some(&provider::JVal::Null));
    assert_eq!(
        value.get("outcome").and_then(provider::JVal::as_str),
        Some("failed")
    );
    assert!(value
        .get("error")
        .and_then(provider::JVal::as_str)
        .unwrap()
        .contains("cannot create session root"));
}

#[cfg(unix)]
#[test]
fn exec_sigint_stops_a_running_shell_and_releases_the_session() {
    use std::time::{Duration, Instant};

    let (dir, creds) = wisp();
    let root = dir.join("interrupted");
    let mut child = Command::new(testsupport::binaries::probe_binary(env!(
        "CARGO_BIN_EXE_wisp"
    )))
    .current_dir(&dir)
    .env_clear()
    .env("PATH", std::env::var_os("PATH").unwrap())
    .env("HOME", &dir)
    .env(
        "RUSTUP_HOME",
        std::env::var("RUSTUP_HOME")
            .unwrap_or_else(|_| format!("{}/.rustup", std::env::var("HOME").unwrap_or_default())),
    )
    .env(
        "CARGO_HOME",
        std::env::var("CARGO_HOME")
            .unwrap_or_else(|_| format!("{}/.cargo", std::env::var("HOME").unwrap_or_default())),
    )
    .env("WISP_CONFIG_FILE", dir.join("config"))
    .env("WISP_PROJECT_CONFIG_FILE", dir.join("project-config"))
    .env("WISP_CREDENTIALS_FILE", &creds)
    .args([
        "exec",
        "--format",
        "final-json",
        "--session-root",
        root.to_str().unwrap(),
        "--",
        r#"!trap '' INT TERM; echo "$$" > shell-pid; while :; do sleep 1; done"#,
    ])
    .stdout(std::process::Stdio::piped())
    .stderr(std::process::Stdio::piped())
    .spawn()
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let shell_pid = loop {
        if let Ok(pid) = std::fs::read_to_string(dir.join("shell-pid")) {
            if let Ok(pid) = pid.trim().parse::<i32>() {
                break rustix::process::Pid::from_raw(pid).unwrap();
            }
        }
        if Instant::now() >= deadline || child.try_wait().unwrap().is_some() {
            let _ = child.kill();
            panic!(
                "shell did not start: {:?}",
                child.wait_with_output().unwrap()
            );
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    rustix::process::kill_process(
        rustix::process::Pid::from_child(&child),
        rustix::process::Signal::INT,
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = rustix::process::kill_process(shell_pid, rustix::process::Signal::KILL);
            panic!(
                "shell interruption timed out: {:?}",
                child.wait_with_output().unwrap()
            );
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let value = provider::parse_json(&output.stdout).unwrap();
    assert_eq!(
        value.get("outcome").and_then(provider::JVal::as_str),
        Some("cancelled")
    );
    assert_eq!(
        rustix::process::test_kill_process(shell_pid),
        Err(rustix::io::Errno::SRCH)
    );
    assert!(run(
        &dir,
        &creds,
        &[
            "--demo",
            "--session-root",
            root.to_str().unwrap(),
            "--",
            "resumed"
        ]
    )
    .status
    .success());
}
#[test]
fn a_prompt_without_a_selected_provider_fails_in_text_and_ndjson() {
    let (dir, creds) = wisp();
    let plain = run(&dir, &creds, &["hello"]);
    assert_eq!(plain.status.code(), Some(1));
    assert!(plain.stdout.is_empty());
    assert!(String::from_utf8_lossy(&plain.stderr).contains("no model selected"));

    let json = run(&dir, &creds, &["--format", "json", "hello"]);
    assert_eq!(json.status.code(), Some(1));
    let receipt = String::from_utf8(json.stdout).expect("NDJSON is UTF-8");
    let failed_payload = [
        looplib::SESSION_PHASE_SCHEMA.as_bytes(),
        b"\n",
        &looplib::SessionPhase::Failed.encode_payload(),
    ]
    .concat();
    assert!(
        receipt.contains(&corelib::copy_seam::encode_base64(&failed_payload)),
        "{receipt}"
    );
    assert!(!receipt.contains("\"kind\":\"message\""), "{receipt}");
    assert!(String::from_utf8_lossy(&json.stderr).contains("no model selected"));
}

#[test]
fn explicit_demo_labels_the_prompt_and_receipt_under_the_named_root() {
    let (dir, creds) = wisp();
    let plain = run(
        &dir,
        &creds,
        &["--demo", "--session-root", "named root", "two", "words"],
    );
    assert_eq!(plain.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&plain.stdout).trim(),
        "demo: echo: two words (no model called)"
    );
    assert!(dir.join("named root/segments").is_dir());
    assert!(!dir.join("two").exists());
    let json = run(
        &dir,
        &creds,
        &["--demo", "--format", "json", "--", "--literal"],
    );
    assert_eq!(json.status.code(), Some(0));
    let label = corelib::copy_seam::encode_base64(b"demo: echo: --literal (no model called)");
    assert!(String::from_utf8_lossy(&json.stdout).contains(&label));
}

#[test]
fn exec_unknown_slash_exits_one() {
    let (dir, creds) = wisp();
    let root = dir.join("sess");
    let out = run(&dir, &creds, &[root.to_str().unwrap(), "--", "/bogus"]);
    assert_eq!(out.status.code(), Some(1), "refused turn exits 1");
}

#[test]
fn exec_without_prompt_exits_two() {
    let (dir, creds) = wisp();
    // No prompt words at all: usage, exit 2. (A single bare token
    // is always the prompt — naming a root needs a prompt too.)
    let out = run(&dir, &creds, &[]);
    assert_eq!(out.status.code(), Some(2), "usage exits 2");
}

/// A bad sandbox name and an unknown flag are both CLI usage, and both
/// refuse with exit 2 — the half of the exit-code table nobody drove.
///
/// The table lists three reasons for exit 2 — no prompt, unknown flag,
/// bad sandbox name — and only the first had a fixture. The other two are
/// argv parsing, which is the cheapest thing in the binary to get wrong
/// silently: an unknown sandbox name that defaulted to `off` would hand
/// an operator an unsandboxed turn while the command line they typed
/// said otherwise.
///
/// The message matters as much as the code, because the whole reason a
/// bad name is refused rather than guessed is that the operator can be
/// told what the legal levels are.
#[test]
fn a_bad_sandbox_name_or_unknown_flag_is_usage_not_a_guess() {
    let (dir, creds) = wisp();
    let root = dir.join("sess");

    // A bad sandbox name: usage, and the reason names the legal levels.
    let out = run(
        &dir,
        &creds,
        &[root.to_str().unwrap(), "--sandbox", "bogus", "--", "hi"],
    );
    assert_eq!(
        out.status.code(),
        Some(2),
        "a bad sandbox name is CLI usage, not a silent fallback to off"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    for level in ["off", "workspace", "read-only"] {
        assert!(
            stderr.contains(level),
            "the refusal names the legal level {level:?}: {stderr:?}"
        );
    }
    // Nothing ran: no session root was written for a refused command
    // line, so a later legitimate exec is unaffected.
    assert!(
        !root.exists(),
        "a refused usage line creates no session root: {}",
        root.display()
    );

    // An unknown flag: also usage.
    let out = run(
        &dir,
        &creds,
        &[root.to_str().unwrap(), "--nope", "--", "hi"],
    );
    assert_eq!(
        out.status.code(),
        Some(2),
        "an unknown flag is CLI usage too"
    );
    assert!(
        !String::from_utf8_lossy(&out.stderr).is_empty(),
        "and it says so on stderr rather than exiting silently"
    );

    // The control: the legal names are not usage errors. `off` is
    // the default level and runs the turn.
    for level in ["off"] {
        let root = dir.join(format!("sess-{level}"));
        let out = run(
            &dir,
            &creds,
            &[
                "--demo",
                root.to_str().unwrap(),
                "--sandbox",
                level,
                "--",
                "hi",
            ],
        );
        assert_eq!(
            out.status.code(),
            Some(0),
            "--sandbox {level} is a legal level and the turn runs"
        );
    }
}

/// An exec turn journals like its interactive twin, so `wisp usage` and
/// `/resume` can see it.
///
/// The doc claimed this with nothing behind it. It is the load-bearing
/// claim of the exec surface: a headless turn that answered on stdout
/// and then threw its journal away would still exit 0 and still print
/// the right words, while every downstream surface — usage accounting,
/// `/resume`, the durable record — saw an empty session.
///
/// The byte-for-byte comparison of an exec journal against a typed one
/// lives next door in the session tests
/// (`an_exec_turn_journals_exactly_like_an_interactive_one`); this one
/// drives the real binary, because the CLI half of the claim is about
/// which directory each subcommand reads. Three distinct regressions
/// hide behind "exit 0", so each gets its own assertion: the journal
/// must live where `wisp usage` reads it; the session must be listed,
/// because the session list is what `/resume` names; and the turn's
/// facts must be in the ledger, because a turn that journaled a bare
/// string would satisfy both of the above. The control matters as much
/// as the positives: usage refuses a root with no journal at all, so
/// the exit 0 below is evidence of the journal rather than of usage
/// being permissive — and if usage ever became permissive, this control
/// is what fails.
#[test]
fn an_exec_turn_is_visible_to_usage_and_resume() {
    let (dir, creds) = wisp();
    let root = dir.join("sess");
    let out = run(
        &dir,
        &creds,
        &["--demo", root.to_str().unwrap(), "--", "hello"],
    );
    assert!(out.status.success(), "the exec turn ran");

    // `wisp usage` takes the session root, which is what exec wrote, and
    // the echo fallback bills nothing — so the zeros are expected, and
    // what is pinned is that usage can open the root at all.
    let usage = run_other(&dir, &creds, &["usage", root.to_str().unwrap()]);
    assert!(
        usage.status.success(),
        "usage opens the exec session root: {}",
        String::from_utf8_lossy(&usage.stderr)
    );
    assert!(
        String::from_utf8_lossy(&usage.stdout).contains("billed turns: 0"),
        "the echo fallback bills nothing, so usage reports zeros: {:?}",
        String::from_utf8_lossy(&usage.stdout)
    );

    // The control: a root with no journal is refused, not reported as
    // an empty session.
    let usage = run_other(&dir, &creds, &["usage", dir.to_str().unwrap()]);
    assert!(
        !usage.status.success(),
        "usage is not permissive about a root with no journal"
    );

    // One session, and it is the exec one — this is the set `/resume`
    // draws from.
    let segments = root.join("segments");
    let listed = run_other(&dir, &creds, &["list", segments.to_str().unwrap()]);
    let listed = String::from_utf8(listed.stdout).expect("list output is text");
    assert_eq!(
        listed.trim(),
        "chat",
        "the exec session is listable: {listed:?}"
    );

    // The turn itself is in the ledger as a first-class turn: RUNNING,
    // a user fact, the answer as a provider message, the turn marker,
    // and DONE. The echo fallback bills nothing and dispatches no tool
    // plan, so five facts and no call pair is the expected shape — a
    // bare string answer would show up as a different count.
    let replay = run_other(
        &dir,
        &creds,
        &["replay", segments.to_str().unwrap(), "chat"],
    );
    let facts = String::from_utf8(replay.stdout).expect("replay output is text");
    assert!(
        facts.contains("high-water=5 events=5"),
        "one exec turn journals five lifecycle and turn facts: {facts}"
    );
    assert_eq!(
        facts
            .lines()
            .filter(|line| line.contains(" message "))
            .count(),
        1,
        "the answer is one provider message: {facts}"
    );
    assert!(
        !facts.contains("call-admitted") && !facts.contains("call-settled"),
        "and the echo fallback dispatched no tool plan: {facts}"
    );
}

#[test]
fn exec_read_only_refuses_shell_before_dispatch() {
    let (dir, creds) = wisp();
    let root = dir.join("sess");
    let out = run(
        &dir,
        &creds,
        &[
            root.to_str().unwrap(),
            "--sandbox",
            "read-only",
            "--",
            "!echo hi",
        ],
    );
    assert_eq!(out.status.code(), Some(1), "denied escape exits 1");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("read-only") && stderr.contains("shell escapes disabled"),
        "the sandbox refuses shell before dispatch: {stderr}"
    );
    assert!(
        !String::from_utf8_lossy(&out.stdout).contains("hi"),
        "the shell command never ran"
    );
}

/// The opt-in Docker level fails closed without an image: it names
/// both ways to configure one (the flag and the env var), never falls
/// back to the host shell, and never prints the command's output.
#[test]
fn exec_docker_sandbox_fails_closed_without_an_image() {
    let (dir, creds) = wisp();
    let root = dir.join("sess");
    let out = run(
        &dir,
        &creds,
        &[
            root.to_str().unwrap(),
            "--sandbox",
            "docker",
            "--",
            "!echo hi",
        ],
    );
    assert_eq!(out.status.code(), Some(1), "refused escape exits 1");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        !stdout.contains("hi"),
        "the host shell never ran as a fallback: {stdout}"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("tool execution failed or was refused"),
        "the headless refusal is reported: {stderr}"
    );
}

#[test]
fn exec_workspace_cannot_relax_the_exact_shell_denial() {
    let (dir, creds) = wisp();
    let root = dir.join("sess");
    let out = run_with_denied_tools(
        &dir,
        &creds,
        "tool/shell",
        &[
            root.to_str().unwrap(),
            "--sandbox",
            "workspace",
            "--",
            "!echo hi",
        ],
    );
    assert_eq!(out.status.code(), Some(1), "denied escape exits 1");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("DeniedByHardDeny") && stderr.contains("tool/shell"),
        "the workspace sandbox cannot release the exact denial: {stderr}"
    );
    assert!(
        !String::from_utf8_lossy(&out.stdout).contains("hi"),
        "the shell command never ran"
    );
}

#[test]
fn exec_workspace_runs_the_shell_when_nothing_denies_it() {
    let (dir, creds) = wisp();
    let root = dir.join("sess");
    authorize_tools(&dir, &creds, &root);
    let out = run(
        &dir,
        &creds,
        &[
            root.to_str().unwrap(),
            "--sandbox",
            "workspace",
            "--",
            "!echo hi",
        ],
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "an undenied shell escape runs: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("hi"),
        "the shell command ran under the workspace sandbox"
    );
}

/// The workspace sandbox contains a shell that actually runs.
///
/// This is the boundary the built-in deny used to mask: while
/// `tool/shell` was refused outright, no shell ever reached the
/// executor, so the namespace's containment was never exercised by a
/// test. The fixture explicitly enables tools before testing
/// a symlink out of the project, a parent-directory escape, and a
/// hardlink alias all stay inside.
#[cfg(unix)]
#[test]
fn exec_workspace_contains_a_running_shell() {
    use std::os::unix::fs::symlink;
    let (dir, creds) = wisp();
    let root = dir.join("sess");
    authorize_tools(&dir, &creds, &root);
    let outside = dir.join("outside.txt");
    let link = dir.join("escape-link");
    symlink(&outside, &link).expect("escape symlink creates");

    let out = run(
        &dir,
        &creds,
        &[
            root.to_str().unwrap(),
            "--sandbox",
            "workspace",
            "--",
            "!printf escaped > /workspace/escape-link",
        ],
    );
    assert!(
        !outside.exists(),
        "a symlink out of the project must not touch the host target: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // A parent-directory escape stays in the namespace.
    let escaped = dir.parent().expect("temp parent").join("wisp-escaped");
    let out = run(
        &dir,
        &creds,
        &[
            root.to_str().unwrap(),
            "--sandbox",
            "workspace",
            "--",
            "!cd .. && printf escaped > /wisp-escaped",
        ],
    );
    assert!(
        !escaped.exists(),
        "a parent escape must stay in the namespace: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // A write-shaped command cannot reach a pre-existing hardlink
    // alias of a file outside the namespace.
    let hard_source = dir.join("hard-source.txt");
    let hard_alias = dir.join("hard-alias.txt");
    std::fs::write(&hard_source, "source").expect("hard source writes");
    std::fs::hard_link(&hard_source, &hard_alias).expect("hard alias creates");
    let _out = run(
        &dir,
        &creds,
        &[
            root.to_str().unwrap(),
            "--sandbox",
            "workspace",
            "--",
            "!printf changed > /workspace/hard-alias.txt",
        ],
    );
    assert_eq!(
        std::fs::read_to_string(&hard_source).expect("hard source reads"),
        "source",
        "the shell cannot modify a hardlink alias of an outside file"
    );
}

#[cfg(unix)]
#[test]
fn exec_workspace_denies_shell_independent_of_arguments() {
    use std::os::unix::fs::symlink;
    let (dir, creds) = wisp();
    let root = dir.join("sess");
    let outside = dir.join("outside.txt");
    let link = dir.join("escape-link");
    symlink(&outside, &link).expect("escape symlink creates");

    // A path-targeting shell command is refused by tool name before
    // the executor can resolve the symlink target.
    let link_command = "!printf escaped > /workspace/escape-link";
    let out = run_with_denied_tools(
        &dir,
        &creds,
        "tool/shell",
        &[
            root.to_str().unwrap(),
            "--sandbox",
            "workspace",
            "--",
            link_command,
        ],
    );
    assert!(
        !outside.exists(),
        "symlink escape must not touch host target: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("DeniedByHardDeny"),
        "the exact shell name is denied regardless of its arguments: {:?}",
        String::from_utf8_lossy(&out.stderr)
    );

    // Different shell syntax is denied by the same exact tool name.
    let escaped = dir.parent().expect("temp parent").join("wisp-escaped");
    let out = run_with_denied_tools(
        &dir,
        &creds,
        "tool/shell",
        &[
            root.to_str().unwrap(),
            "--sandbox",
            "workspace",
            "--",
            "!cd .. && printf escaped > /wisp-escaped",
        ],
    );
    assert!(
        !escaped.exists(),
        "parent escape must stay in namespace: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("DeniedByHardDeny"),
        "a different command string does not change exact-name policy: {:?}",
        String::from_utf8_lossy(&out.stderr)
    );

    // A write-shaped command likewise cannot reach a pre-existing
    // hardlink alias.
    let hard_source = dir.join("hard-source.txt");
    let hard_alias = dir.join("hard-alias.txt");
    std::fs::write(&hard_source, "source").expect("hard source writes");
    std::fs::hard_link(&hard_source, &hard_alias).expect("hard alias creates");
    let out = run_with_denied_tools(
        &dir,
        &creds,
        "tool/shell",
        &[
            root.to_str().unwrap(),
            "--sandbox",
            "workspace",
            "--",
            "!printf changed > /workspace/hard-alias.txt",
        ],
    );
    assert_eq!(
        std::fs::read_to_string(&hard_source).expect("hard source reads"),
        "source",
        "shell cannot modify hardlink alias"
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("DeniedByHardDeny"),
        "even a write-shaped command is denied by its exact tool name: {:?}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A denial the operator wrote holds even when the user authored the
/// command on the argv line.
#[test]
fn exec_default_sandbox_blocks_invoked_shell_by_exact_name() {
    let (dir, creds) = wisp();
    let root = dir.join("sess");
    let out = run_with_denied_tools(
        &dir,
        &creds,
        "tool/shell",
        &[root.to_str().unwrap(), "--", "!echo hi"],
    );
    assert_eq!(out.status.code(), Some(1), "denied escape exits 1");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("DeniedByHardDeny") && stderr.contains("tool/shell"),
        "argv-originated shell is still an exact-name denial: {stderr}"
    );
    assert!(
        !String::from_utf8_lossy(&out.stdout).contains("hi"),
        "the shell command never ran"
    );
}

/// With nothing denied, the same argv-originated shell escape runs.
#[test]
fn exec_default_sandbox_runs_the_shell_when_nothing_denies_it() {
    let (dir, creds) = wisp();
    let root = dir.join("sess");
    authorize_tools(&dir, &creds, &root);
    let out = run(&dir, &creds, &[root.to_str().unwrap(), "--", "!echo hi"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "an undenied shell escape runs: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("hi"),
        "the shell command ran"
    );
}

/// Bad `--max-budget-usd` and `--format` values are usage errors,
/// not silent defaults: a misspelled cap must never run uncapped,
/// and a misspelled format must never print the wrong shape.
#[test]
fn exec_help_distinguishes_strict_and_estimated_spend() {
    let (dir, creds) = wisp();
    let output = run(&dir, &creds, &["--help"]);
    assert_eq!(output.status.code(), Some(0));
    let help = String::from_utf8(output.stdout).expect("UTF-8 help");
    assert!(help.contains(
        "Strict ceiling. Reserves a bounded canonical Anthropic API-key route; other routes refuse."
    ));
    assert!(
        help.contains("Estimated threshold checked between requests. One request can exceed it.")
    );
    assert!(!dir.join(".wisp-chat").exists());
}

#[test]
fn exec_budget_and_format_flags_refuse_garbage() {
    for args in [
        vec!["--max-budget-usd", "abc", "--", "hi"],
        vec!["--max-budget-usd", ".", "--", "hi"],
        vec!["--max-budget-usd", "1.", "--", "hi"],
        vec!["--stop-after-budget-usd", "1e2", "--", "hi"],
        vec![
            "--max-budget-usd",
            "1",
            "--stop-after-budget-usd",
            "2",
            "--",
            "hi",
        ],
        vec!["--max-budget-usd", "-1", "--", "hi"],
        vec!["--max-budget-usd", "0.0000001", "--", "hi"],
        vec!["--max-budget-usd"],
        vec!["--format", "yaml", "--", "hi"],
        vec!["--max-budget-usd", "--", "hi"],
    ] {
        let (dir, creds) = wisp();
        let out = run(&dir, &creds, &args);
        assert_eq!(
            out.status.code(),
            Some(2),
            "a bad flag is a usage error for {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn capped_exec_checks_the_physical_virtual_route_before_sending() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::time::{Duration, Instant};

    let root = testsupport::scratch::scratch("wisp-capped-virtual");
    let dir = root.as_path();
    let priced = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let unpriced = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    priced.set_nonblocking(true).unwrap();
    unpriced.set_nonblocking(true).unwrap();
    let priced_url = format!("http://{}/v1", priced.local_addr().unwrap());
    let unpriced_url = format!("http://{}/v1", unpriced.local_addr().unwrap());
    let config = dir.join("config");
    std::fs::write(
        &config,
        "virtual.capped.routes = bprice/gpt-4o-mini, bunpriced/no-price-fixture\n\
         virtual.capped.policy = round-robin\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    std::fs::write(
        dir.join("catalog-bprice.json"),
        r#"{"ids":["gpt-4o-mini"]}"#,
    )
    .unwrap();

    std::fs::write(
        dir.join("catalog-bunpriced.json"),
        r#"{"ids":["no-price-fixture"]}"#,
    )
    .unwrap();

    let command = |args: &[&str]| {
        Command::new(testsupport::binaries::probe_binary(env!(
            "CARGO_BIN_EXE_wisp"
        )))
        .args(args)
        .current_dir(dir)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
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
        .env("WISP_CONFIG_FILE", &config)
        .env("WISP_CREDENTIALS_FILE", dir.join("credentials.env"))
        .env("WISP_PROVIDER_BPRICE_API_KEY", "fixture")
        .env("WISP_PROVIDER_BPRICE_BASE_URL", &priced_url)
        .env("WISP_PROVIDER_BUNPRICED_API_KEY", "fixture")
        .env("WISP_PROVIDER_BUNPRICED_BASE_URL", &unpriced_url)
        .output()
        .unwrap()
    };
    let session = ".wisp-chat";
    std::fs::create_dir(dir.join(session)).unwrap();
    let default = |provider, model| {
        let output = command(&["default", provider, model]);
        assert!(output.status.success(), "{output:?}");
    };
    default("bprice", "gpt-4o-mini");
    let select_virtual = || {
        let queued = command(&[
            "cmd",
            "--dir",
            session,
            "--session",
            "chat",
            "/model",
            "virtual",
            "capped",
        ]);
        assert!(queued.status.success(), "{:?}", queued);
    };

    select_virtual();
    let output = command(&[
        "exec",
        session,
        "--max-budget-usd",
        "1",
        "--",
        "strict probe",
    ]);
    let err = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{err}");
    assert!(
        err.contains("bprice/gpt-4o-mini has no verified per-request cost ceiling"),
        "{err}"
    );
    assert_eq!(
        priced.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );

    select_virtual();
    let server = std::thread::spawn(move || {
        let until = Instant::now() + Duration::from_secs(20);
        let mut stream = loop {
            match priced.accept() {
                Ok((stream, _)) => break stream,
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < until =>
                {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("priced fixture did not receive its request: {error}"),
            }
        };
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut reader = BufReader::new(&mut stream);
        let mut content_length = None;
        loop {
            let mut line = String::new();
            assert_ne!(
                reader.read_line(&mut line).unwrap(),
                0,
                "incomplete headers"
            );
            if line == "\r\n" {
                break;
            }
            if let Some((header, value)) = line.split_once(':') {
                if header.eq_ignore_ascii_case("Content-Length") {
                    content_length = Some(value.trim().parse::<usize>().unwrap());
                }
            }
        }
        let mut request = vec![0; content_length.unwrap()];
        reader.read_exact(&mut request).unwrap();
        assert!(String::from_utf8_lossy(&request).contains("\"model\":\"gpt-4o-mini\""));
        let body = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"priced route\"}}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":0,\"total_tokens\":100}}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n",
        );
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len(),
        ).unwrap();
    });
    let output = command(&[
        "exec",
        session,
        "--stop-after-budget-usd",
        "1",
        "--",
        "estimated probe",
    ]);
    assert!(output.status.success(), "{:?}", output);
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "priced route"
    );
    server.join().unwrap();
    let usage = command(&["usage", session]);
    assert!(usage.status.success(), "{:?}", usage);
    assert!(String::from_utf8_lossy(&usage.stdout).contains("gpt-4o-mini (via capped)"));
    std::fs::write(
        &config,
        "virtual.capped.routes = bunpriced/no-price-fixture, bprice/gpt-4o-mini\n",
    )
    .unwrap();
    default("bunpriced", "no-price-fixture");
    select_virtual();
    let output = command(&[
        "exec",
        session,
        "--stop-after-budget-usd",
        "1",
        "--",
        "unpriced probe",
    ]);
    let err = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{err}");
    assert!(
        err.contains("bunpriced/no-price-fixture has no price estimate"),
        "{err}"
    );
    assert_eq!(
        unpriced.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn exec_budget_limits_refuse_unbounded_or_unpriced_routes_before_connecting() {
    for (flag, model, cap, reason) in [
        (
            "--max-budget-usd",
            "gpt-4o-mini",
            "1",
            "no verified per-request cost ceiling",
        ),
        (
            "--stop-after-budget-usd",
            "fixture-unpriced",
            "1",
            "no price estimate",
        ),
        (
            "--stop-after-budget-usd",
            "gpt-4o-mini",
            "0",
            "spend threshold",
        ),
    ] {
        let scratch = testsupport::scratch::scratch("wisp-exec-budget-admission");
        let dir = scratch.as_path();
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        std::fs::write(
            dir.join("catalog-budget_fixture.json"),
            format!(r#"{{"ids":["{model}"]}}"#),
        )
        .unwrap();
        let output = Command::new(testsupport::binaries::probe_binary(env!(
            "CARGO_BIN_EXE_wisp"
        )))
        .args([
            "exec",
            "session",
            flag,
            cap,
            "--format",
            "json",
            "--",
            "synthetic",
        ])
        .current_dir(dir)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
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
        .env("WISP_CREDENTIALS_FILE", dir.join("credentials.env"))
        .env("WISP_PROVIDER_BUDGET_FIXTURE_API_KEY", "fixture-key")
        .env(
            "WISP_PROVIDER_BUDGET_FIXTURE_BASE_URL",
            format!("http://{}/v1", listener.local_addr().unwrap()),
        )
        .output()
        .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert!(stderr.contains(reason), "{stderr}");
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );

        let events = String::from_utf8(output.stdout).unwrap();
        let payloads: Vec<_> = events
            .lines()
            .filter_map(|line| {
                let frame = provider::parse_json(line.as_bytes()).ok()?;
                frame.get("payload")?.as_str().map(str::to_owned)
            })
            .collect();
        for phase in [
            looplib::SessionPhase::Running,
            looplib::SessionPhase::Failed,
        ] {
            let mut bytes = format!("{}\n", looplib::SESSION_PHASE_SCHEMA).into_bytes();
            bytes.extend(phase.encode_payload());
            assert!(payloads.contains(&corelib::b64_encode(&bytes)), "{events}");
        }
    }
}

/// Strict paid admission needs the canonical Anthropic API-key route and
/// a request shape its recorded tariff snapshot can bound. Tiny caps and
/// image inputs refuse before any socket opens, and a non-API-key
/// credential or endpoint override is refused as unenforceable.
#[test]
fn exec_strict_paid_cap_refuses_budget_images_and_plan_identity_before_connecting() {
    let scratch = testsupport::scratch::scratch("wisp-exec-paid-admission");
    let dir = scratch.as_path();
    std::fs::write(
        dir.join("catalog-anthropic.json"),
        r#"{"ids":["claude-sonnet-4"]}"#,
    )
    .unwrap();
    std::fs::write(dir.join("pic.png"), b"\x89PNG\r\n\x1a\n").unwrap();
    let command = |args: &[&str], envs: &[(&str, &str)]| {
        let mut command = Command::new(testsupport::binaries::probe_binary(env!(
            "CARGO_BIN_EXE_wisp"
        )));
        command
            .args(args)
            .current_dir(dir)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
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
            .env("WISP_CREDENTIALS_FILE", dir.join("credentials.env"));
        for (key, value) in envs {
            command.env(key, value);
        }
        command.output().unwrap()
    };

    // Canonical API key route, tiny cap: admission computes the bounded
    // ceiling and refuses before dispatch.
    let output = command(
        &[
            "exec",
            "budget-session",
            "--provider",
            "anthropic",
            "--model",
            "claude-sonnet-4",
            "--max-budget-usd",
            "0.000001",
            "--format",
            "json",
            "--",
            "strict budget probe",
        ],
        &[("WISP_PROVIDER_ANTHROPIC_API_KEY", "fixture-key")],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("cannot reserve the bounded request"),
        "{stderr}"
    );
    let events = String::from_utf8_lossy(&output.stdout);
    assert!(!events.contains("paid-reservation"), "{events}");

    // Images are outside the supported paid request shape; the tiny cap
    // also guarantees this refusal never needs a socket.
    let output = command(
        &[
            "exec",
            "image-session",
            "--provider",
            "anthropic",
            "--model",
            "claude-sonnet-4",
            "--max-budget-usd",
            "0.000001",
            "--",
            "@pic.png describe it",
        ],
        &[("WISP_PROVIDER_ANTHROPIC_API_KEY", "fixture-key")],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("strict paid reservations do not cover image inputs"),
        "{stderr}"
    );
    assert!(
        !dir.join("image-session").join("assets").exists(),
        "a refused image request stores no asset"
    );

    // OAuth access tokens are a different plan identity, not a Wisp API
    // key; with a zero cap the refusal cannot reach a socket either way.
    let output = command(
        &[
            "exec",
            "oauth-session",
            "--provider",
            "anthropic",
            "--model",
            "claude-sonnet-4",
            "--max-budget-usd",
            "0",
            "--",
            "oauth plan probe",
        ],
        &[("WISP_PROVIDER_ANTHROPIC_ACCESS_TOKEN", "fixture-token")],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("credential is not a Wisp API key"),
        "{stderr}"
    );
    assert!(stderr.contains("--stop-after-budget-usd"), "{stderr}");

    // An endpoint override is not the canonical priced route.
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    let output = command(
        &[
            "exec",
            "override-session",
            "--provider",
            "anthropic",
            "--model",
            "claude-sonnet-4",
            "--max-budget-usd",
            "0",
            "--",
            "override probe",
        ],
        &[
            ("WISP_PROVIDER_ANTHROPIC_API_KEY", "fixture-key"),
            ("WISP_PROVIDER_ANTHROPIC_BASE_URL", &base_url),
        ],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("endpoint override"), "{stderr}");
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

/// `--format json` prints the run's own events through the event
/// grammar: one JSON object per line, each naming its schema —
/// the same facts `wisp events` would show, not a second truth.
/// The echo fallback bills nothing, so the receipt here is notes
/// and markers, never usage.
#[test]
fn a_failed_shell_command_retains_output_and_exits_one_in_both_formats() {
    use corelib::SessionId;
    use frontend::headless::HeadlessRunner;
    use looplib::SessionPhase;

    let (dir, creds) = wisp();
    for format in ["text", "json"] {
        let root = dir.join(format);
        authorize_tools(&dir, &creds, &root);
        let output = run(
            &dir,
            &creds,
            &[
                "--session-root",
                root.to_str().unwrap(),
                "--format",
                format,
                "--",
                r"!echo failed-check; printf '\033[0m\n' >&2; exit 7",
            ],
        );
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("failed-check\n[stderr]"), "{stderr:?}");
        assert!(
            stderr.contains("[exit 7]") && !stderr.contains('\x1b'),
            "{stderr:?}"
        );
        if format == "text" {
            assert!(output.stdout.is_empty(), "{output:?}");
        } else {
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(stdout.contains("\"kind\":\"call-settled\""), "{stdout}");
        }
        let journal = HeadlessRunner::open(
            &root.join("segments"),
            SessionId::new("chat").unwrap(),
            "shell-check-fixture",
        )
        .unwrap()
        .replay(None)
        .unwrap();
        let mut events = journal.events.iter();
        let report = events
            .find(|event| event.kind == "message" && event.payload.ends_with(b"[exit 7]"))
            .unwrap();
        assert!(report.call.is_some());
        let settle = events
            .find(|event| event.kind == "call-settled" && event.call == report.call)
            .unwrap();
        assert_eq!(settle.payload[1], 1, "the terminal outcome is Failed");
        assert!(settle.payload.ends_with(b"exit 7"));
        assert_eq!(
            events
                .filter_map(|event| SessionPhase::parse_payload(&event.payload))
                .last(),
            Some(SessionPhase::Failed)
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn exec_format_json_prints_the_runs_own_events() {
    let (dir, creds) = wisp();
    let root = dir.join("sess");
    let out = run(
        &dir,
        &creds,
        &[
            "--demo",
            root.to_str().unwrap(),
            "--format",
            "json",
            "--",
            "xylophone",
        ],
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "the json run exits 0: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let lines: Vec<&str> = stdout.lines().collect();
    assert!(!lines.is_empty(), "the run journalled something: {stdout}");
    for line in &lines {
        assert!(
            line.starts_with('{') && line.ends_with('}'),
            "every line is one JSON object: {line}"
        );
        assert!(
            line.contains("\"schema\":\"eve/session-events-v0\""),
            "every line names its schema: {line}"
        );
    }
    assert!(
        stdout.contains("\"kind\":\"message\""),
        "the receipt carries the turn: {stdout}"
    );
    fn max_sequence(stdout: &str) -> u64 {
        stdout
            .lines()
            .filter_map(|line| {
                line.split_once("\"sequence\":")?
                    .1
                    .split(|c: char| !c.is_ascii_digit())
                    .next()?
                    .parse::<u64>()
                    .ok()
            })
            .max()
            .unwrap_or(0)
    }
    let first_high = max_sequence(&stdout);
    assert!(first_high > 0, "the receipt carries sequences: {stdout}");
    // A second run on the same root receipts only its own events:
    // the resume point is the journal's high-water before the run,
    // so every sequence in the second receipt is past the first
    // receipt's high-water. (Payloads are base64 in this grammar,
    // so scoping asserts on sequences, not substrings.)
    let out = run(
        &dir,
        &creds,
        &[
            "--demo",
            root.to_str().unwrap(),
            "--format",
            "json",
            "--",
            "again",
        ],
    );
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let second: Vec<&str> = stdout.lines().collect();
    assert!(!second.is_empty(), "the second run receipts itself");
    for line in &second {
        let sequence = line
            .split_once("\"sequence\":")
            .and_then(|(_, rest)| {
                rest.split(|c: char| !c.is_ascii_digit())
                    .next()?
                    .parse::<u64>()
                    .ok()
            })
            .expect("every receipt line carries a sequence");
        assert!(
            sequence > first_high,
            "no first-run event leaks into the second receipt: {line}"
        );
    }
}

/// A zero cap does not brick a free turn: nothing billed is
/// nothing past the cap, so the echo run — which bills nothing
/// at all — still exits 0.
#[test]
fn exec_zero_cap_runs_a_free_turn() {
    let (dir, creds) = wisp();
    let root = dir.join("sess");
    let out = run(
        &dir,
        &creds,
        &[
            "--demo",
            root.to_str().unwrap(),
            "--max-budget-usd",
            "0",
            "--",
            "hi",
        ],
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "a free turn passes a zero cap: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn exec_explicit_provider_and_model_resolves_multi_provider_routing() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    let (dir, _no_creds) = wisp();
    let creds = dir.join("credentials.env");

    let openai_listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind openai mock");
    let gemini_listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind gemini mock");
    openai_listener.set_nonblocking(true).expect("nonblocking");
    gemini_listener.set_nonblocking(true).expect("nonblocking");
    let openai_addr = openai_listener.local_addr().expect("openai addr");
    let gemini_addr = gemini_listener.local_addr().expect("gemini addr");

    let openai_reqs: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let gemini_reqs: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let openai_log = Arc::clone(&openai_reqs);
    let gemini_log = Arc::clone(&gemini_reqs);

    let read_req = |stream: &mut std::net::TcpStream| -> String {
        let mut reader = BufReader::new(stream.try_clone().expect("clone"));
        let mut head = String::new();
        let mut len = 0usize;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                break;
            }
            if let Some(rest) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                len = rest.trim().parse().unwrap_or(0);
            }
            head.push_str(&line);
            if line == "\r\n" || line == "\n" {
                break;
            }
        }
        let mut body = vec![0u8; len];
        if len > 0 {
            let _ = reader.read_exact(&mut body);
        }
        format!("{head}{}", String::from_utf8_lossy(&body))
    };

    let oa_handle = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            match openai_listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                    let req = read_req(&mut stream);
                    let first = req.lines().next().unwrap_or_default().to_string();
                    if first.starts_with("GET /v1/models") {
                        let body = r#"{"object":"list","data":[{"id":"gpt-4o","object":"model"}]}"#;
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(resp.as_bytes());
                    } else if first.starts_with("POST /v1/chat/completions") {
                        openai_log.lock().expect("lock").push(req);
                        let sse = concat!(
                            "data: {\"choices\":[{\"delta\":{\"content\":\"OpenAI routed OK\"},\"finish_reason\":null}]}\n\n",
                            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":4,\"completion_tokens\":3,\"total_tokens\":7}}\n\n",
                            "data: [DONE]\n\n"
                        );
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                            sse.len()
                        );
                        let _ = stream.write_all(resp.as_bytes());
                        break;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });

    let gm_handle = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            match gemini_listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                    let req = read_req(&mut stream);
                    let first = req.lines().next().unwrap_or_default().to_string();
                    if first.starts_with("GET /v1beta/models") {
                        let body = r#"{"models":[{"name":"models/gemini-2.5-flash"}]}"#;
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(resp.as_bytes());
                    } else if first.contains(":streamGenerateContent") {
                        gemini_log.lock().expect("lock").push(req);
                        let sse = concat!(
                            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Gemini routed OK\"}],\"role\":\"model\"}}]}\n\n",
                            "data: {\"candidates\":[{\"content\":{\"parts\":[],\"role\":\"model\"},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":4,\"candidatesTokenCount\":3,\"totalTokenCount\":7}}\n\n"
                        );
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                            sse.len()
                        );
                        let _ = stream.write_all(resp.as_bytes());
                        break;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });

    std::fs::write(
        &creds,
        format!(
            "WISP_PROVIDER_OPENAI_API_KEY=sk-exec-openai\n\
             WISP_PROVIDER_OPENAI_BASE_URL=http://{openai_addr}/v1\n\
             WISP_PROVIDER_GEMINI_API_KEY=AIza-exec-gemini\n\
             WISP_PROVIDER_GEMINI_BASE_URL=http://{gemini_addr}\n"
        ),
    )
    .expect("write multi creds");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&creds, std::fs::Permissions::from_mode(0o600)).expect("0600");
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(1_800_000_000);
    std::fs::write(
        dir.join("catalog-openai.json"),
        format!(r#"{{"ids":["gpt-4o"],"fetched_at":{now},"source":"loopback"}}"#),
    )
    .expect("openai catalog");
    std::fs::write(
        dir.join("catalog-gemini.json"),
        format!(r#"{{"ids":["gemini-2.5-flash"],"fetched_at":{now},"source":"loopback"}}"#),
    )
    .expect("gemini catalog");

    let gm_root = dir.join("sess-gemini");
    let gm_out = run(
        &dir,
        &creds,
        &[
            "--session-root",
            gm_root.to_str().unwrap(),
            "--provider",
            "gemini",
            "--model",
            "gemini-2.5-flash",
            "--",
            "ping gemini",
        ],
    );
    assert_eq!(
        gm_out.status.code(),
        Some(0),
        "gemini explicit routing exited cleanly: stderr={}",
        String::from_utf8_lossy(&gm_out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&gm_out.stdout).contains("Gemini routed OK"),
        "stdout={}",
        String::from_utf8_lossy(&gm_out.stdout)
    );
    let gm_captured = gemini_reqs.lock().expect("lock");
    assert_eq!(gm_captured.len(), 1);
    assert!(
        gm_captured[0]
            .starts_with("POST /v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse "),
        "got {}",
        gm_captured[0]
    );
    drop(gm_captured);

    let oa_root = dir.join("sess-openai");
    let oa_out = run(
        &dir,
        &creds,
        &[
            "--session-root",
            oa_root.to_str().unwrap(),
            "--provider",
            "openai",
            "--model",
            "gpt-4o",
            "--",
            "ping openai",
        ],
    );
    assert_eq!(
        oa_out.status.code(),
        Some(0),
        "openai explicit routing exited cleanly: stderr={}",
        String::from_utf8_lossy(&oa_out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&oa_out.stdout).contains("OpenAI routed OK"),
        "stdout={}",
        String::from_utf8_lossy(&oa_out.stdout)
    );
    let oa_captured = openai_reqs.lock().expect("lock");
    assert_eq!(oa_captured.len(), 1);
    assert!(
        oa_captured[0].contains("\"model\":\"gpt-4o\""),
        "got {}",
        oa_captured[0]
    );
    drop(oa_captured);

    let _ = oa_handle.join();
    let _ = gm_handle.join();
}

#[test]
fn exec_explicit_provider_or_model_rejects_demo_and_dash_values() {
    let (dir, creds) = wisp();
    for bad_args in [
        vec!["--demo", "--provider", "openai", "--", "hi"],
        vec!["--demo", "--model", "gpt-4o", "--", "hi"],
        vec!["--provider", "--model", "--", "hi"],
    ] {
        let out = run(&dir, &creds, &bad_args);
        assert_eq!(
            out.status.code(),
            Some(2),
            "expected exit 2 for {bad_args:?}, got {:?}, stderr={}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn invalid_or_misconfigured_output_schema_refuses_before_any_session_root() {
    let (dir, creds) = wisp();
    let root = dir.join("schema-refused");
    let malformed = dir.join("malformed.json");
    std::fs::write(&malformed, "{not json").unwrap();
    let unsupported = dir.join("unsupported.json");
    std::fs::write(&unsupported, r#"{"type":"string","pattern":"^a"}"#).unwrap();
    let valid = dir.join("valid.json");
    std::fs::write(&valid, r#"{"type":"object"}"#).unwrap();
    let missing = dir.join("missing.json");
    let cases = [
        (
            vec![
                "exec",
                "--demo",
                "--format",
                "final-json",
                "--output-schema",
                malformed.to_str().unwrap(),
                "--session-root",
                root.to_str().unwrap(),
                "--",
                "hello",
            ],
            "invalid JSON",
        ),
        (
            vec![
                "exec",
                "--demo",
                "--format",
                "final-json",
                "--output-schema",
                unsupported.to_str().unwrap(),
                "--session-root",
                root.to_str().unwrap(),
                "--",
                "hello",
            ],
            "unsupported schema keyword",
        ),
        (
            vec![
                "exec",
                "--demo",
                "--output-schema",
                valid.to_str().unwrap(),
                "--session-root",
                root.to_str().unwrap(),
                "--",
                "hello",
            ],
            "--output-schema requires --format final-json",
        ),
        (
            vec![
                "exec",
                "--demo",
                "--format",
                "final-json",
                "--output-schema",
                missing.to_str().unwrap(),
                "--session-root",
                root.to_str().unwrap(),
                "--",
                "hello",
            ],
            "output schema",
        ),
    ];
    for (args, needle) in cases {
        let output = Command::new(testsupport::binaries::probe_binary(env!(
            "CARGO_BIN_EXE_wisp"
        )))
        .args(&args)
        .current_dir(&dir)
        .env("WISP_CREDENTIALS_FILE", &creds)
        .output()
        .expect("wisp runs");
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        assert!(output.stdout.is_empty(), "stdout stays empty: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(needle), "{args:?}: {stderr}");
        assert!(
            !root.exists(),
            "invalid schema refuses before creating the session root: {args:?}"
        );
    }
}

#[test]
fn output_schema_mismatch_fails_with_a_typed_final_result_and_stderr_diagnostic() {
    let (dir, creds) = wisp();
    let root = dir.join("schema-mismatch");
    let schema = dir.join("schema.json");
    std::fs::write(
        &schema,
        r#"{"type":"object","required":["answer"],"properties":{"answer":{"type":"string"}},"additionalProperties":false}"#,
    )
    .unwrap();
    let out = run(
        &dir,
        &creds,
        &[
            "--demo",
            "--format",
            "final-json",
            "--output-schema",
            schema.to_str().unwrap(),
            "--session-root",
            root.to_str().unwrap(),
            "--",
            "hello",
        ],
    );
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let value = provider::parse_json(&out.stdout).expect("one JSON final result");
    assert_eq!(
        value.get("schema").and_then(provider::JVal::as_str),
        Some("eve/final-result-v0")
    );
    assert_eq!(
        value.get("outcome").and_then(provider::JVal::as_str),
        Some("failed")
    );
    assert_eq!(
        value.get("reply").and_then(provider::JVal::as_str),
        Some("demo: echo: hello (no model called)"),
        "the rejected reply stays inspectable in the receipt"
    );
    assert!(value
        .get("error")
        .and_then(provider::JVal::as_str)
        .is_some_and(|error| error.contains("output schema validation failed")));
    assert_eq!(value.get("result"), Some(&provider::JVal::Null));
    let usage = value.get("usage").expect("usage object");
    assert_eq!(
        usage.get("complete"),
        Some(&provider::JVal::Bool(true)),
        "demo made no provider call: usage is complete and empty"
    );
    assert_eq!(usage.get("rounds"), Some(&provider::JVal::Int(0)));
    assert_eq!(usage.get("cost_usd_micro"), Some(&provider::JVal::Int(0)));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("output schema validation failed"),
        "diagnostic names the contract failure: {stderr}"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).lines().count(),
        1,
        "still exactly one final result line"
    );
}
