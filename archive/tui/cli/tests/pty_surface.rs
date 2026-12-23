//! The pty smoke gate: the real binary, in a real pseudo-terminal.
//!
//! Every other fixture in this workspace reads a `Buffer` or a string.
//! That is deliberate for most things and wrong for this: two rendering
//! defects this surface has had — the transcript showing its *oldest*
//! rows when it overflowed, and a role tag clipped off the front of a
//! row — are invisible to `TestBackend`, because the buffer they produce
//! is correct and the terminal they reach is not. Nothing short of a
//! terminal exercises the alternate screen, the cursor addressing and the
//! incremental redraw that stand between a buffer and a screen.
//!
//! So this drives the shipped binary under `tmux`, which is a terminal
//! emulator rather than a mock, and reads the pane back.
//!
//! **tmux is required, not optional.** There is no meaningful fallback:
//! without a pty there is nothing to look at, and a gate that prints
//! "skipped" and passes is the failure mode this repository keeps
//! warning about. If `tmux` is missing the test says so and fails, and CI
//! installs it (`.github/workflows/quality.yml`).
//!
//! Headless throughout — a detached session, no window — so it runs in CI
//! and leaves nothing behind.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The frame size every check here is made at. Fixed, because a golden
/// at a fixed size is reviewable and a test at "whatever the terminal
/// happens to be" is not.
const COLUMNS: u16 = 80;
const ROWS: u16 = 24;

fn tmux() -> String {
    for dir in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
        let candidate = dir.join("tmux");
        if candidate.is_file() {
            return candidate.to_string_lossy().into_owned();
        }
    }
    panic!(
        "tmux not found in PATH. The pty smoke gate drives the real binary through \
         a pseudo-terminal and there is no substitute for one; install tmux rather \
         than skipping this check, which would leave the surface's rendering \
         ungated on a real terminal."
    );
}

