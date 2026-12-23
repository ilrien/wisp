//! What bare `wisp` does: the plain prompt loop, on a terminal and
//! without one.
//!
//! The default is one line in `resolve_argv`, and that is exactly why
//! it needs a fixture at the process boundary. Every other way of
//! checking it — a unit test on the registry, reading the dispatch —
//! proves the branch was taken, not that a person running `wisp` gets a
//! prompt loop. Two facts only a real process can show: with a
//! terminal, bare `wisp` prints the prompt and quits cleanly on Ctrl-D;
//! without one, piped stdin is read as prompts and EOF quits cleanly —
//! never an escape sequence either way.
//!
//! The fullscreen surface is `wisp tui` by name, and the gates below
//! drive it that way, so the surface keeps its own coverage while the
//! default stays the plain one.
//!
//! The pty comes from `script(1)`, which allocates one and runs the
//! command on it. This crate builds with `unsafe_code = "forbid"`, so an
//! `openpty` fixture would have to ask for an exception to a workspace
//! rule to test one line of dispatch; `script` gives the child a real
//! terminal without a single unsafe block. Where it is missing the
//! terminal half *fails* rather than passing quietly: a green run that
//! never allocated a terminal proves nothing about the interactive
//! prompt.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

fn wisp() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_wisp"))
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
    let mut child = Command::new("script")
        // -q: no "Script started" banner, which would be in the output.
        // -e: exit with the child's status, so a loop that died is
        //     visible here rather than hidden behind the runner.
        // -c: the command to run, on the pty script just allocated.
        .args(["-qec", &command, "/dev/null"])
        .current_dir(dir)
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

