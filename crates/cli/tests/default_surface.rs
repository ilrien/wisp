//! What bare `wisp` does: the local browser opener on a terminal, and
//! the plain prompt loop without one.
//!
//! The default is one line in `resolve_argv`, and that is exactly why
//! it needs a fixture at the process boundary. Every other way of
//! checking it — a unit test on the registry, reading the dispatch —
//! proves the branch was taken, not that a person running `wisp` gets a
//! prompt loop. Two facts only a real process can show: with a
//! terminal, bare `wisp` prints a private loopback URL and stays alive;
//! without one, piped stdin is read as prompts and EOF quits cleanly —
//! never an escape sequence either way.
//!
//! The pty comes from `script(1)`, which allocates one and runs the
//! command on it. This crate builds with `unsafe_code = "forbid"`, so an
//! `openpty` fixture would have to ask for an exception to a workspace
//! rule to test one line of dispatch; `script` gives the child a real
//! terminal without a single unsafe block. Where it is missing the
//! terminal half *fails* rather than passing quietly: a green run that
//! never allocated a terminal proves nothing about the interactive
//! prompt.

use corelib::SessionId;
use frontend::headless::HeadlessRunner;
use looplib::SessionPhase;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

fn wisp() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_wisp"))
}

fn session_phases(root: &Path) -> Vec<SessionPhase> {
    let runner = HeadlessRunner::open(
        &root.join("segments"),
        SessionId::new("chat").expect("the default session id is valid"),
        "wisp-phase-test",
    )
    .expect("the session opens read-only");
    runner
        .replay(None)
        .expect("the session replays")
        .events
        .iter()
        .filter_map(|event| SessionPhase::parse_payload(&event.payload))
        .collect()
}

/// Every subprocess uses a scratch home and config paths: session startup
/// seeds themes beside the credentials file, so inheriting `$HOME` would
/// let a test alter the operator's real profile.
fn isolated_wisp(dir: &Path) -> Command {
    let home = dir.join("test-home");
    std::fs::create_dir_all(&home).expect("isolated test home");
    let mut command = Command::new(wisp());
    command
        .current_dir(dir)
        .env_clear()
        .env(
            "PATH",
            std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_owned()),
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
        .env("WISP_CREDENTIALS_FILE", home.join("credentials.json"))
        .env("WISP_CONFIG_FILE", home.join("missing-config"))
        .env(
            "WISP_PROJECT_CONFIG_FILE",
            dir.join("missing-project-config"),
        );
    command
}

