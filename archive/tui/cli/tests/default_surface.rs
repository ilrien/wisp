//! What bare `wisp` does: the terminal surface, and how it says so when
//! there is no terminal.
//!
//! The flip is one line in `resolve_argv`, and that is exactly why it
//! needs a fixture at the process boundary. Every other way of checking
//! it — a unit test on the registry, reading the dispatch — proves the
//! branch was taken, not that a person running `wisp` gets a surface. Two
//! facts only a real process can show: with a terminal, bare `wisp` puts
//! the terminal up; without one, it refuses, exits non-zero, and names
//! `wisp web` rather than trying to serve or dying somewhere deep.
//!
//! The pty is not decoration. The surface asks `isatty` before it draws
//! anything, so a test that pipes its stdio exercises the refusal path
//! for *every* invocation — including the one it meant to test as the
//! success path. A pipe cannot stand in for it.
//!
//! The pty comes from `script(1)`, which allocates one and runs the
//! command on it. This crate builds with `unsafe_code = "forbid"`, so an
//! `openpty` fixture would have to ask for an exception to a workspace
//! rule to test one line of dispatch; `script` gives the child a real
//! terminal without a single unsafe block. Where it is missing the
//! terminal half *fails* rather than passing quietly: the alternate
//! screen is one of the two things this gate exists to prove, and a
//! green run that never allocated a terminal proves nothing about it.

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
/// `Ctrl-D` is how an operator leaves the surface, so the run ends the
/// way a real one does instead of being killed mid-frame.
fn run_on_a_terminal(args: &[&str], dir: &Path) -> (Option<i32>, String) {
    // The pty `script` allocates has no window size of its own, and a
    // terminal surface asks the window how many rows it has: without this
    // the frame is drawn into a zero-by-zero area and the fixture would
    // be asserting about a surface that legitimately drew nothing.
    let mut command = String::from("stty rows 24 cols 80; ");
    command.push_str(&shell_quote(&wisp()));
    for arg in args {
        command.push(' ');
        command.push_str(&shell_quote(Path::new(arg)));
    }
    let mut child = Command::new("script")
        // -q: no "Script started" banner, which would be in the output.
        // -e: exit with the child's status, so a surface that died is
        //     visible here rather than hidden behind the runner.
        // -c: the command to run, on the pty script just allocated.
        .args(["-qec", &command, "/dev/null"])
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        // `script`'s own stderr is inherited rather than piped. A pipe
        // nobody reads fills at ~64 KiB and then blocks the child, which
        // would surface here as a killed run and a baffling exit-code
        // assertion rather than as the real failure; inheriting cannot
        // block and keeps the diagnostics on the test output. The
        // surface's own stderr is the pty, so it already arrives in
        // stdout with the frame.
        .stderr(Stdio::inherit())
        .spawn()
        .expect("the pty runner starts");

    // Drain in a thread that keeps what it has seen, so the main thread
    // can decide when the surface is up. The child writes a frame and
    // then waits for keys; nobody reads to completion until it exits.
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

    // `Ctrl-D` goes out once the surface has drawn — not on a timer,
    // because a start-up that takes longer than the timer would be
    // interrupted before it ever painted, and the fixture would be
    // asserting about a process that was still opening.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while std::time::Instant::now() < deadline {
        if seen.lock().expect("seen lock").contains('\u{250c}') {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    if let Some(mut keys) = child.stdin.take() {
        let _ = keys.write_all(&[0x04]);
        let _ = keys.flush();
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

/// Bare `wisp` with a terminal opens the terminal surface.
///
/// The bytes are the claim: the alternate screen is entered, and none of
/// the workbench's URL is printed. A frame is what "the TUI opened" means
/// — a test that only checked the exit status would pass for a process
/// that refused to start.
#[test]
fn bare_wisp_with_a_terminal_opens_the_terminal_surface() {
    assert!(
        have_script(),
        "default-surface: `script(1)` is unavailable, so the alternate screen \
         this gate asserts was never allocated. Install util-linux `script` \
         rather than reading this green as proof that bare `wisp` draws."
    );
    let dir = Scratch::new();
    let (code, seen) = run_on_a_terminal(&[], dir.path());

    assert!(
        seen.contains("\u{1b}[?1049h"),
        "the alternate screen is entered: {:?}",
        seen.escape_debug()
    );
    assert!(
        seen.contains('\u{250c}'),
        "and the composer's top border is drawn: {:?}",
        seen.escape_debug()
    );
    assert!(
        !seen.contains("Wisp web workbench"),
        "a bare `wisp` does not serve the workbench: {:?}",
        seen.escape_debug()
    );
    assert_eq!(code, Some(0), "and Ctrl-D leaves it, cleanly");
}

/// Bare `wisp` in a pipe refuses, exits non-zero, and points at
/// `wisp exec` — the only headless fallback left after the workbench
/// was retired (`docs/design/web-retirement.md`). The terminal
/// surface still needs a terminal, and says so; the older
/// `wisp web` mention in this guidance is gone because the workbench
/// itself is gone.
#[test]
fn a_piped_bare_wisp_refuses_and_points_at_wisp_exec() {
    let dir = Scratch::new();
    let output = Command::new(wisp())
        .current_dir(dir.path())
        .output()
        .expect("wisp runs");
    assert_eq!(
        output.status.code(),
        Some(1),
        "a terminal surface with no terminal is refused, not attempted"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("needs a terminal"),
        "and says why: {stderr:?}"
    );
    assert!(
        stderr.contains("wisp exec"),
        "naming `wisp exec` as the way to run without one: {stderr:?}"
    );
    assert!(
        !stderr.contains("wisp web"),
        "no longer names the retired workbench: {stderr:?}"
    );
    assert!(
        !output.stderr.contains(&0x1b) && !output.stdout.contains(&0x1b),
        "no escape byte reaches a pipe or a log: {stderr:?}"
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

/// The surfaces the default was pointing at are still reachable by name:
/// `wisp tui` refuses in a pipe for its own reasons, and `wisp exec` runs
/// the turn rather than opening a terminal.
#[test]
fn wisp_tui_and_wisp_exec_stay_reachable_by_name() {
    let dir = Scratch::new();

    let tui = Command::new(wisp())
        .arg("tui")
        .current_dir(dir.path())
        .output()
        .expect("wisp runs");
    assert_eq!(
        tui.status.code(),
        Some(1),
        "`wisp tui` is still the terminal surface, refusing in a pipe"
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

/// The registry's own answer to "what does bare `wisp` mean", asserted at
/// the seam the flip changed.
#[test]
fn the_registry_resolves_a_bare_invocation_to_the_terminal_surface() {
    let registry = cli::command_registry::CommandRegistry::builtins().expect("registry loads");
    let invocation = registry
        .resolve_argv(&[])
        .expect("a bare invocation resolves");
    assert_eq!(
        invocation.id,
        cli::command_registry::CommandId::Tui,
        "bare `wisp` is the terminal surface"
    );
}
