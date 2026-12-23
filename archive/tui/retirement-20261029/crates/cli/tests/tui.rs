//! `wisp tui` at the process boundary: the surface needs a terminal, and
//! says so without touching one.
//!
//! The terminal surface is back (`docs/design/tui-revival-v0.md`), so
//! the name is no longer a retirement notice. What cannot be asserted
//! anywhere but here is what the binary does with the name when there
//! is no terminal: whether it refuses before it can enter raw mode,
//! whether it names the surfaces that do not need one, and whether
//! the refusal stays free of escape sequences on a pipe.

use std::path::PathBuf;
use std::process::Command;

fn wisp() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_wisp"))
}

fn scratch() -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let id = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("wisp-tui-cli-{}-{id}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

/// The refusal is the whole point of this test: without a terminal
/// the surface must say so and stop, naming the surfaces that do not
/// need one. Without the check the run could enter raw mode (or fail
/// deeper in), and the worst outcome — escape sequences and cursor
/// moves in a CI log — is invisible until someone reads the log.
///
/// The ESC assertion is the part that actually bites: a message on
/// stderr is easy, and a clean stream with no escape byte is what
/// makes the refusal trustworthy.
#[test]
fn tui_without_a_terminal_says_so_and_writes_no_escape_sequences() {
    let dir = scratch();
    let output = Command::new(wisp())
        .arg("tui")
        .arg(dir.join("sess"))
        .output()
        .expect("wisp runs");

    assert_eq!(
        output.status.code(),
        Some(2),
        "a surface that needs a terminal refuses without one, and says so"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("needs a terminal"),
        "and it says why: {stderr:?}"
    );
    for alternative in ["wisp chat", "wisp exec"] {
        assert!(
            stderr.contains(alternative),
            "naming {alternative} as the way to run now: {stderr:?}"
        );
    }
    assert!(
        !output.stderr.contains(&0x1b) && !output.stdout.contains(&0x1b),
        "no escape byte reaches a pipe or a log: stdout={:?} stderr={stderr:?}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        !dir.join("sess").exists(),
        "a refused command line writes no session root either: {}",
        dir.join("sess").display()
    );
}

/// A redirected stdout gets the plain loop, not the frames.
///
/// The screen is stdout, so a stdout that is a file would receive the
/// frames as escape sequences - and the plain contract is that a
/// redirected stream never sees one. A bare `wisp` whose stdout is a
/// pipe therefore reads prompts from its stdin and prints settled
/// results, byte for byte, the way it always has.
#[test]
fn a_redirected_stdout_never_receives_a_frame() {
    let dir = scratch();
    let output = Command::new(wisp())
        .arg("chat")
        .arg(dir.join("sess"))
        .current_dir(&dir)
        .env("EVE_CREDENTIALS_FILE", dir.join("no-credentials.env"))
        .output()
        .expect("wisp runs");
    assert!(
        !output.stdout.contains(&0x1b),
        "no escape byte reaches a redirected stream: {:?}",
        String::from_utf8_lossy(&output.stdout)
    );
}

/// `wisp tui` takes an optional session root and nothing else. Extra
/// words are a usage error rather than a silently ignored tail, which
/// is the same rule every other single-argument command follows.
#[test]
fn tui_takes_a_session_root_and_nothing_else() {
    let dir = scratch();
    let output = Command::new(wisp())
        .args(["tui", "one", "two"])
        .current_dir(&dir)
        .output()
        .expect("wisp runs");
    assert_eq!(
        output.status.code(),
        Some(2),
        "extra arguments are usage: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !String::from_utf8_lossy(&output.stderr).is_empty(),
        "and the refusal is written down"
    );
}

/// The surface is discoverable: `wisp --help` lists it, and it is not
/// listed as retired — it is not a retirement, it is a surface.
#[test]
fn the_tui_surface_is_discoverable_from_help_and_the_registry() {
    let dir = scratch();
    let help = Command::new(wisp())
        .arg("--help")
        .current_dir(&dir)
        .output()
        .expect("wisp runs");
    let text = String::from_utf8_lossy(&help.stdout);
    assert!(text.contains("tui"), "help lists the tui command: {text}");
    assert!(
        !text.contains("\u{1b}"),
        "and plain help stays free of escape bytes"
    );

    // The in-session surface refuses it before any dispatch: a terminal
    // cannot be opened from inside one, so `/tui` is the registry's
    // stated refusal rather than a silent no-op.
    let mut session = Command::new(wisp());
    session
        .args([
            "exec",
            dir.join("sess").to_str().expect("path"),
            "--",
            "/tui",
        ])
        .current_dir(&dir)
        .env("EVE_CREDENTIALS_FILE", dir.join("no-credentials.env"));
    let typed = session.output().expect("wisp runs");
    let refusal = String::from_utf8_lossy(&typed.stderr);
    assert!(
        refusal.contains("unavailable on session") && refusal.contains("wisp tui"),
        "the session surface refuses an argv-only command by name, and says where it \
         lives: {refusal:?}"
    );
}