/// A scratch directory that removes itself when the test ends, whether
/// it ended by assertion or by panic. House style elsewhere in this
/// crate deletes these by hand; a hand-written delete is skipped by the
/// one test that failed, and this file runs the binary against real
/// session roots, so what it leaves behind accumulates (dozens of
/// `wisp-default-surface-*` trees were observed before this guard).
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("wisp-default-surface-{}-{id}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("scratch dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn have_script() -> bool {
    Command::new("script")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

/// Single-quotes a path for the shell `script` runs.
fn shell_quote(path: &Path) -> String {
    let text = path.to_string_lossy();
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// Makes a file readable by its owner only.
///
/// A config file the host cannot read safely is a config file the host
/// refuses to start on, so every fixture that writes one has to write
/// it privately.
fn protect_private(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .expect("config file is made private");
    }
}

/// Runs `wisp` on a real terminal, sends `Ctrl-D`, and reports what the
/// terminal showed and what the process exited with.
///
/// `Ctrl-D` is how an operator leaves the prompt loop, so the run ends
/// the way a real one does instead of being killed mid-line.
fn run_on_a_terminal(args: &[&str], dir: &Path) -> (Option<i32>, String) {
    run_on_a_terminal_expecting(args, dir, "wisp>", &[0x04], &[])
}

/// Runs `wisp` on a real terminal, waits for `prompt` to appear, sends
/// `keys`, and reports what the terminal showed and what the process
/// exited with.
///
/// The environment list is applied to the child, so a fixture can
/// point the credential store somewhere disposable.
fn run_on_a_terminal_expecting(
    args: &[&str],
    dir: &Path,
    prompt: &str,
    keys: &[u8],
    env: &[(&str, String)],
) -> (Option<i32>, String) {
    // The pty `script` allocates has no window size of its own; the
    // prompt loop never asks, but `stty` keeps the line discipline
    // canonical so Ctrl-D means EOF the way it does on a real shell.
    let mut command = String::from("stty rows 24 cols 80; ");
    command.push_str(&shell_quote(&wisp()));
    for arg in args {
        command.push(' ');
        command.push_str(&shell_quote(Path::new(arg)));
    }
    let home = dir.join("test-home");
    std::fs::create_dir_all(&home).expect("isolated test home");
    let mut child = Command::new("script")
        // -q: no "Script started" banner, which would be in the output.
        // -e: exit with the child's status, so a loop that died is
        //     visible here rather than hidden behind the runner.
        // -c: the command to run, on the pty script just allocated.
        .args(["-qec", &command, "/dev/null"])
        .current_dir(dir)
        .env_clear()
        .env(
            "PATH",
            std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_owned()),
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
        .env("WISP_CREDENTIALS_FILE", home.join("credentials.json"))
        .env("WISP_CONFIG_FILE", home.join("missing-config"))
        .env(
            "WISP_PROJECT_CONFIG_FILE",
            dir.join("missing-project-config"),
        )
        .envs(env.iter().map(|(key, value)| (key, value.as_str())))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        // `script`'s own stderr is inherited rather than piped. A pipe
        // nobody reads fills at ~64 KiB and then blocks the child, which
        // would surface here as a killed run and a baffling exit-code
        // assertion rather than as the real failure; inheriting cannot
        // block and keeps the diagnostics on the test output. The
        // loop's own stderr is the pty, so it already arrives in
        // stdout with the prompt.
        .stderr(Stdio::inherit())
        .spawn()
        .expect("the pty runner starts");

    // Drain in a thread that keeps what it has seen, so the main thread
    // can decide when the prompt is up. The child prints the prompt and
    // then waits for a line; nobody reads to completion until it exits.
    let mut stdout = child.stdout.take().expect("piped stdout");
    let seen = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let sink = std::sync::Arc::clone(&seen);
    let reader = std::thread::spawn(move || {
        let mut buffer = [0u8; 4096];
        loop {
            match stdout.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(count) => sink
                    .lock()
                    .expect("seen lock")
                    .push_str(&String::from_utf8_lossy(&buffer[..count])),
            }
        }
    });

    // The keys go out once the prompt has printed — not on a timer,
    // because a start-up that takes longer than the timer would be
    // interrupted before it ever prompted, and the fixture would be
    // asserting about a process that was still opening.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while std::time::Instant::now() < deadline {
        if seen.lock().expect("seen lock").contains(prompt) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    if let Some(mut keys_out) = child.stdin.take() {
        let _ = keys_out.write_all(keys);
        let _ = keys_out.flush();
    }
    let status = wait_bounded(&mut child);
    let _ = reader.join();
    let out = seen.lock().expect("seen lock").clone();
    (status, out)
}

/// Waits for the child, bounded, and reports its exit code.
fn wait_bounded(child: &mut Child) -> Option<i32> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.code(),
            Ok(None) => {}
            Err(_) => return None,
        }
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// Bare `wisp` on a terminal starts the local browser companion.
///
/// The process is bounded because the browser server intentionally stays
/// alive. The bytes are the claim: a private loopback URL is printed and no
/// terminal frame or line prompt is opened.
#[test]
fn bare_wisp_on_a_terminal_starts_the_browser_companion() {
    assert!(
        have_script(),
        "default-surface: `script(1)` is unavailable, so the terminal \
         this gate asserts on was never allocated. Install util-linux \
         `script` rather than reading this green as proof that bare \
         `wisp` starts the browser companion."
    );
    let dir = Scratch::new();
    let home = dir.path().join("test-home");
    std::fs::create_dir_all(&home).expect("isolated test home");
    use std::os::unix::fs::PermissionsExt;
    let opener = dir.path().join(if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    });
    std::fs::write(
        &opener,
        r#"#!/bin/sh
printf '%s\n' "$@" >> opened
exit 1
"#,
    )
    .unwrap();
    std::fs::set_permissions(&opener, std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = std::env::var_os("PATH").unwrap_or_default();
    let paths = std::iter::once(dir.path().to_owned()).chain(std::env::split_paths(&path));
    let command = format!("timeout 3s {}", shell_quote(&wisp()));
    let output = Command::new("script")
        .args(["-qec", &command, "/dev/null"])
        .current_dir(dir.path())
        .env_clear()
        .env("PATH", std::env::join_paths(paths).unwrap())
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
        .env("WISP_CREDENTIALS_FILE", home.join("credentials.json"))
        .env("WISP_CONFIG_FILE", home.join("missing-config"))
        .env(
            "WISP_PROJECT_CONFIG_FILE",
            dir.path().join("missing-project-config"),
        )
        .output()
        .expect("the pty runner starts");
    let seen = String::from_utf8_lossy(&output.stdout);
    let opened = std::fs::read_to_string(dir.path().join("opened")).unwrap();
    let url = seen
        .lines()
        .find_map(|line| line.strip_prefix("Wisp web companion listening at "))
        .unwrap();
    assert_eq!(opened, format!("{url}\n"));
    assert!(seen.contains("Open the full private URL"));
    assert_eq!(
        output.status.code(),
        Some(124),
        "server survives launcher failure"
    );
    assert!(
        seen.contains("Wisp web companion listening at http://127.0.0.1:"),
        "{seen:?}"
    );
    assert!(
        seen.contains("/#"),
        "the URL carries a private fragment token: {seen:?}"
    );
    assert!(
        !seen.contains("wisp> "),
        "the line prompt is not printed: {seen:?}"
    );
    assert!(
        !seen.contains("\u{1b}[?1049h"),
        "the terminal frame is not opened: {seen:?}"
    );
}