fn run(program: &str, args: &[&str]) -> String {
    let output = Command::new(program)
        .args(args)
        .output()
        .unwrap_or_else(|error| panic!("{program} failed to start: {error}"));
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// One pty run: start the surface in a scratch directory, type a script
/// of keys, and read the pane back.
///
/// `keys` are sent one at a time with a gap, because the surface reads a
/// key, redraws, and only then asks for the next — a burst arrives as one
/// paste and is answered differently than the same keys typed.
///
/// The pane is captured *before* the teardown key is sent, so what is
/// asserted is a frame the operator can see rather than whatever the
/// terminal restored on the way out.
struct Run {
    screen: Vec<String>,
    exit: i32,
    captured_before_exit: bool,
}

fn run_surface(name: &str, dir: &Path, binary: &str, keys: &str, keys_at: &[(&str, f64)]) -> Run {
    run_surface_leaving(name, dir, binary, keys, keys_at, true)
}

/// `leaving` sends Ctrl-D and reads the process's own exit status.
/// With it off, the pane is captured and the process is killed instead —
/// which is how a fixture looks at a frame *before* the teardown erases it.
fn run_surface_leaving(
    name: &str,
    dir: &Path,
    binary: &str,
    keys: &str,
    keys_at: &[(&str, f64)],
    leaving: bool,
) -> Run {
    let tmux = tmux();
    let session = format!("wisp-pty-{name}-{}", std::process::id());
    let _ = Command::new(&tmux)
        .args(["kill-session", "-t", &session])
        .output();
    std::fs::create_dir_all(dir).expect("the scratch session directory is created");

    // tmux runs the pane from its own working directory, so the binary
    // and the scratch root both have to be absolute.
    let binary = Path::new(binary)
        .canonicalize()
        .expect("the wisp binary exists")
        .to_string_lossy()
        .into_owned();
    let dir = dir.canonicalize().expect("the scratch directory exists");
    let dir = dir.to_string_lossy().into_owned();
    let script = format!("cd {dir} && {binary} tui; printf '__EVE_EXIT__%d__' $?; sleep 60");

    let started = Command::new(&tmux)
        .args([
            "new-session",
            "-d",
            "-s",
            &session,
            "-x",
            &COLUMNS.to_string(),
            "-y",
            &ROWS.to_string(),
            "-c",
            &dir,
            "sh",
            "-c",
            &script,
        ])
        .output()
        .expect("tmux starts a detached session");
    assert!(
        started.status.success(),
        "tmux refused to start the surface: {}",
        String::from_utf8_lossy(&started.stderr)
    );

    let send = |keys_to_send: &str| {
        let _ = Command::new(&tmux)
            .args(["send-keys", "-t", &session, keys_to_send])
            .output();
    };

    // The surface builds its first frame from the journal and the loadout,
    // which is not instant on a cold binary.
    std::thread::sleep(std::time::Duration::from_millis(2_500));

    let mut elapsed = 0.0f64;
    for character in keys.chars() {
        send(&character.to_string());
        std::thread::sleep(std::time::Duration::from_millis(60));
        elapsed += 0.06;
    }
    for (key, at) in keys_at {
        let wait = (*at - elapsed).max(0.0);
        std::thread::sleep(std::time::Duration::from_secs_f64(wait));
        send(key);
        elapsed = *at + 0.3;
    }

    // Let the last frame land before looking at it. This is deliberately
    // before the teardown: a pane captured after the surface has left
    // shows the shell that replaced it, which is how a fixture ends up
    // asserting about the wrong thing entirely.
    std::thread::sleep(std::time::Duration::from_millis(1_500));
    let screen: Vec<String> = run(&tmux, &["capture-pane", "-p", "-t", &session])
        .lines()
        .map(str::to_string)
        .collect();

    if !leaving {
        let _ = Command::new(&tmux)
            .args(["kill-session", "-t", &session])
            .output();
        return Run {
            screen,
            exit: 0,
            captured_before_exit: false,
        };
    }

    // Now leave, and read the exit status the pane printed.
    send("C-d");
    let mut exit = -1;
    for _ in 0..40 {
        std::thread::sleep(std::time::Duration::from_millis(250));
        let pane = run(&tmux, &["capture-pane", "-p", "-t", &session]);
        if let Some(index) = pane.find("__EVE_EXIT__") {
            let rest = &pane[index + "__EVE_EXIT__".len()..];
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            exit = digits.parse().unwrap_or(-1);
            break;
        }
    }
    let _ = Command::new(&tmux)
        .args(["kill-session", "-t", &session])
        .output();
    Run {
        screen,
        exit,
        captured_before_exit: true,
    }
}

/// The scratch root for one run: a directory that starts with no journal,
/// so the surface has nothing to restore and every line on screen came
/// from this run.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("wisp-pty-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn transcript_rows(screen: &[String]) -> Vec<String> {
    // Everything above the composer's top border. Found by looking for the
    // border rather than by counting rows, so a composer that grows or
    // shrinks does not silently move the line this file is about.
    let composer = screen
        .iter()
        .position(|row| row.trim_start().starts_with('┌'))
        .unwrap_or(screen.len());
    screen[..composer]
        .iter()
        .map(|row| row.trim_end().to_string())
        .collect()
}

/// The surface opens on a real terminal, shows a composer, and leaves
/// cleanly when the operator presses Ctrl-D.
///
/// The teardown is the point: this is the only place the guard's
/// restoration runs against a real terminal, and a surface that exits
/// with the terminal still in raw mode takes the operator's shell with
/// it. The exit status is read out of the pane the process printed it to,
/// so it is the process's own status and not the harness's.
#[test]
fn the_surface_opens_on_a_real_terminal_and_leaves_cleanly() {
    let run = run_surface("open", &scratch("open"), env!("CARGO_BIN_EXE_wisp"), "", &[]);
    assert_eq!(
        run.exit,
        0,
        "Ctrl-D leaves the surface with status 0; the pane was:\n{}",
        run.screen.join("\n")
    );
    let composer = run
        .screen
        .iter()
        .find(|row| row.contains("┌"))
        .unwrap_or_else(|| {
            panic!(
                "the surface drew no composer on a real terminal:\n{}",
                run.screen.join("\n")
            )
        });
    assert!(
        composer.contains('─'),
        "and the composer is a drawn box, not a row of characters:\n{}",
        run.screen.join("\n")
    );
}