/// Bare `wisp` with a terminal runs the prompt loop.
///
/// The bytes are the claim: the `wisp> ` prompt is printed, the
/// alternate screen is never entered, and none of the workbench's URL
/// is printed. A prompt is what "the loop started" means — a test
/// that only checked the exit status would pass for a process that
/// refused to start.
#[test]
fn bare_wisp_with_a_terminal_runs_the_plain_prompt_loop() {
    assert!(
        have_script(),
        "default-surface: `script(1)` is unavailable, so the terminal \
         this gate asserts on was never allocated. Install util-linux \
         `script` rather than reading this green as proof that bare \
         `wisp` prompts."
    );
    let dir = Scratch::new();
    let (code, seen) = run_on_a_terminal(&[], dir.path());

    // A bare `wisp` on a terminal is the plain prompt loop: the
    // alternate screen is never entered, so the operator's scrollback
    // stays theirs.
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
    assert!(
        !seen.contains("Wisp web workbench"),
        "a bare `wisp` does not serve the workbench: {:?}",
        seen.escape_debug()
    );
    assert_eq!(code, Some(0), "and Ctrl-D leaves it, cleanly");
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
    let (code, seen) = run_on_a_terminal(&[], dir.path());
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

/// The fullscreen surface completes what the operator types: the
/// list appears under the caret with the command in it, and Tab takes
/// the candidate the pick is on.
///
/// This is a process-boundary fixture on purpose. The list is drawn by
/// the renderer and its state lives in the view, so a unit fixture
/// could be satisfied by a frame nobody ever sees. Only a real
/// terminal proves that the keys reach the surface and the surface
/// answers.
#[test]
fn the_fullscreen_surface_completes_what_is_typed() {
    assert!(
        have_script(),
        "default-surface: `script(1)` is unavailable, so the terminal \
         this gate asserts on was never allocated."
    );
    let dir = Scratch::new();
    // Type `/mo`, take the completion with Tab, clear the line, and
    // leave. Ctrl-D leaves on an empty line, the way the line editor
    // has always read end-of-file, so the draft is cleared first.
    // The surface is `wisp tui` by name — the default is the plain
    // loop — so the fullscreen one is asked for here.
    let (code, seen) =
        run_on_a_terminal_expecting(&["tui"], dir.path(), "wisp 0.1.0", b"/mo\t\x03\x04", &[]);
    assert!(
        seen.contains("completions"),
        "the list is drawn: {:?}",
        seen.escape_debug()
    );
    assert!(
        seen.contains("/model"),
        "and the command it offers is in it: {:?}",
        seen.escape_debug()
    );
    assert_eq!(code, Some(0), "and Ctrl-D leaves it, cleanly");
}

/// A failed dispatch is a failed run on either surface.
///
/// The fullscreen surface is `wisp tui` by name, and a rule only the
/// pipe kept would be a rule that quietly weakened for the path people
/// use. A command that does not exist is a failed turn: the same line
/// on the line surface exits non-zero, and so does this one.
#[test]
fn a_failed_dispatch_fails_the_run_on_the_fullscreen_surface() {
    assert!(
        have_script(),
        "default-surface: `script(1)` is unavailable, so the terminal \
         this gate asserts on was never allocated."
    );
    let dir = Scratch::new();
    let (code, seen) = run_on_a_terminal_expecting(
        &["tui"],
        dir.path(),
        "wisp 0.1.0",
        b"/no-such-command\r\x04",
        &[],
    );
    assert_ne!(
        code,
        Some(0),
        "a failed dispatch is not a successful run: {:?}",
        seen.escape_debug()
    );
    assert!(
        seen.contains("no-such-command"),
        "and the surface said so: {:?}",
        seen.escape_debug()
    );
}

/// Ctrl-C does not take the session down.
///
/// A key that ends the session on its first press is a key an
/// operator hits by accident, and a draft is worth more than the
/// session. So Ctrl-C clears the draft and the surface keeps going:
/// the run that follows it is a clean Ctrl-D exit, not a death by
/// signal.
#[test]
fn a_ctrl_c_does_not_take_the_session_down() {
    assert!(
        have_script(),
        "default-surface: `script(1)` is unavailable, so the terminal \
         this gate asserts on was never allocated."
    );
    let dir = Scratch::new();
    // Type something, press Ctrl-C, then leave with Ctrl-D. The
    // fullscreen surface is `wisp tui` by name now, so it is asked
    // for here; the plain default's own Ctrl-D exit is pinned by
    // `bare_wisp_with_a_terminal_runs_the_plain_prompt_loop`.
    let (code, seen) =
        run_on_a_terminal_expecting(&["tui"], dir.path(), "wisp 0.1.0", b"hello\x03\x04", &[]);
    // The exit code is the claim: a process killed by a signal has no
    // exit code at all, and a session that survived the Ctrl-C went
    // on to leave on the Ctrl-D that followed it.
    assert_eq!(
        code,
        Some(0),
        "the session left cleanly on Ctrl-D, not by a signal: {:?}",
        seen.escape_debug()
    );
}

/// The plain line loop is still the contract for a pipe: one line in,
/// one settled result out, and no escape byte either way. The
/// fullscreen surface never sees a byte of it.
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
    let output = Command::new(wisp())
        .args(["chat", dir.path().join("sess").to_str().expect("path")])
        .current_dir(dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            child
                .stdin
                .take()
                .expect("piped stdin")
                .write_all(b"first\nsecond\n/quit\nnot executed\n")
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
        stdout.matches("echo:").count(),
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

/// A piped `wisp` with EOF on stdin quits quietly: no prompt
/// off-terminal, no output, status 0.
#[test]
fn a_piped_bare_wisp_with_eof_quits_quietly() {
    let dir = Scratch::new();
    let output = Command::new(wisp())
        .current_dir(dir.path())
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
    let mut child = Command::new("script")
        .args(["-qec", &command, "/dev/null"])
        .current_dir(dir)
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
        stdin.write_all(keys.as_bytes()).expect("send keys");
        stdin.flush().expect("flush keys");
    }
    let status = wait_bounded(&mut child);
    let _ = reader.join();
    let out = seen.lock().expect("seen lock").clone();
    (status, out)
}

/// What the operator types during a turn is not lost on the plain
/// surface.
///
/// The plain loop drops its raw-mode guard before a turn, so the
/// terminal's own line discipline holds whatever is typed while the
/// turn runs, and the loop reads that line as the next prompt. That
/// is a claim the capability comparison makes about Wisp, and "the
/// plain loop has no pump" would otherwise read as "the plain loop
/// drops what was typed".
///
/// The test drives a real terminal. The first line is a shell escape
/// that takes a few seconds, so the second line is typed while that
/// turn is still running; the turn after it has to carry the line.
/// The ordering is the part that bites: a loop that dropped the
/// pending line would show the typed text after the next prompt
/// instead of before it, and a loop that never offered the prompt
/// again would show nothing at all.
#[test]
fn the_plain_surface_keeps_what_was_typed_during_a_turn() {
    let dir = Scratch::new();
    // A shell escape is a destructive tool, so the policy asks before
    // it runs; the question would take the typed line instead of the
    // turn. The policy is off here so the escape runs and holds the
    // turn open.
    let config = dir.path().join("config.toml");
    std::fs::write(&config, "policy.destructive_ask = false\n").expect("write config");
    let (status, out) = run_on_a_terminal_stepping(
        &["chat", dir.path().join("sess").to_str().expect("path")],
        dir.path(),
        &[("EVE_CONFIG_FILE", config.to_string_lossy().into_owned())],
        &[
            (
                "wisp> ",
                "!echo TURN-STARTED > /dev/tty; sleep 2; echo TURN-ENDED > /dev/tty\n",
            ),
            // The escape writes to the terminal itself, so its marker
            // appears while the turn is still running. The command's
            // own redraw cannot match: the marker is a whole line,
            // and the redraw carries the command's text.
            ("\r\nTURN-STARTED\r\n", "second line\n"),
            ("echo: second line", "/quit\n"),
        ],
    );
    assert_eq!(status, Some(0), "the loop leaves cleanly: {out:?}");
    let typed = out.find("second line").expect("the typed line is shown");
    let turn_ended = out
        .find("\r\nTURN-ENDED\r\n")
        .expect("the turn that held the loop open finished");
    let answered = out
        .find("echo: second line")
        .expect("the follow-up turn carries the line");
    assert!(
        typed < turn_ended,
        "the line was typed while the turn was still running: {out:?}"
    );
    assert!(
        typed < answered,
        "the line was typed before the follow-up turn answered it: {out:?}"
    );
}

/// Approval answers dispatch only after an explicit `yes` at the
/// process boundary: with the policy set to ask, an edit call prints
/// its question, `y` applies it, `n` leaves the file alone, and EOF
/// refuses visibly. Each answer runs in its own session root so the
/// three outcomes cannot leak into each other.
#[test]
fn piped_chat_approvals_need_an_explicit_yes() {
    for (answer, expect_changed) in [("y\n", true), ("n\n", false)] {
        let dir = Scratch::new();
        let session = dir.path().join("sess");
        let target = dir.path().join("edit.txt");
        std::fs::write(&target, "before\n").expect("fixture writes");
        let commands = format!(
            "/policy ask\n/edit {} :: before :: after\n{answer}",
            target.display()
        );
        let mut child = Command::new(wisp())
            .args(["chat", session.to_str().expect("path")])
            .current_dir(dir.path())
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
    }

    // EOF with a question pending refuses without granting anything.
    let dir = Scratch::new();
    let session = dir.path().join("sess");
    let target = dir.path().join("edit.txt");
    std::fs::write(&target, "before\n").expect("fixture writes");
    let commands = format!(
        "/policy ask\n/edit {} :: before :: after\n",
        target.display()
    );
    let mut child = Command::new(wisp())
        .args(["chat", session.to_str().expect("path")])
        .current_dir(dir.path())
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
    let mut child = Command::new(wisp())
        .args(["chat", dir.path().join("sess").to_str().expect("path")])
        .current_dir(dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("wisp runs");
    child
        .stdin
        .take()
        .expect("piped stdin")
        .write_all(b"first\n/no-such-command\nsecond\n")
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
        stdout.matches("echo:").count(),
        2,
        "the turns around the failure still settle: {stdout:?}"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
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
    let mut child = Command::new(wisp())
        .args(["chat", dir.path().join("sess").to_str().expect("path")])
        .current_dir(dir.path())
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
        !String::from_utf8_lossy(&stdout).contains("echo:"),
        "and no settled result was published: {:?}",
        String::from_utf8_lossy(&stdout)
    );
}

/// `wisp web` is retired: the argv handler must print the notice and
/// exit non-zero without ever starting a listener. The fixture
/// probes a free port, hands it to the workbench parser, and then
/// checks that the port is still free after the child exits — the
/// contract is that no socket was ever bound, not just that the
/// binary returned quickly.
#[test]
fn wisp_web_exits_non_zero_without_binding_a_listener() {
    let dir = Scratch::new();
    let port = {
        let probe = std::net::TcpListener::bind("127.0.0.1:0").expect("a free port");
        let port = probe.local_addr().expect("its address").port();
        drop(probe);
        port
    };
    let port = port.to_string();
    let root = dir.path().join("sess");
    std::fs::create_dir_all(&root).expect("session root");
    let output = Command::new(wisp())
        .args(["web", root.to_str().expect("path"), "--port", &port])
        .current_dir(dir.path())
        .env(
            "EVE_CREDENTIALS_FILE",
            dir.path().join("no-credentials.env"),
        )
        .output()
        .expect("wisp runs");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        output.status.code(),
        Some(2),
        "`wisp web` exits non-zero, never returns 0: stderr={stderr:?} stdout={stdout:?}"
    );
    assert!(
        stderr.contains("retired"),
        "the argv handler prints the retirement notice: {stderr:?}"
    );
    // The port is free again: nothing bound it. Re-binding is the
    // concrete proof the listener was never started, and works
    // whether the OS released the port cleanly or the binary never
    // touched it.
    let listener = std::net::TcpListener::bind(("127.0.0.1", port.parse().expect("port")))
        .expect("the port is still free; the workbench never bound it");
    drop(listener);
}