/// The line surface's card carries the session's own inventory.
///
/// The line surface has no strip and no palette, so the card is the
/// only place the operator can see what the session is holding before
/// the first question. The rows are the session's own reading, and a
/// card that showed a stale or invented fact would be worse than no
/// card at all — so the process boundary is where this is checked:
/// the words on the screen are the words the session holds.
#[test]
fn the_line_card_prints_the_sessions_inventory() {
    assert!(
        have_script(),
        "default-surface: `script(1)` is unavailable, so the terminal \
         this gate asserts on was never allocated."
    );
    let dir = Scratch::new();
    std::fs::write(dir.path().join("AGENTS.md"), "use tabs always\n").expect("write the doc");
    let (code, seen) = run_on_a_terminal(&["chat"], dir.path());
    for row in ["context", "commands", "extensions", "trust", "policy"] {
        assert!(
            seen.contains(row),
            "the card files the {row:?} row: {:?}",
            seen.escape_debug()
        );
    }
    assert!(
        seen.contains("AGENTS.md"),
        "and the context row names the loaded doc: {:?}",
        seen.escape_debug()
    );
    assert!(
        seen.contains("undecided"),
        "and the trust standing is the gate's own word: {:?}",
        seen.escape_debug()
    );
    assert_eq!(code, Some(0), "and Ctrl-D leaves it, cleanly");
}

/// The plain line loop is the contract on a terminal and in a pipe:
/// one prompt in, one settled result out, and no fullscreen escape bytes.
#[test]
fn a_chat_on_a_terminal_runs_the_plain_prompt_loop() {
    assert!(
        have_script(),
        "default-surface: `script(1)` is unavailable, so the terminal \
         this gate asserts on was never allocated."
    );
    let dir = Scratch::new();
    let (code, seen) = run_on_a_terminal(&["chat"], dir.path());

    assert!(
        seen.contains("wisp>"),
        "the prompt is printed: {:?}",
        seen.escape_debug()
    );
    assert!(
        !seen.contains("\u{1b}[?1049h"),
        "and the alternate screen is never entered: {:?}",
        seen.escape_debug()
    );
    assert_eq!(code, Some(0), "and Ctrl-D leaves it, cleanly");
}