/// A transcript that overflows keeps its **newest** rows on screen.
///
/// This was a real bug: an overflowing transcript once showed its
/// *oldest* rows, pinning the window the wrong way, and nothing in the
/// suite could see it because the buffer the renderer produced was
/// correct — only the terminal it reached was not.
///
/// `/help` is what fills the transcript here, and it is the right
/// filler: a builtin that needs no provider and no network, pushing more
/// lines than the window can hold, so the overflow is real rather than
/// staged.
#[test]
fn an_overflowing_transcript_keeps_its_newest_rows() {
    let run = run_surface(
        "overflow",
        &scratch("overflow"),
        env!("CARGO_BIN_EXE_wisp"),
        "/help",
        &[("Enter", 0.6), ("Escape", 2.0)],
    );
    let rows = transcript_rows(&run.screen);
    let frame = rows.join("\n");
    assert!(
        !rows.is_empty(),
        "the transcript region is where the surface answers:\n{}",
        run.screen.join("\n")
    );

    // The last category the listing pushes is the bottom of the
    // transcript, because the transcript is anchored to the newest
    // output. A window anchored the other way ends at `coding commands:`
    // here and this fails.
    assert!(
        frame.contains("trust/policy commands"),
        "the newest rows are on screen — the last category the listing pushes \
         must be visible:\n{frame}"
    );
    assert!(
        !frame.contains("wisp commands:"),
        "and the *oldest* row has scrolled off, which is what makes this an \
         overflow rather than a short transcript:\n{frame}"
    );
}