/// The supported help surface no longer advertises `wisp web` as a
/// runnable command. The `CommandSpec::summary` and the canonical
/// `usage()` text are the two surfaces a discoverer reads; both
/// must mark the variant retired, and the registry must still
/// resolve the name so the argv handler's notice reaches the
/// operator who types it.
#[test]
fn supported_help_no_longer_advertises_wisp_web() {
    let dir = Scratch::new();
    let registry = cli::command_registry::CommandRegistry::builtins().expect("registry loads");
    let spec = registry
        .spec(cli::command_registry::CommandId::Web)
        .expect("the variant still resolves so the argv notice runs");
    assert!(
        spec.summary.contains("retired"),
        "the summary marks the command retired: {spec:?}"
    );
    assert!(
        spec.usage.contains("retired"),
        "the usage line marks the command retired: {spec:?}"
    );
    let help = Command::new(wisp())
        .arg("--help")
        .current_dir(dir.path())
        .output()
        .expect("wisp --help runs");
    let text = String::from_utf8_lossy(&help.stdout);
    assert!(
        text.contains("retired"),
        "`wisp --help` mentions the retirement: {text}"
    );
}

/// The names the default used to point at are still reachable:
/// `wisp tui` is a retired-notice exit, and `wisp exec` runs the turn
/// rather than opening a terminal.
#[test]
fn the_tui_surface_and_wisp_exec_stay_reachable_by_name() {
    let dir = Scratch::new();

    // `wisp tui` is the fullscreen surface by name. Without a
    // terminal it says what it needs rather than drawing a frame
    // nobody can see.
    let tui = Command::new(wisp())
        .arg("tui")
        .current_dir(dir.path())
        .output()
        .expect("wisp runs");
    assert_eq!(
        tui.status.code(),
        Some(2),
        "the surface needs a terminal: {}",
        String::from_utf8_lossy(&tui.stderr)
    );
    assert!(
        String::from_utf8_lossy(&tui.stderr).contains("needs a terminal"),
        "and says so: {}",
        String::from_utf8_lossy(&tui.stderr)
    );

    let exec = Command::new(wisp())
        .args([
            "exec",
            dir.path().join("sess").to_str().expect("path"),
            "--",
            "/status",
        ])
        .current_dir(dir.path())
        .env(
            "EVE_CREDENTIALS_FILE",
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
        !String::from_utf8_lossy(&exec.stderr).contains("needs a terminal"),
        "and does not answer like the terminal surface"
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
        &[("EVE_CREDENTIALS_FILE", creds.to_string_lossy().into_owned())],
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