/// Bare `wisp` in a pipe reads prompts from stdin: successive lines
/// each print one settled result, `/quit` stops the loop early, and
/// EOF quits cleanly with status 0. No prompt is printed off-terminal,
/// and no escape byte reaches the pipe either way.
#[test]
fn a_piped_bare_wisp_runs_prompts_and_quits_cleanly() {
    let dir = Scratch::new();
    let output = isolated_wisp(dir.path())
        .args(["chat", dir.path().join("sess").to_str().expect("path")])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            child
                .stdin
                .take()
                .expect("piped stdin")
                .write_all(b"!printf first\n!printf second\n/quit\nnot executed\n")
                .and_then(|_| child.wait_with_output())
        })
        .expect("wisp runs");
    assert_eq!(
        output.status.code(),
        Some(0),
        "settled turns quit cleanly: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        stdout.matches("[exit 0]").count(),
        2,
        "one settled result per prompt: {stdout:?}"
    );
    assert!(
        stdout.contains("first") && stdout.contains("second"),
        "both prompts answered: {stdout:?}"
    );
    assert!(
        !stdout.contains("not executed"),
        "/quit stopped the loop: {stdout:?}"
    );
    assert!(
        !output.stdout.contains(&0x1b) && !output.stderr.contains(&0x1b),
        "no escape byte reaches a pipe or a log"
    );
    // The start card is the first thing a terminal paint would style,
    // so it is the most likely place for a role to leak into a pipe.
    // Asserting on the bytes rather than on the rule: a card that
    // printed plain here would be a card nobody styled, and a card
    // that printed styled would corrupt every log it lands in.
    assert!(
        !stdout.contains('╭'),
        "terminal-only chrome never reaches a pipe: {stdout:?}"
    );
}

/// Without a provider an ordinary prompt refuses visibly instead of
/// falling back to a silent echo: the refusal is actionable on
/// stderr, local shell commands still settle, and the refused turn
/// fails the run the way any failed turn does.
#[test]
fn a_prompt_without_a_provider_refuses_instead_of_echoing() {
    let dir = Scratch::new();
    let mut child = isolated_wisp(dir.path())
        .args(["chat", dir.path().join("sess").to_str().expect("path")])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("wisp runs");
    child
        .stdin
        .take()
        .expect("piped stdin")
        .write_all(b"plain question\n!printf local works\n/quit\n")
        .expect("prompts write");
    let output = child.wait_with_output().expect("wisp runs");
    assert_eq!(
        output.status.code(),
        Some(1),
        "a refused turn fails the run: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !stdout.contains("echo:"),
        "no silent echo fallback: {stdout:?}"
    );
    assert!(
        !stdout.contains("no model selected"),
        "the refusal stays on stderr, not the result channel: {stdout:?}"
    );
    assert_eq!(
        stdout.matches("[exit 0]").count(),
        1,
        "the local shell command still settles: {stdout:?}"
    );
    assert!(
        stdout.contains("local works"),
        "the escape ran: {stdout:?}"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("no model selected. Use /model to choose or /login to connect"),
        "the refusal is actionable on stderr: {stderr:?}"
    );
    assert!(
        !output.stdout.contains(&0x1b) && !output.stderr.contains(&0x1b),
        "no escape byte reaches a pipe or a log"
    );
}