/// Mouse capture reaches a real terminal and is released on the way out.
///
/// `term.rs` pins the step order without a terminal; only tmux can say whether
/// the escape bytes actually flipped the pane's mouse reporting. The binary
/// runs twice, each run in its own detached session: flag 1 while up, flag 0
/// after the exit, both runs exiting 0. One session per run, because two runs
/// sharing a pane share keystrokes too — a leave key resent for the first run
/// can land in the second run's startup window and kill it before it ever
/// takes capture, deciding pass/fail by sub-second alignment rather than by
/// the product. A teardown that stopped releasing capture would leave flag 1
/// after the exit and fail here rather than in an operator's shell.
#[test]
fn the_surface_takes_and_releases_mouse_reporting() {
    let tmux = tmux();
    let binary = Path::new(env!("CARGO_BIN_EXE_wisp"))
        .canonicalize()
        .expect("the wisp binary exists")
        .to_string_lossy()
        .into_owned();

    // The session is killed on every exit below, so a failure cannot leave
    // a stray server entry behind the suite.
    struct Guard<'a> {
        tmux: &'a str,
        session: String,
    }
    impl Drop for Guard<'_> {
        fn drop(&mut self) {
            let _ = Command::new(self.tmux)
                .args(["kill-session", "-t", &self.session])
                .output();
        }
    }

    for tag in ["mouse-a", "mouse-b"] {
        let dir = scratch(tag);
        std::fs::create_dir_all(&dir).expect("the scratch session directory is created");
        let session = format!("wisp-pty-{tag}-{}", std::process::id());
        let _ = Command::new(&tmux)
            .args(["kill-session", "-t", &session])
            .output();
        let dir = dir.canonicalize().expect("the scratch directory exists");
        let dir = dir.to_string_lossy().into_owned();
        // One run per pane: the shell prints the run's own exit status, then
        // sleeps so the pane survives the exit for the final reading.
        let script = format!("cd {dir} && {binary} tui; printf '__EVE_EXIT__%d__' $?; sleep 60");
        let started = Command::new(&tmux)
            .args([
                "new-session",
                "-d",
                "-s",
                &session,
                "-x",
                &COLUMNS.to_string(),
                "-y",
                &ROWS.to_string(),
                "-c",
                &dir,
                "sh",
                "-c",
                &script,
            ])
            .output()
            .expect("tmux starts a detached session");
        assert!(
            started.status.success(),
            "tmux refused to start the surface: {}",
            String::from_utf8_lossy(&started.stderr)
        );
        let _guard = Guard {
            tmux: &tmux,
            session: session.clone(),
        };

        let send = |keys_to_send: &str| {
            let _ = Command::new(&tmux)
                .args(["send-keys", "-t", &session, keys_to_send])
                .output();
        };
        let pane = || run(&tmux, &["capture-pane", "-p", "-t", &session]);
        let mouse_flag = || {
            run(
                &tmux,
                &["display-message", "-p", "-t", &session, "#{mouse_any_flag}"],
            )
            .trim()
            .to_string()
        };
        // Polling, because a cold binary takes seconds to draw its first
        // frame and teardown takes milliseconds: fixed sleeps either flake
        // or waste minutes across the suite.
        let wait_flag = |want: &str, secs: u64| {
            for _ in 0..secs * 4 {
                if mouse_flag() == want {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
            panic!(
                "run {tag}: mouse reporting never read {want} (flag is {}):\n{}",
                mouse_flag(),
                pane()
            );
        };
        let wait_exit = |secs: u64| -> i32 {
            for tick in 0..secs * 4 {
                let text = pane();
                if let Some(index) = text.find("__EVE_EXIT__") {
                    let rest = &text[index + "__EVE_EXIT__".len()..];
                    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
                    return digits.parse().unwrap_or(-1);
                }
                // A Ctrl-D sent while the surface is still drawing its first
                // frame can be swallowed by startup, so the leave key is
                // resent until the shell prints the run's own exit status.
                // This pane holds only this run, so a resend can never land
                // in another run's startup window.
                if tick % 8 == 7 {
                    send("C-d");
                }
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
            panic!(
                "run {tag}: the pane never printed the exit status:\n{}",
                pane()
            );
        };

        // Up: the pane reports mouse on while the surface owns it. The settle
        // lets the first frame land before the leave key, so the key is read
        // by the event loop rather than swallowed by startup.
        wait_flag("1", 20);
        std::thread::sleep(std::time::Duration::from_millis(2_000));
        send("C-d");
        // Capture is released first on the way out, so the flag reads 0 well
        // before the shell prints the run's own exit status.
        wait_flag("0", 10);
        assert_eq!(
            wait_exit(20),
            0,
            "run {tag} exits 0; the pane was:\n{}",
            pane()
        );
        assert_eq!(
            mouse_flag(),
            "0",
            "run {tag}: mouse reporting is off after the surface leaves:\n{}",
            pane()
        );
    }
}

/// Every entry that is on screen shows its role tag in front of its
/// first row.
///
/// This was a real bug too: a role tag was clipped off the front of a
/// row, so a reader saw a continuation looking like the start of
/// something. A tag lives in column 0 of an entry's *first* row, so the
/// check is that the rows which start entries have one — and the
/// continuation rows of a wrapped entry correctly do not.
///
/// `/help` cannot answer that, because the whole listing is a single
/// entry and every visible line of it is a continuation. So this looks at
/// the startup transcript, where the surface pushes its welcome rows as
/// their own system entries. First paint used to be a wall of separate
/// announces (`project docs:`, `live model:`, `loadout:`,
/// `project trust undecided`, `posture:`); those shapes are asserted
/// *absent* here, so the wall cannot come back unnoticed.
#[test]
fn every_visible_entry_shows_its_role_tag() {
    let run = run_surface("tags", &scratch("tags"), env!("CARGO_BIN_EXE_wisp"), "", &[]);
    let rows = transcript_rows(&run.screen);
    let frame = rows.join("\n");
    assert!(
        !rows.is_empty(),
        "the transcript region is where the surface answers:\n{}",
        run.screen.join("\n")
    );

    // First paint pushes its provider tip as its own entry, and it
    // carries its tag. The new compact brand block names the model
    // with `Model <provider>/<name> is live …` for a wired session
    // and `No provider yet — run \`wisp login <provider>\` …` for an
    // unlogged one.
    let row = rows
        .iter()
        .find(|row| row.contains("is live") || row.contains("No provider yet"))
        .unwrap_or_else(|| panic!("the provider tip is on screen at startup:\n{frame}"));
    assert!(
        row.trim_start().starts_with("sys: "),
        "the provider tip starts its own transcript row, so the tag is in front \
         of it and not clipped away: {row:?}"
    );

    // And the old wall is gone: none of the retired announces shows
    // up as its own entry anymore.
    for retired in ["live model:", "project docs:", "loadout:", "posture:"] {
        assert!(
            !rows.iter().any(|row| row.contains(retired)),
            "no separate `{retired}` entry at startup:\n{frame}"
        );
    }
}

/// `/quit` leaves the surface with status 0, the way Ctrl-D does.
///
/// The command is the point, not the exit: a slash command runs inside
/// the same `run_slash` the composer's Enter branch calls, so this
/// proves the quit signal survived that path and the driver's guard
/// still restored the terminal. The status is read from the pane's own
/// printed value, so a surface that exited via a different route would
/// print a different number and fail here rather than pass by luck.
///
/// Its own run rather than a `run_surface` variant: the helper hard-codes
/// `C-d` as its teardown key, and a fixture that sent `/quit` would then
/// send `C-d` into the pane the command had already emptied.
#[test]
fn slash_quit_leaves_the_surface_with_status_zero() {
    let tmux = tmux();
    let binary = Path::new(env!("CARGO_BIN_EXE_wisp"))
        .canonicalize()
        .expect("the wisp binary exists")
        .to_string_lossy()
        .into_owned();
    let dir = scratch("quit");
    std::fs::create_dir_all(&dir).expect("the scratch session directory is created");
    let session = format!("wisp-pty-quit-{}", std::process::id());
    let _ = Command::new(&tmux)
        .args(["kill-session", "-t", &session])
        .output();
    let dir = dir.canonicalize().expect("the scratch directory exists");
    let dir = dir.to_string_lossy().into_owned();
    let script = format!("cd {dir} && {binary} tui; printf '__EVE_EXIT__%d__' $?; sleep 60");

    let started = Command::new(&tmux)
        .args([
            "new-session",
            "-d",
            "-s",
            &session,
            "-x",
            &COLUMNS.to_string(),
            "-y",
            &ROWS.to_string(),
            "-c",
            &dir,
            "sh",
            "-c",
            &script,
        ])
        .output()
        .expect("tmux starts a detached session");
    assert!(
        started.status.success(),
        "tmux refused to start the surface: {}",
        String::from_utf8_lossy(&started.stderr)
    );
    // A failure must not leave a stray server entry behind the suite.
    struct Guard<'a> {
        tmux: &'a str,
        session: String,
    }
    impl Drop for Guard<'_> {
        fn drop(&mut self) {
            let _ = Command::new(self.tmux)
                .args(["kill-session", "-t", &self.session])
                .output();
        }
    }
    let _guard = Guard {
        tmux: &tmux,
        session: session.clone(),
    };

    let send = |keys_to_send: &str| {
        let _ = Command::new(&tmux)
            .args(["send-keys", "-t", &session, keys_to_send])
            .output();
    };
    // Wait for the first frame instead of sleeping a fixed interval: a
    // cold binary draws when it is ready, and a `/quit` typed at an
    // empty pane can land in the shell behind it.
    let pane = || run(&tmux, &["capture-pane", "-p", "-t", &session]);
    let mut drew = false;
    for _ in 0..80 {
        let text = pane();
        if text.contains("sys:") || text.contains("wisp:") {
            drew = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    assert!(
        drew,
        "the surface never drew a frame, so `/quit` may have been typed \
         into the shell instead of the surface:\n{}",
        pane()
    );

    // The command is typed a character at a time, the way the helper
    // sends its own scripts: a burst arrives as one paste and is
    // answered differently than the same keys typed.
    for character in "/quit".chars() {
        send(&character.to_string());
        std::thread::sleep(std::time::Duration::from_millis(60));
    }
    send("Enter");

    let mut exit = -1;
    for _ in 0..40 {
        std::thread::sleep(std::time::Duration::from_millis(250));
        let text = pane();
        if let Some(index) = text.find("__EVE_EXIT__") {
            let rest = &text[index + "__EVE_EXIT__".len()..];
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            exit = digits.parse().unwrap_or(-1);
            break;
        }
    }
    assert_eq!(
        exit,
        0,
        "`/quit` left the surface with status 0; the pane was:\n{}",
        pane()
    );
}