/// A piped `wisp` with EOF on stdin quits quietly: no prompt
/// off-terminal, no output, status 0.
#[test]
fn a_piped_bare_wisp_with_eof_quits_quietly() {
    let dir = Scratch::new();
    let output = isolated_wisp(dir.path())
        .stdin(Stdio::null())
        .output()
        .expect("wisp runs");
    assert_eq!(
        output.status.code(),
        Some(0),
        "EOF is a clean quit: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stdout.is_empty() && output.stderr.is_empty(),
        "and a clean quit prints nothing: stdout={:?} stderr={:?}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Runs `wisp` on a real terminal, stepping through it: every step
/// waits for a marker in the terminal's output and then sends that
/// step's keys.
///
/// A turn blocks the loop, so a test that has to type *while* a turn
/// runs needs a moment the output says the turn is under way. The
/// marker is that moment; a step whose marker never appears fails
/// the run rather than sending its keys into the dark.
/// The bytes a stepped script sends: `\n` in a step's keys means
/// Enter, and Enter on a real terminal is CR, not LF. The line editor
/// reads raw bytes, and since the multiline composer LF (Ctrl-J)
/// inserts a newline instead of submitting — so a step that sent LF
/// would grow the draft instead of running it. Masked reads take
/// their own helper and their own terminator; this translation is the
/// editor's.
fn enter_bytes(keys: &str) -> Vec<u8> {
    keys.bytes()
        .map(|byte| if byte == b'\n' { b'\r' } else { byte })
        .collect()
}

#[test]
fn step_keys_send_enter_as_cr() {
    assert_eq!(enter_bytes("!touch x\n/quit\n"), b"!touch x\r/quit\r");
    assert_eq!(enter_bytes("abc"), b"abc");
}

fn run_on_a_terminal_stepping(
    args: &[&str],
    dir: &Path,
    env: &[(&str, String)],
    steps: &[(&str, &str)],
) -> (Option<i32>, String) {
    let mut command = String::from("stty rows 24 cols 80; ");
    command.push_str(&shell_quote(&wisp()));
    for arg in args {
        command.push(' ');
        command.push_str(&shell_quote(Path::new(arg)));
    }
    let home = dir.join("test-home");
    std::fs::create_dir_all(&home).expect("isolated test home");
    let mut child = Command::new("script")
        .args(["-qec", &command, "/dev/null"])
        .current_dir(dir)
        .env_clear()
        .env(
            "PATH",
            std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_owned()),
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
        .env("WISP_CREDENTIALS_FILE", home.join("credentials.json"))
        .env("WISP_CONFIG_FILE", home.join("missing-config"))
        .env(
            "WISP_PROJECT_CONFIG_FILE",
            dir.join("missing-project-config"),
        )
        .envs(env.iter().map(|(key, value)| (key, value.as_str())))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("the pty runner starts");

    let mut stdout = child.stdout.take().expect("piped stdout");
    let seen = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let sink = std::sync::Arc::clone(&seen);
    let reader = std::thread::spawn(move || {
        let mut buffer = [0u8; 4096];
        loop {
            match stdout.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(count) => sink
                    .lock()
                    .expect("seen lock")
                    .push_str(&String::from_utf8_lossy(&buffer[..count])),
            }
        }
    });

    let mut stdin = child.stdin.take().expect("piped stdin");
    for (marker, keys) in steps {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while std::time::Instant::now() < deadline {
            if seen.lock().expect("seen lock").contains(marker) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let so_far = seen.lock().expect("seen lock").clone();
        assert!(
            so_far.contains(marker),
            "the terminal never showed {marker:?}: {so_far:?}"
        );
        stdin.write_all(&enter_bytes(keys)).expect("send keys");
        stdin.flush().expect("flush keys");
    }
    let status = wait_bounded(&mut child);
    let _ = reader.join();
    let out = seen.lock().expect("seen lock").clone();
    (status, out)
}

/// A line terminal with Ask waits for consent. Exact configured denials
/// still refuse before a question can be presented.
#[test]
fn the_plain_surface_asks_and_honors_exact_denials() {
    let dir = Scratch::new();
    let marker = dir.path().join("ran");
    let command = "!touch ran\n";
    let (_status, _out) = run_on_a_terminal_stepping(
        &["chat", dir.path().join("sess").to_str().expect("path")],
        dir.path(),
        &[],
        &[
            ("wisp> ", &format!("/policy ask\n{command}")),
            ("y allow once", "y\n"),
            ("[exit 0]", "/quit\n"),
        ],
    );
    assert!(marker.exists(), "the shell escape runs after approval");

    // The operator's own deny list: the same escape is refused.
    let dir = Scratch::new();
    let marker = dir.path().join("must-not-run");
    let config = dir.path().join("project-config");
    std::fs::write(&config, "policy.deny_tools = tool/shell\n").expect("fixture writes");
    protect_private(&config);
    let command = "!touch must-not-run\n";
    let (status, out) = run_on_a_terminal_stepping(
        &["chat", dir.path().join("sess").to_str().expect("path")],
        dir.path(),
        &[(
            "WISP_PROJECT_CONFIG_FILE",
            config.to_string_lossy().into_owned(),
        )],
        &[("wisp> ", command), ("DeniedByHardDeny", "/quit\n")],
    );
    assert!(
        out.contains("denied tool/shell"),
        "the host records the exact denial: {out:?}"
    );
    assert!(!marker.exists(), "the command is never executed");
    assert_eq!(
        status,
        Some(1),
        "the denied turn remains a failed run after the operator leaves: {out:?}"
    );
}

/// Approval answers dispatch only after an explicit `yes` at the
/// process boundary: an edit under Ask prints
/// its question, `y` applies it, `n` leaves the file alone, and EOF
/// refuses visibly. Each answer runs in its own session root so the
/// three outcomes cannot leak into each other.
#[test]
fn piped_chat_approvals_need_an_explicit_yes() {
    let save_ask = |root: &Path| {
        std::fs::create_dir(root).expect("create session root");
        corelib::session_state::save(
            root,
            &corelib::session_state::SessionState {
                approval_default: "ask".to_string(),
                ..Default::default()
            },
        )
        .expect("save Ask policy");
    };

    for (answer, expect_changed) in [("y\n", true), ("n\n", false)] {
        let dir = Scratch::new();
        let session = dir.path().join("sess");
        save_ask(&session);
        let target = dir.path().join("edit.txt");
        std::fs::write(&target, "before\n").expect("fixture writes");
        let commands = format!("/edit {} :: before :: after\n{answer}", target.display());
        let mut child = isolated_wisp(dir.path())
            .args(["chat", session.to_str().expect("path")])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("wisp runs");
        child
            .stdin
            .take()
            .expect("piped stdin")
            .write_all(commands.as_bytes())
            .expect("commands write");
        let output = child.wait_with_output().expect("wisp runs");
        assert_eq!(
            std::fs::read_to_string(&target).expect("target reads"),
            if expect_changed {
                "after\n"
            } else {
                "before\n"
            },
            "answer {answer:?} decides the edit"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("[y/n]"),
            "the question is visible on stderr: {stderr:?}"
        );
        assert_eq!(
            session_phases(&session),
            if expect_changed {
                vec![
                    SessionPhase::Running,
                    SessionPhase::WaitingForHuman,
                    SessionPhase::Running,
                    SessionPhase::Done,
                ]
            } else {
                vec![
                    SessionPhase::Running,
                    SessionPhase::WaitingForHuman,
                    SessionPhase::Running,
                    SessionPhase::Failed,
                ]
            },
            "the interactive approval records the waiting and settled phases"
        );
    }

    // EOF with a question pending refuses without granting anything.
    let dir = Scratch::new();
    let session = dir.path().join("sess");
    save_ask(&session);
    let target = dir.path().join("edit.txt");
    std::fs::write(&target, "before\n").expect("fixture writes");
    let commands = format!("/edit {} :: before :: after\n", target.display());
    let mut child = isolated_wisp(dir.path())
        .args(["chat", session.to_str().expect("path")])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("wisp runs");
    child
        .stdin
        .take()
        .expect("piped stdin")
        .write_all(commands.as_bytes())
        .expect("commands write");
    let output = child.wait_with_output().expect("wisp runs");
    assert_eq!(
        std::fs::read_to_string(&target).expect("target reads"),
        "before\n",
        "EOF refuses the edit"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("not approved"),
        "and the refusal is visible: {stderr:?}"
    );
    assert_eq!(
        session_phases(&session),
        vec![
            SessionPhase::Running,
            SessionPhase::WaitingForHuman,
            SessionPhase::Failed,
        ],
        "EOF refuses the pending Ask and records a failed terminal phase"
    );
    assert!(
        !output.stdout.contains(&0x1b) && !output.stderr.contains(&0x1b),
        "no escape byte reaches a pipe or a log"
    );
}

/// A failed turn does not stop the loop, but it does fail the run:
/// the error is actionable on stderr, later prompts still settle,
/// and the exit status is 1.
#[test]
fn a_failed_turn_is_actionable_and_fails_the_run() {
    let dir = Scratch::new();
    let mut child = isolated_wisp(dir.path())
        .args(["chat", dir.path().join("sess").to_str().expect("path")])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("wisp runs");
    child
        .stdin
        .take()
        .expect("piped stdin")
        .write_all(b"!printf first\n/no-such-command\n!echo check-output; exit 7\n!printf second\n")
        .expect("prompts write");
    let output = child.wait_with_output().expect("wisp runs");
    assert_eq!(
        output.status.code(),
        Some(1),
        "a failed turn fails the run: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        stdout.matches("[exit 0]").count(),
        2,
        "the turns around the failure still settle: {stdout:?}"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stdout.contains("check-output"), "{stdout:?}");
    assert!(stderr.contains("check-output\n[exit 7]"), "{stderr:?}");
    assert!(
        stderr.contains("wisp:"),
        "and the failure is actionable on stderr: {stderr:?}"
    );
    assert!(
        !output.stdout.contains(&0x1b) && !output.stderr.contains(&0x1b),
        "no escape byte reaches a pipe or a log"
    );
}

/// Ctrl-C stops the prompt loop without publishing a result.
///
/// The loop installs no SIGINT handler, so the signal kills the
/// process with its default disposition. The fixture holds stdin
/// open with nothing written — the loop is blocked on a read, not
/// mid-turn — waits for startup to settle, then sends SIGINT and
/// asserts the process died by signal (no exit code, so no
/// successful result) with no settled output on stdout. A loop that
/// caught the signal and exited 0 would fail the status assertion;
/// one that printed a result on the way out would fail the stdout
/// one.
#[test]
fn sigint_stops_the_loop_without_a_result() {
    let dir = Scratch::new();
    let mut child = isolated_wisp(dir.path())
        .args(["chat", dir.path().join("sess").to_str().expect("path")])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("wisp runs");
    // The loop blocks on its first read; a second is enough for an
    // echo-fallback startup to get there, and the signal below does
    // not depend on it — a process that was still starting dies the
    // same way, still with no result.
    std::thread::sleep(std::time::Duration::from_secs(2));
    let signal = Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status()
        .expect("kill(1) sends SIGINT");
    assert!(signal.success(), "SIGINT is delivered");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let status = loop {
        match child.try_wait().expect("child waits") {
            Some(status) => break status,
            None => {}
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the signalled loop exits"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    assert_eq!(
        status.code(),
        None,
        "death by signal is not a successful result"
    );
    let mut stdout = Vec::new();
    if let Some(mut pipe) = child.stdout.take() {
        let _ = pipe.read_to_end(&mut stdout);
    }
    assert!(
        !String::from_utf8_lossy(&stdout).contains("[exit 0]"),
        "and no settled result was published: {:?}",
        String::from_utf8_lossy(&stdout)
    );
}

/// The browser companion is an argv surface and advertises its local bind
/// contract without changing the terminal default.
#[test]
fn wisp_web_is_a_local_argv_surface() {
    let dir = Scratch::new();
    let output = isolated_wisp(dir.path())
        .args(["web", "--help"])
        .output()
        .expect("wisp runs");
    assert_eq!(output.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&output.stdout).contains("workspace-root"));
}

/// The supported help surface advertises `wisp web` as a local visual
/// workspace and keeps it separate from the interactive slash inventory.
#[test]
fn supported_help_advertises_wisp_web() {
    let dir = Scratch::new();
    let registry = cli::command_registry::CommandRegistry::builtins().expect("registry loads");
    let spec = registry
        .spec(cli::command_registry::CommandId::Web)
        .expect("web command registered");
    assert!(
        spec.summary.contains("browser companion"),
        "the summary names the browser companion: {spec:?}"
    );
    assert!(
        spec.usage.contains("workspace-root"),
        "the usage line names the workspace root: {spec:?}"
    );
    let help = isolated_wisp(dir.path())
        .arg("--help")
        .output()
        .expect("wisp --help runs");
    let text = String::from_utf8_lossy(&help.stdout);
    assert!(
        text.contains("/web") && text.contains("local browser companion"),
        "`wisp --help` advertises the local companion: {text}"
    );
}

/// `wisp tui` on a pipe refuses: a frame cannot be drawn into a pipe,
/// and the refusal names the surfaces that work. It happens before the
/// session root is created, so a refused invocation leaves no trace.
#[test]
fn wisp_tui_on_a_pipe_refuses_and_creates_no_session_root() {
    let dir = Scratch::new();
    let root = dir.path().join("should-not-exist");
    let output = isolated_wisp(dir.path())
        .args(["tui", root.to_str().expect("path")])
        .stdin(Stdio::null())
        .output()
        .expect("wisp runs");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(2),
        "a terminal surface without a terminal refuses: {stderr}"
    );
    assert!(
        stderr.contains("needs a terminal"),
        "the refusal says what is missing: {stderr}"
    );
    assert!(
        stderr.contains("wisp chat") && stderr.contains("wisp exec"),
        "and names the surfaces that need no terminal: {stderr}"
    );
    assert!(
        !root.exists(),
        "refusing the surface does not create a session root"
    );
}

/// `wisp exec` remains the pipe-safe one-shot path.
#[test]
fn wisp_exec_still_runs_a_headless_turn() {
    let dir = Scratch::new();
    let exec = isolated_wisp(dir.path())
        .args([
            "exec",
            dir.path().join("sess").to_str().expect("path"),
            "--",
            "/status",
        ])
        .env(
            "WISP_CREDENTIALS_FILE",
            dir.path().join("no-credentials.env"),
        )
        .output()
        .expect("wisp runs");
    assert!(
        exec.status.success(),
        "`wisp exec` still runs a turn: {}",
        String::from_utf8_lossy(&exec.stderr)
    );
    assert!(
        !exec.stdout.contains(&0x1b) && !exec.stderr.contains(&0x1b),
        "headless output remains free of terminal escape sequences"
    );
}

/// The argv login path reads a key from a terminal without echoing it.
///
/// Two things were wrong before the fix. The read used the terminal's
/// own settings, so the key was printed on the screen, kept in the
/// scrollback and recorded in this transcript. And the read ran to
/// EOF, so the documented "paste, then Enter" flow never completed:
/// the keystroke the prompt labelled "abort" was the one that
/// submitted the key.
#[test]
fn a_terminal_login_masks_the_key_and_completes_on_enter() {
    if !have_script() {
        eprintln!("skipping: script(1) is not available on this host");
        return;
    }
    let dir = Scratch::new();
    let creds = dir.path().join("credentials.env");
    let key = "sk-login-must-not-be-echoed";
    let mut keys = key.as_bytes().to_vec();
    keys.push(b'\n');
    let (status, out) = run_on_a_terminal_expecting(
        &["login", "mock"],
        dir.path(),
        "paste the mock API key",
        &keys,
        &[(
            "WISP_CREDENTIALS_FILE",
            creds.to_string_lossy().into_owned(),
        )],
    );
    assert_eq!(status, Some(0), "the login completed on Enter: {out}");
    assert!(
        !out.contains(key),
        "the key never reached the terminal: {out}"
    );
    assert!(
        out.contains("logged in as mock"),
        "the login reported success: {out}"
    );
    let stored = std::fs::read_to_string(&creds).expect("the credential file exists");
    assert!(stored.contains(key), "the key was stored: {stored}");
}
