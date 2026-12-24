//! The pty smoke gate: the real binary, in a real pseudo-terminal.
//!
//! Every other fixture in this workspace reads a pipe or a string.
//! That is deliberate for most things and wrong for this: only a
//! terminal proves the prompt loop prompts, answers, and leaves
//! cleanly when its stdin is a pty in canonical mode rather than a
//! pipe — line discipline, echo, and Ctrl-D-as-EOF all live in the
//! terminal, not in the process.
//!
//! So this drives the shipped binary under `tmux`, which is a terminal
//! emulator rather than a mock, types a prompt, and reads the pane back.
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
use std::time::{Duration, Instant};

/// The frame size every check here is made at. Fixed, because a golden
/// at a fixed size is reviewable and a test at "whatever the terminal
/// happens to be" is not.
const COLUMNS: u16 = 80;
const ROWS: u16 = 24;

/// How long a wait for evidence may take before the harness gives up
/// and reports what it saw.
const EVIDENCE_TIMEOUT: Duration = Duration::from_secs(20);

/// How long the teardown waits for the surface to print its own exit
/// status.
const EXIT_TIMEOUT: Duration = Duration::from_secs(30);

/// The key a masked-prompt case types. It is a canary, not a
/// credential: the case asserts that this text never reaches the
/// screen, and a real key would have no business being typed here.
const CANARY_KEY: &str = "CANARY-KEY-4F2C-NOT-A-CREDENTIAL";

/// One pty case at a time.
///
/// Every case here drives a real terminal emulator and a real process,
/// and the harness runs the cases in parallel threads. On a shared host
/// that contention is what made the group flaky: a case still waiting
/// for its own frame was competing with five other terminals for the
/// machine, and a late frame read as a missing one. The cases are
/// independent of each other, so running them one at a time costs wall
/// time and buys determinism.
static PTY_SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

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

/// The first `stty` on PATH, as an absolute path.
///
/// The shims below need the real thing by name: they put a `stty` of
/// their own in front of the PATH for the pane, and a shim that
/// called `stty` would call itself.
///
/// The path is deliberately *not* canonicalized. On this platform
/// `stty` is a symlink to the coreutils multicall, and resolving it
/// would hand the shim a `coreutils` that no longer knows it was
/// asked to be `stty` — a shim that fails every call leaves the
/// surface on its non-interactive path, which is a very different
/// surface than the one under test.
fn real_stty() -> String {
    for dir in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
        let candidate = dir.join("stty");
        if candidate.is_file() {
            return candidate.to_string_lossy().into_owned();
        }
    }
    panic!(
        "stty not found in PATH. The interactive surface puts the terminal in raw \
         mode through stty, and the pty gate cannot drive a terminal it cannot \
         configure."
    );
}

/// The pane and whatever tmux said about it. A capture of a session
/// that is not there is an empty string, not an error, so the stderr
/// is the only thing that says why the pane was empty.
fn run_pane(tmux: &str, session: &str) -> (String, String) {
    let output = Command::new(tmux)
        .args(["capture-pane", "-p", "-t", session])
        .output()
        .unwrap_or_else(|error| panic!("tmux capture-pane failed to start: {error}"));
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// A piece of text the pane has to carry.
///
/// The count matters: a recalled line looks exactly like the line
/// that was submitted, so the recall is only visible as a second copy
/// of it on the screen.
#[derive(Clone, Copy)]
struct Evidence {
    text: &'static str,
    count: usize,
}

impl Evidence {
    fn once(text: &'static str) -> Self {
        Self { text, count: 1 }
    }

    fn times(text: &'static str, count: usize) -> Self {
        Self { text, count }
    }
}

fn has_evidence(pane: &str, evidence: &[Evidence]) -> bool {
    evidence
        .iter()
        .all(|want| pane.matches(want.text).count() >= want.count)
}

/// One step of the scripted interaction.
///
/// The script is evidence-driven: a step waits for what the next one
/// reacts to, rather than for a fixed interval. An interval is a
/// guess about the surface's speed, and the guess is what made this
/// group flaky.
enum Step<'a> {
    /// Press one key.
    Press(&'static str),
    /// Resize the live terminal, including when a picker owns input.
    Resize(u16, u16),
    /// Type text, one character at a time. A burst arrives as one
    /// paste and is answered differently than the same keys typed.
    Type(&'a str),
    /// Wait for the pane to show this text.
    Wait(&'static str),
    /// Wait for the activity label to clear before sending another key.
    WaitGone(&'static str),
    /// Assert the project file while the terminal is waiting for input.
    File(&'a Path, &'static str),
    /// Wait this many seconds. Only for stepping into a window the
    /// harness has widened on purpose.
    Sleep(f64),
}

/// What happens to the surface once the frame has been captured.
enum Teardown {
    /// Send Ctrl-D and read the loop's own exit status.
    Leave,
    /// Kill the session. The frame being asserted is the last one,
    /// and a teardown key would erase it.
    Keep,
    /// Leave the loop on its own and read the exit status it printed.
    Wait,
}

/// One pty case: what to do, and what to look for.
struct Case<'a> {
    /// The steps of the interaction.
    script: &'a [Step<'a>],
    /// Extra environment for the pane.
    env: &'a [(&'a str, String)],
    /// What to do with the surface after the capture.
    teardown: Teardown,
    /// The evidence the final capture waits for.
    wait_for: &'a [Evidence],
}

/// One pty run: the captured frame, and what the harness learned
/// while getting it.
struct Run {
    /// The frame, as the operator saw it.
    screen: Vec<String>,
    /// The loop's own exit status, when the teardown waited for it.
    exit: i32,
    /// How long the capture waited for the evidence, in seconds, and
    /// whether the pane was empty when it gave up. An empty pane is a
    /// session that ended, not a surface that said nothing, and the
    /// two want different fixes.
    waited: f64,
    pane_empty: bool,
    /// What tmux said about the pane.
    pane_error: String,
}

/// Wait until the pane carries every piece of evidence, bounded.
///
/// Returns the last pane, how long the wait took, whether the pane
/// was empty, and whatever tmux said about it. A session that is
/// gone ends the wait early: there is nothing left to wait for, and
/// the twenty seconds of waiting for it are only a slower way to
/// report the same dead pane.
fn wait_for_evidence(
    tmux: &str,
    session: &str,
    evidence: &[Evidence],
    timeout: Duration,
) -> (String, f64, bool, String) {
    let started = Instant::now();
    let deadline = started + timeout;
    loop {
        let (text, error) = run_pane(tmux, session);
        if has_evidence(&text, evidence) || !error.is_empty() || Instant::now() >= deadline {
            let empty = text.is_empty();
            return (text, started.elapsed().as_secs_f64(), empty, error);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Wait for the surface to print its own exit status into the pane.
fn wait_for_exit(tmux: &str, session: &str) -> i32 {
    let deadline = Instant::now() + EXIT_TIMEOUT;
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(250));
        let (text, _) = run_pane(tmux, session);
        if let Some(index) = text.find("__WISP_EXIT__") {
            let rest = &text[index + "__WISP_EXIT__".len()..];
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            return digits.parse().unwrap_or(-1);
        }
    }
    -1
}

fn run_surface(name: &str, dir: &Path, binary: &str, case: Case<'_>) -> Run {
    run_surface_command(name, dir, binary, "chat", "wisp>", case)
}

fn run_surface_command(
    name: &str,
    dir: &Path,
    binary: &str,
    surface: &str,
    ready: &str,
    case: Case<'_>,
) -> Run {
    run_sized_surface(name, dir, binary, surface, ready, (COLUMNS, ROWS), case)
}

fn run_sized_surface(
    name: &str,
    dir: &Path,
    binary: &str,
    surface: &str,
    ready: &str,
    size: (u16, u16),
    case: Case<'_>,
) -> Run {
    let tmux = tmux();
    let _serial = PTY_SERIAL.lock().unwrap_or_else(|error| error.into_inner());
    let session = format!("wisp-pty-{name}-{}", std::process::id());
    let _ = Command::new(&tmux)
        .args(["kill-session", "-t", &session])
        .output();
    // A failure must not leave a stray session behind the suite: a
    // pane that outlives its case keeps a terminal, a surface, and a
    // shell alive for the rest of the run.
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

    // Point the credential store (and with it the catalog cache and
    // the per-project last-model memory, which live in the same
    // directory) at scratch. Without this the surface resolves them
    // against the operator's real `~/.config/wisp`, so every case here
    // wrote a `last-model--<scratch>...json` file into the developer's
    // home: 1,500 of them accumulated in this repo's checkout alone,
    // one per run, and nothing ever prunes them.
    let mut environment =
        format!("WISP_HISTORY_FILE={dir}/history.txt WISP_CREDENTIALS_FILE={dir}/credentials.env");
    for (key, value) in case.env {
        environment.push_str(&format!(" {key}={value}"));
    }
    // The trailing `sleep` in the pane script is the session's
    // lifetime, and it has to outlast every wait this harness makes:
    // a session that ends first takes its pane with it, and a capture
    // of a gone pane is an empty string rather than an error.
    // The browser is now the bare terminal opener. TUI fixtures name the
    // terminal surface explicitly so these renderer tests keep exercising
    // the same contract without depending on the default opener.
    let surface = if surface.is_empty() { "tui" } else { surface };
    let script = if surface == "tui" {
        format!(
            "cd {dir} || exit; saved_mode=$(stty -g); export saved_mode; \
             {environment} {binary} {surface}; status=$?; \
             [ \"$(stty -g)\" = \"$saved_mode\" ] || status=99; \
             printf '__WISP_EXIT__%d__' \"$status\"; sleep 300"
        )
    } else {
        format!("cd {dir} && {environment} {binary} chat; printf '__WISP_EXIT__%d__' $?; sleep 300")
    };

    let started = Command::new(&tmux)
        .args([
            "new-session",
            "-d",
            "-s",
            &session,
            "-x",
            &size.0.to_string(),
            "-y",
            &size.1.to_string(),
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

    // Wait for the prompt instead of sleeping a fixed interval: the
    // surface is ready when it prompts, and a key typed at an empty
    // pane lands in the shell behind it.
    let mut prompted = false;
    for _ in 0..80 {
        if run_pane(&tmux, &session).0.contains(ready) {
            prompted = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    assert!(
        prompted,
        "the loop never prompted, so the keys may have been typed into the \
         shell instead of the loop:\n{}",
        run_pane(&tmux, &session).0
    );

    for step in case.script {
        match *step {
            Step::Press(key) => send(key),
            Step::Resize(width, height) => {
                assert!(Command::new(&tmux)
                    .args([
                        "resize-window",
                        "-t",
                        &session,
                        "-x",
                        &width.to_string(),
                        "-y",
                        &height.to_string()
                    ])
                    .status()
                    .unwrap()
                    .success());
            }
            Step::Type(text) => {
                for character in text.chars() {
                    send(&character.to_string());
                    std::thread::sleep(Duration::from_millis(60));
                }
            }
            Step::Wait(shows) => {
                let (text, waited, empty, error) =
                    wait_for_evidence(&tmux, &session, &[Evidence::once(shows)], EVIDENCE_TIMEOUT);
                assert!(
                    !empty && has_evidence(&text, &[Evidence::once(shows)]),
                    "the pane never showed {shows:?} \
                     (waited {waited:.1}s, pane empty: {empty}, tmux said: {error:?}):\n{text}"
                );
            }
            Step::WaitGone(label) => {
                let deadline = Instant::now() + EVIDENCE_TIMEOUT;
                loop {
                    let (pane, error) = run_pane(&tmux, &session);
                    assert!(!pane.is_empty() && error.is_empty(), "{error}");
                    if !pane.contains(label) {
                        break;
                    }
                    assert!(
                        Instant::now() < deadline,
                        "{label:?} still visible:\n{pane}"
                    );
                    std::thread::sleep(Duration::from_millis(25));
                }
            }
            Step::File(path, expected) => {
                let deadline = Instant::now() + EVIDENCE_TIMEOUT;
                loop {
                    let data = std::fs::read_to_string(path);
                    if data.as_deref().is_ok_and(|text| text == expected) {
                        break;
                    }
                    assert!(
                        Instant::now() < deadline,
                        "{path:?}: {data:?}\n{}",
                        run_pane(&tmux, &session).0
                    );
                    std::thread::sleep(Duration::from_millis(25));
                }
            }
            Step::Sleep(seconds) => std::thread::sleep(Duration::from_secs_f64(seconds)),
        }
    }

    // Let the last frame land before looking at it. This is deliberately
    // before the teardown: a pane captured after the surface has left
    // shows the shell that replaced it, which is how a fixture ends up
    // asserting about the wrong thing entirely.
    let (text, waited, pane_empty, pane_error) =
        wait_for_evidence(&tmux, &session, case.wait_for, EVIDENCE_TIMEOUT);
    let screen: Vec<String> = text.lines().map(str::to_string).collect();

    let exit = match case.teardown {
        Teardown::Keep => -1,
        Teardown::Leave => {
            send("C-d");
            wait_for_exit(&tmux, &session)
        }
        Teardown::Wait => wait_for_exit(&tmux, &session),
    };
    // The session goes either way: the pane belongs to the harness,
    // and a stray session outlives the case that made it. The guard
    // sees to it even when an assertion unwinds past this point.
    let _ = Command::new(&tmux)
        .args(["kill-session", "-t", &session])
        .output();

    Run {
        screen,
        exit,
        waited,
        pane_empty,
        pane_error,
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

/// Write a `stty` shim and return the directory it lives in.
///
/// The shim is what the pane finds as `stty`: the surface configures
/// the terminal through it, so a shim can widen the window the
/// surface is vulnerable in, or make one of its calls fail.
fn write_shim(dir: &Path, script: &str) -> PathBuf {
    let shim = dir.join("shim");
    std::fs::create_dir_all(&shim).expect("the shim directory is created");
    let path = shim.join("stty");
    std::fs::write(&path, script).expect("the stty shim is written");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
            .expect("the stty shim is executable");
    }
    shim
}

/// A `stty` that lingers after every mode change.
///
/// The surface puts the terminal in raw mode for the line it is
/// reading and restores the operator's own settings when the line is
/// done. A `/login` line is followed by a second read — the masked key
/// prompt — and the surface has to stay in raw mode across the two.
/// If it does not, the terminal is briefly back in canonical mode,
/// and a Ctrl-C that lands in that gap is not a cancel: the tty turns
/// it into a SIGINT for the whole foreground process group.
///
/// The gap is a couple of milliseconds wide, which is not something a
/// test can aim at. This shim makes it wide: it runs the real `stty`
/// first and *then* lingers, so the surface sits in the operator's
/// settings for a whole second after every mode change. A Ctrl-C
/// stepped into that window lands in it on purpose.
fn stty_shim(dir: &Path) -> PathBuf {
    let real = real_stty();
    let script = [
        "#!/bin/sh",
        "case \"$1\" in",
        "  -g|size) exec {real} \"$@\" ;;",
        "esac",
        "{real} \"$@\" || exit $?",
        "sleep 1",
        "",
    ]
    .iter()
    .map(|line| line.replace("{real}", &real))
    .collect::<Vec<_>>()
    .join("\n");
    write_shim(dir, &script)
}

/// A `stty` that refuses the second raw-mode request.
///
/// The surface asks for raw mode once per edited line. The masked key
/// read used to ask for it a second time, and when that second
/// request failed it fell back to reading the key with a plain line
/// read — in the operator's own terminal mode, where the tty echoes
/// what is typed. A key that reaches the screen in cleartext is a
/// credential in the scrollback.
///
/// This shim counts its raw-mode requests and refuses the second one,
/// so the case can watch what the surface does with a terminal it
/// cannot put into raw mode.
fn stty_shim_refusing_second_raw(dir: &Path) -> PathBuf {
    let real = real_stty();
    let counter = dir.join("raw-count");
    let script = [
        "#!/bin/sh",
        "case \"$1\" in",
        "  -g|size) exec {real} \"$@\" ;;",
        "  raw)",
        "    count=$(cat \"{counter}\" 2>/dev/null || echo 0)",
        "    count=$((count + 1))",
        "    echo \"$count\" > \"{counter}\"",
        "    if [ \"$count\" -eq 2 ]; then exit 1; fi",
        "    ;;",
        "esac",
        "{real} \"$@\" || exit $?",
        "",
    ]
    .iter()
    .map(|line| {
        line.replace("{real}", &real)
            .replace("{counter}", &counter.to_string_lossy())
    })
    .collect::<Vec<_>>()
    .join("\n");
    write_shim(dir, &script)
}

/// The prompt loop answers on a real terminal and leaves cleanly
/// on Ctrl-D.
///
/// The teardown is the point: this is the only place the loop's EOF
/// path runs against a real terminal, and a loop that exits with a
/// torn journal takes the operator's next session with it. The exit
/// status is read out of the pane the process printed it to, so it
/// is the process's own status and not the harness's.
#[test]
fn the_prompt_loop_answers_on_a_real_terminal_and_leaves_cleanly() {
    let run = run_surface(
        "open",
        &scratch("open"),
        env!("CARGO_BIN_EXE_wisp"),
        Case {
            script: &[
                Step::Type("!printf hello"),
                Step::Wait("wisp> !printf hello"),
                Step::Press("Enter"),
            ],
            env: &[],
            teardown: Teardown::Leave,
            wait_for: &[Evidence::once("[exit 0]")],
        },
    );
    assert_eq!(
        run.exit,
        0,
        "Ctrl-D leaves the loop with status 0; the pane was:\n{}",
        run.screen.join("\n")
    );
    let pane = run.screen.join("\n");
    assert!(
        pane.contains("wisp>"),
        "the loop printed its prompt on a real terminal:\n{pane}"
    );
    assert!(
        pane.contains("[exit 0]"),
        "and the submitted line settled to a printed result:\n{pane}"
    );
}

/// `/quit` leaves the loop with status 0, the way Ctrl-D does.
///
/// The command is the point, not the exit: a slash line runs inside
/// the same `run_slash` the loop calls for every `/` line, so this
/// proves the quit signal survived that path. The status is read
/// from the pane's own printed value, so a loop that exited via a
/// different route would print a different number and fail here
/// rather than pass by luck.
#[test]
fn slash_quit_leaves_the_loop_with_status_zero() {
    let run = run_surface(
        "quit",
        &scratch("quit"),
        env!("CARGO_BIN_EXE_wisp"),
        Case {
            script: &[
                Step::Type("/quit"),
                Step::Wait("wisp> /quit"),
                Step::Press("Enter"),
            ],
            env: &[],
            teardown: Teardown::Wait,
            wait_for: &[Evidence::once("__WISP_EXIT__")],
        },
    );
    assert_eq!(
        run.exit,
        0,
        "`/quit` left the loop with status 0; the pane was:\n{}",
        run.screen.join("\n")
    );
}

/// Tab on a real terminal extends a partial slash command to the
/// shared prefix, on the prompt line itself.
///
/// `/mod` has two candidates (`model`, `models`), so what one Tab
/// proves is the common-prefix rule: the line becomes `/model`,
/// not a submission and not a guess. Only a pty can prove this —
/// in canonical mode the Tab byte would sit in the line buffer
/// until Enter, and over a pipe there is no Tab at all. The pane
/// is captured with the completed line still on the prompt
/// (`Teardown::Keep`), because the helper's Ctrl-D teardown would
/// be correct editor behavior (ignored on a non-empty line) and
/// still erase the frame being asserted.
#[test]
fn tab_completes_a_partial_slash_command_on_a_real_terminal() {
    let run = run_surface(
        "tab",
        &scratch("tab"),
        env!("CARGO_BIN_EXE_wisp"),
        Case {
            script: &[
                Step::Type("/mod"),
                Step::Wait("wisp> /mod"),
                Step::Press("Tab"),
            ],
            env: &[],
            teardown: Teardown::Keep,
            wait_for: &[Evidence::once("wisp> /model")],
        },
    );
    let pane = run.screen.join("\n");
    assert!(
        pane.contains("wisp> /model"),
        "Tab extended /mod to the shared /model prefix on the prompt line:\n{pane}"
    );
    assert!(
        pane.contains("Tab/Enter picks"),
        "the startup hint names how a suggestion is taken, or completion stays invisible:\n{pane}"
    );
}

/// Typing a partial slash command — no Tab — already shows the
/// matching options under the prompt on a real terminal.
///
/// The prompt line itself only ever holds `/mo` here, so seeing
/// `/model` on its own line proves the auto-shown list rendered.
#[test]
fn typing_a_slash_command_shows_options_without_tab() {
    let run = run_surface(
        "opts",
        &scratch("opts"),
        env!("CARGO_BIN_EXE_wisp"),
        Case {
            script: &[Step::Type("/mo")],
            env: &[],
            teardown: Teardown::Keep,
            wait_for: &[Evidence::once("┌")],
        },
    );
    let pane = run.screen.join("\n");
    assert!(
        run.screen
            .iter()
            .any(|line| line.contains("┌") && line.contains("commands")),
        "the menu is a titled block:\n{pane}"
    );
    assert!(
        run.screen
            .iter()
            .any(|line| line.contains('│') && line.contains("/model")),
        "the candidates are inside the block:\n{pane}"
    );
}

/// A secret-shaped file is never offered by the mention picker.
///
/// The first cut of the picker listed every directory entry, so it
/// recommended `.env` and `id_rsa` — names the resolver refuses on
/// submit, because mention content ships to the provider with no
/// approval prompt. A picker that recommends a file the resolver then
/// rejects is worse than no picker.
#[test]
fn the_mention_picker_never_offers_a_secret_shaped_file() {
    let dir = scratch("mention-secret");
    std::fs::create_dir_all(&dir).expect("scratch directory");
    std::fs::write(dir.join(".env"), "KEY=secret\n").expect("scratch .env");
    std::fs::write(dir.join("id_rsa"), "PRIVATE\n").expect("scratch key");
    std::fs::write(dir.join("README.md"), "ok\n").expect("scratch file");
    let run = run_surface(
        "mention-secret",
        &dir,
        env!("CARGO_BIN_EXE_wisp"),
        Case {
            script: &[Step::Type("@")],
            env: &[],
            teardown: Teardown::Keep,
            wait_for: &[Evidence::once("┌ files ·")],
        },
    );
    let pane = run.screen.join("\n");
    assert!(
        run.screen
            .iter()
            .any(|line| line.contains('│') && line.contains("@README.md")),
        "the ordinary file is offered:\n{pane}"
    );
    for refused in ["@.env", "@id_rsa"] {
        assert!(
            !run.screen.iter().any(|line| line.contains(refused)),
            "{refused} is refused on submit and must not be offered:\n{pane}"
        );
    }
}

/// Typing `@` opens a picker over the project's files, and Enter
/// takes the pick.
///
/// The mention *resolved* — the resolver strips the `@` and inlines
/// the file — but there was no picker: the completer kept the `@`
/// attached, so `@src/ma` looked for a directory named `@src` and
/// found nothing. Typing `@` and a file name offered no candidates
/// at all.
#[test]
fn typing_a_mention_offers_the_projects_files() {
    let dir = scratch("mention");
    std::fs::create_dir_all(dir.join("src")).expect("scratch src directory");
    std::fs::write(dir.join("src/main.rs"), "fn main() {}\n").expect("scratch file");
    let run = run_surface(
        "mention",
        &dir,
        env!("CARGO_BIN_EXE_wisp"),
        Case {
            script: &[Step::Type("@src/ma")],
            env: &[],
            teardown: Teardown::Keep,
            wait_for: &[Evidence::once("┌ files ·")],
        },
    );
    let pane = run.screen.join("\n");
    assert!(
        run.screen.iter().any(|line| line.contains("┌ files ·")),
        "the mention picker is titled:\n{pane}"
    );
    assert!(
        run.screen
            .iter()
            .any(|line| line.contains('│') && line.contains("@src/main.rs")),
        "the project's file is offered:\n{pane}"
    );
}

/// A mention completion over many files asks Git's ignore rules once.
///
/// The picker used to call `git check-ignore` once per candidate, so a
/// single keystroke in a large directory spawned dozens of Git
/// processes. The deterministic regression pins the batch: a 44x16
/// pane over a repository with 80 visible files opens the picker after
/// one `check-ignore` invocation.
#[test]
#[cfg(all(unix, feature = "tui"))]
fn narrow_mention_picker_batches_git_ignore_checks_into_one_git_call() {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch("mention-batch");
    std::fs::create_dir_all(&dir).expect("scratch dir");
    assert!(Command::new("git")
        .args(["init", "-q"])
        .current_dir(&dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .status()
        .unwrap()
        .success());
    std::fs::write(dir.join(".gitignore"), "*.log\n").expect("gitignore");
    for index in 0..80 {
        std::fs::write(dir.join(format!("app-{index:03}.txt")), "ready\n").expect("file");
    }
    std::fs::write(dir.join("ignored.log"), "ignored\n").expect("ignored file");
    let real_git = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|dir| dir.join("git"))
        .find(|candidate| candidate.is_file())
        .expect("git is on PATH")
        .to_string_lossy()
        .into_owned();
    let wrapper_dir = dir.join("wrapper");
    std::fs::create_dir_all(&wrapper_dir).expect("wrapper dir");
    let log = dir.join("git-calls.log");
    let wrapper = wrapper_dir.join("git");
    let script = format!(
        "#!/bin/sh\ncase \" $* \" in\n  *' check-ignore '*) printf '%s\\n' \"$*\" >> '{}' ;;\nesac\nexec '{}' \"$@\"\n",
        log.display(),
        real_git
    );
    std::fs::write(&wrapper, script).expect("wrapper script");
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700)).expect("chmod");
    let path_var = format!(
        "{}:{}",
        wrapper_dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let run = run_sized_surface(
        "mention-batch",
        &dir,
        env!("CARGO_BIN_EXE_wisp"),
        "",
        "Enter to send",
        (44, 16),
        Case {
            script: &[Step::Type("@")],
            env: &[
                ("WISP_GIT_BINARY", wrapper.display().to_string()),
                ("PATH", path_var),
            ],
            teardown: Teardown::Keep,
            wait_for: &[Evidence::once("@app-000.txt")],
        },
    );
    let pane = run.screen.join("\n");
    assert!(
        run.screen
            .iter()
            .any(|line| line.contains('│') && line.contains("@app-000.txt")),
        "the mention picker lists the project files:\n{pane}"
    );
    assert!(
        !run.screen
            .iter()
            .any(|line| line.contains("@ignored.log") || line.contains("ignored.log")),
        "a file ignored by Git is not offered in the 44x16 picker:\n{pane}"
    );
    let calls = std::fs::read_to_string(&log).unwrap_or_default();
    let check_ignores = calls
        .lines()
        .filter(|line| line.contains("check-ignore"))
        .count();
    assert_eq!(
        check_ignores, 1,
        "one picker refresh batches every candidate into one git check-ignore call: {calls:?}"
    );
}

/// The word motions work on a real terminal.
///
/// The editor had no word-wise movement at all: Ctrl-Right arrived,
/// was consumed, and did nothing, and a long argument cost one
/// keypress per character. These are the bindings an operator's
/// fingers reach for before they read any listing, so they have to
/// work on the terminal and not only in a unit test.
///
/// The editor repaints the prompt line in place, so the pane shows
/// the *current* buffer and nothing else: the marker character is
/// typed last, and its position in the line is what says where the
/// caret was.
#[test]
fn the_word_motions_work_on_a_real_terminal() {
    let run = run_surface(
        "wordmove",
        &scratch("wordmove"),
        env!("CARGO_BIN_EXE_wisp"),
        Case {
            script: &[
                Step::Type("alpha beta gamma"),
                // Alt-B: the caret moves back one word, to the start of
                // "gamma".
                Step::Press("M-b"),
                Step::Type("X"),
            ],
            env: &[],
            teardown: Teardown::Keep,
            wait_for: &[Evidence::once("wisp> alpha beta Xgamma")],
        },
    );
    let pane = run.screen.join("\n");
    assert!(
        pane.contains("wisp> alpha beta Xgamma"),
        "Alt-B moved the caret back one word:\n{pane}"
    );
}

/// The word kills work on a real terminal.
///
/// `Ctrl-W` on a line whose last word is "gamma" leaves the word and
/// the space before it, and the caret where the word was — so a
/// marker typed next lands exactly there.
#[test]
fn the_word_kills_work_on_a_real_terminal() {
    let run = run_surface(
        "wordkill",
        &scratch("wordkill"),
        env!("CARGO_BIN_EXE_wisp"),
        Case {
            script: &[
                Step::Type("alpha beta gamma"),
                Step::Press("C-w"),
                Step::Type("X"),
            ],
            env: &[],
            teardown: Teardown::Keep,
            wait_for: &[Evidence::once("wisp> alpha beta X")],
        },
    );
    let pane = run.screen.join("\n");
    assert!(
        pane.contains("wisp> alpha beta X"),
        "Ctrl-W killed the word before the caret:\n{pane}"
    );
}

/// A slash command's argument choices show under the prompt
/// without Tab, on a real terminal.
///
/// Every argument source used to report "not a menu", so the only list
/// `/` ever painted was the command names. A bare `/policy` left the
/// operator to remember whether the rules were allow/ask/deny, and the
/// choice was only discoverable by pressing Tab. The menu is exactly
/// the surface that does not require remembering, so an argument that
/// names a finite set paints one — with a title that names the set
/// rather than the misleading "commands".
#[test]
fn typing_a_command_argument_shows_its_choices() {
    let run = run_surface(
        "argopts",
        &scratch("argopts"),
        env!("CARGO_BIN_EXE_wisp"),
        Case {
            script: &[Step::Type("/policy ")],
            env: &[],
            teardown: Teardown::Keep,
            wait_for: &[Evidence::once("┌ policies ·")],
        },
    );
    let pane = run.screen.join("\n");
    assert!(
        run.screen.iter().any(|line| line.contains("┌ policies ·")),
        "the argument menu titles its own list:\n{pane}"
    );
    for choice in ["allow", "ask", "deny"] {
        assert!(
            run.screen
                .iter()
                .any(|line| line.contains('│') && line.contains(choice)),
            "the choices are inside the block, missing {choice}:\n{pane}"
        );
    }
    // The footer says what the list is, not just what the names are.
    assert!(
        pane.contains("approval policy"),
        "the footer describes the choice:\n{pane}"
    );
}

/// The fullscreen menu still lists the commands with a `commands`
/// title, so the new argument menus did not take over the command list.
#[test]
fn the_command_menu_still_titles_itself_commands() {
    let run = run_surface(
        "cmdopts",
        &scratch("cmdopts"),
        env!("CARGO_BIN_EXE_wisp"),
        Case {
            script: &[Step::Type("/po")],
            env: &[],
            teardown: Teardown::Keep,
            wait_for: &[Evidence::once("┌ commands ·")],
        },
    );
    let pane = run.screen.join("\n");
    assert!(
        run.screen
            .iter()
            .any(|line| line.contains("┌ commands ·") && line.contains("of")),
        "the command menu keeps its own title:\n{pane}"
    );
    assert!(
        !pane.contains("┌ policies ·"),
        "a partial command name is not an argument menu:\n{pane}"
    );
}

/// First paint on a real terminal is the styled startup board,
/// and a slash-command answer renders as a `▌` pretty board —
/// the visibility layer pipes never see.
#[test]
fn startup_board_and_pretty_boards_render_on_a_real_terminal() {
    let run = run_surface(
        "board",
        &scratch("board"),
        env!("CARGO_BIN_EXE_wisp"),
        Case {
            script: &[
                Step::Type("/status"),
                Step::Wait("wisp> /status"),
                Step::Press("Enter"),
            ],
            env: &[],
            teardown: Teardown::Keep,
            wait_for: &[Evidence::once("▌ posture:")],
        },
    );
    let pane = run.screen.join("\n");
    assert!(
        pane.contains('╭') && pane.contains("wisp 0.1.0"),
        "the startup board renders at first paint:\n{pane}"
    );
    // The board files its facts, and the standing notice is one of
    // them: a surface that describes Wisp's own authority says so.
    assert!(
        pane.contains("model") && pane.contains("not a sandbox"),
        "the startup board carries the facts:\n{pane}"
    );
    assert!(
        pane.contains("▌ posture:"),
        "the /status answer renders as a pretty board:\n{pane}"
    );
}

/// In-chat `/login` prompts for a masked key and Ctrl-C aborts
/// it cleanly — the login the startup board points at, available
/// without leaving the session.
///
/// The credential store is pointed at a scratch file: this case
/// aborts the login, so nothing should be written, and a fixture
/// that stores a key in the operator's real store because it
/// misfired is not a fixture worth having.
#[test]
fn in_chat_login_masks_the_key_and_ctrl_c_aborts() {
    let dir = scratch("login");
    let credentials = dir.join("credentials.env");
    let run = run_surface(
        "login",
        &dir,
        env!("CARGO_BIN_EXE_wisp"),
        Case {
            script: &[
                Step::Type("/login minimax"),
                Step::Wait("wisp> /login minimax"),
                Step::Press("Enter"),
                Step::Wait("minimax key:"),
                Step::Press("C-c"),
            ],
            env: &[(
                "WISP_CREDENTIALS_FILE",
                credentials.to_string_lossy().into_owned(),
            )],
            teardown: Teardown::Keep,
            wait_for: &[Evidence::once("login aborted: nothing stored")],
        },
    );
    let pane = run.screen.join("\n");
    // The scripted wait above proves the masked prompt appeared before
    // Ctrl-C; after cancellation, the final screen need only show the
    // settled abort result.
    assert!(
        pane.contains("login aborted: nothing stored"),
        "Ctrl-C aborts the login:\n{pane}"
    );
    assert!(
        !run.pane_empty && run.pane_error.is_empty(),
        "the session survived the abort (waited {:.1}s, tmux said: {:?}):\n{pane}",
        run.waited,
        run.pane_error
    );
    assert!(!credentials.exists(), "an aborted login stores nothing");
}

/// A failed in-chat login fails the run.
///
/// The line surface's `/login` is the one credential operation an
/// operator can start from inside a session, and it ends the process
/// with the same status the argv surface gives it: `wisp login` exits
/// non-zero when nothing was stored, and so does `wisp chat` whose
/// `/login` stored nothing. A run that reported success after a
/// refused key would be a run that lied about the one thing the
/// operator asked for — and the two surfaces would disagree about
/// whether the same operation happened at all.
#[test]
fn a_failed_in_chat_login_fails_the_run() {
    let dir = scratch("login-failed");
    let credentials = dir.join("credentials.env");
    let run = run_surface(
        "login-failed",
        &dir,
        env!("CARGO_BIN_EXE_wisp"),
        Case {
            script: &[
                Step::Type("/login openai"),
                Step::Wait("wisp> /login openai"),
                Step::Press("Enter"),
                Step::Wait("openai key:"),
                // An empty key: the provider needs one, so the
                // operation is refused.
                Step::Press("Enter"),
            ],
            env: &[(
                "WISP_CREDENTIALS_FILE",
                credentials.to_string_lossy().into_owned(),
            )],
            teardown: Teardown::Leave,
            wait_for: &[Evidence::once("empty key: nothing stored")],
        },
    );
    let pane = run.screen.join("\n");
    assert!(
        pane.contains("empty key: nothing stored"),
        "the refused key is reported (waited {:.1}s, pane empty: {}, tmux said: {:?}):\n{pane}",
        run.waited,
        run.pane_empty,
        run.pane_error
    );
    assert!(!credentials.exists(), "a refused key stores nothing");
    assert_ne!(
        run.exit, 0,
        "a login that stored nothing is a failed run, the way `wisp login` \
         is:\n{pane}"
    );
}

/// A Ctrl-C that lands while the surface is between the submitted
/// line and the masked key prompt aborts the login; it does not
/// take the session down.
///
/// This is the transition, not the prompt. The surface reads the
/// `/login` line, and then reads the key behind a mask — two reads,
/// one interaction. If the terminal is back in the operator's own
/// settings between them, a Ctrl-C there is not a cancel: the tty
/// turns the byte into a SIGINT for the foreground process group,
/// and the session goes down with the shell behind it.
///
/// The gap is milliseconds wide, so the pane runs against a `stty`
/// that lingers after every mode change and makes the window a
/// second long. The Ctrl-C is stepped into that window, and the
/// case fails if the session dies: a cancel that takes the
/// operator's session with it is not a cancel.
#[test]
fn a_ctrl_c_in_the_login_transition_aborts_the_login_and_keeps_the_session() {
    let dir = scratch("transition");
    let credentials = dir.join("credentials.env");
    let shim = stty_shim(&dir);
    let run = run_surface(
        "transition",
        &dir,
        env!("CARGO_BIN_EXE_wisp"),
        Case {
            script: &[
                Step::Type("/login minimax"),
                Step::Wait("wisp> /login minimax"),
                Step::Press("Enter"),
                // Into the window the shim opened: the surface is
                // between the two reads, with the terminal back in
                // the operator's settings, for a whole second.
                Step::Sleep(0.3),
                Step::Press("C-c"),
            ],
            env: &[
                ("PATH", format!("{}:$PATH", shim.display())),
                (
                    "WISP_CREDENTIALS_FILE",
                    credentials.to_string_lossy().into_owned(),
                ),
            ],
            teardown: Teardown::Keep,
            wait_for: &[
                Evidence::once("minimax key:"),
                Evidence::once("login aborted: nothing stored"),
            ],
        },
    );
    let pane = run.screen.join("\n");
    assert!(
        !run.pane_empty && run.pane_error.is_empty(),
        "the session survived a Ctrl-C in the login transition \
         (waited {:.1}s, tmux said: {:?}):\n{pane}",
        run.waited,
        run.pane_error
    );
    assert!(
        pane.contains("login aborted: nothing stored"),
        "the Ctrl-C aborted the login instead of signalling the process group:\n{pane}"
    );
    assert!(!credentials.exists(), "an aborted login stores nothing");
}

/// The masked key prompt never puts the key on the screen, even
/// when the surface cannot put the terminal into raw mode for it.
///
/// The surface asks for raw mode once per edited line. The masked
/// key read used to ask for it a second time, and when that second
/// request failed it fell back to reading the key with a plain line
/// read — in the operator's own terminal mode, where the tty echoes
/// what is typed. A key that reaches the screen in cleartext is a
/// credential in the scrollback.
///
/// The pane runs against a `stty` that refuses the second raw-mode
/// request, and the case types a canary: it must not reach the
/// screen.
#[test]
fn the_masked_key_prompt_never_echoes_the_key() {
    let dir = scratch("masked");
    let credentials = dir.join("credentials.env");
    let shim = stty_shim_refusing_second_raw(&dir);
    let run = run_surface(
        "masked",
        &dir,
        env!("CARGO_BIN_EXE_wisp"),
        Case {
            script: &[
                Step::Type("/login minimax"),
                Step::Wait("wisp> /login minimax"),
                Step::Press("Enter"),
                Step::Wait("minimax key:"),
                Step::Type(CANARY_KEY),
                Step::Press("Enter"),
            ],
            env: &[
                ("PATH", format!("{}:$PATH", shim.display())),
                (
                    "WISP_CREDENTIALS_FILE",
                    credentials.to_string_lossy().into_owned(),
                ),
            ],
            teardown: Teardown::Keep,
            wait_for: &[Evidence::once("minimax key:")],
        },
    );
    let pane = run.screen.join("\n");
    assert!(
        !pane.contains(CANARY_KEY),
        "the key was not echoed on the screen (waited {:.1}s, pane empty: {}, \
         tmux said: {:?}):\n{pane}",
        run.waited,
        run.pane_empty,
        run.pane_error
    );
}

/// Up-arrow on a real terminal recalls the last submitted line,
/// and the history that served it is an owner-only bounded file.
///
/// The file half matters as much as the recall half: prompt
/// history is a record of everything the operator asked, so its
/// mode is asserted here, at the surface that creates it, rather
/// than only in the store's unit tests. The run is killed after
/// capture (`Teardown::Keep`) so the recalled line stays on the
/// prompt being asserted; the history file was written at submit
/// time, before the kill.
///
/// The recall is only visible as a *second* copy of the submitted
/// line: the prompt it was submitted on still reads `wisp> !printf
/// hello`, and so does the prompt it was recalled onto.
#[test]
fn up_arrow_recalls_history_and_the_history_file_is_owner_only() {
    let dir = scratch("hist");
    let run = run_surface(
        "hist",
        &dir,
        env!("CARGO_BIN_EXE_wisp"),
        Case {
            script: &[
                Step::Type("!printf hello"),
                Step::Wait("wisp> !printf hello"),
                Step::Press("Enter"),
                Step::Wait("[exit 0]"),
                Step::Press("Up"),
            ],
            env: &[],
            teardown: Teardown::Keep,
            wait_for: &[Evidence::times("wisp> !printf hello", 2)],
        },
    );
    let pane = run.screen.join("\n");
    let last_prompt = run
        .screen
        .iter()
        .rev()
        .find(|line| line.contains("wisp>"))
        .cloned()
        .unwrap_or_default();
    assert!(
        last_prompt.contains("wisp> !printf hello"),
        "up-arrow recalled the submitted line onto the prompt: {last_prompt:?}\n{pane}"
    );

    let history_path = dir.join("history.txt");
    let history =
        std::fs::read_to_string(&history_path).expect("the interactive run wrote its history file");
    assert!(
        history.lines().any(|line| line == "!printf hello"),
        "submitted line persisted to history: {history:?}"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&history_path)
            .expect("history file metadata")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "history file is owner-only");
    }
}

#[cfg(all(unix, feature = "tui"))]
#[test]
fn fullscreen_external_editor_round_trips_through_cooked_mode() {
    use std::os::unix::fs::PermissionsExt;

    let dir = scratch("fullscreen-editor");
    std::fs::create_dir(&dir).unwrap();
    let editor = dir.join("editor.sh");
    std::fs::write(
        &editor,
        r#"#!/bin/sh
[ "$(stty -g)" = "$saved_mode" ] || exit 91
case "$(cat "$1")" in
    base-draft) printf 'EDITOR READY FIRST\n' ;;
    'rewritten first
rewritten second') printf 'EDITOR READY SECOND\n' ;;
    *) exit 92 ;;
esac
IFS= read -r answer || exit 93
case "$answer" in
    a) printf 'rewritten first\nrewritten second\n' >"$1" ;;
    b) printf 'discard this change\n' >"$1"; exit 7 ;;
    *) exit 94 ;;
esac
"#,
    )
    .unwrap();
    std::fs::set_permissions(&editor, std::fs::Permissions::from_mode(0o700)).unwrap();

    let run = run_surface_command(
        "fullscreen-editor",
        &dir,
        env!("CARGO_BIN_EXE_wisp"),
        "tui",
        "Enter to send",
        Case {
            script: &[
                Step::Type("base-draft"),
                Step::Wait("base-draft"),
                Step::Press("C-p"),
                Step::Wait("filter commands"),
                Step::Press("C-g"),
                Step::Press("Escape"),
                Step::Wait("base-draft"),
                Step::Press("C-g"),
                Step::Wait("EDITOR READY FIRST"),
                Step::Press("a"),
                Step::Press("Enter"),
                Step::Wait("rewritten second"),
                Step::Press("C-g"),
                Step::Wait("EDITOR READY SECOND"),
                Step::Press("b"),
                Step::Press("Enter"),
                Step::Wait("editor failed (exit 7)"),
                Step::Wait("rewritten first"),
                Step::Wait("rewritten second"),
                Step::Press("C-_"),
                Step::Wait("base-draft"),
                Step::Press("C-c"),
            ],
            env: &[("VISUAL", editor.display().to_string())],
            teardown: Teardown::Leave,
            wait_for: &[Evidence::once("editor failed (exit 7)")],
        },
    );
    let screen = run.screen.join("\n");
    assert_eq!(run.exit, 0, "{screen}");
    assert!(!screen.contains("discard this change"), "{screen}");

    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(all(unix, feature = "tui"))]
#[test]
fn bare_wisp_asks_again_for_a_changed_shell_command() {
    let installed: Vec<_> = ["WISP_SMOKE_NATIVE_BIN", "WISP_SMOKE_SOURCE_BIN"]
        .into_iter()
        .filter_map(|key| std::env::var(key).ok())
        .collect();
    if installed.is_empty() {
        first_approval_journey(env!("CARGO_BIN_EXE_wisp"));
    } else {
        for binary in installed {
            first_approval_journey(&binary);
        }
    }
}

#[cfg(all(unix, feature = "tui"))]
fn first_approval_journey(binary: &str) {
    let dir = testsupport::scratch::scratch("wisp-pty-first-approval");
    let root = dir.as_path();
    let automatic = root.join("automatic");
    let run = run_surface_command(
        "first-approval",
        root,
        binary,
        "",
        "Enter to send",
        Case {
            script: &[
                Step::Type("!echo ran > automatic"),
                Step::Press("Enter"),
                Step::File(&automatic, "ran\n"),
                Step::Wait("[exit 0]"),
                Step::Type("/policy ask"),
                Step::Press("Enter"),
                Step::Wait("tool approval default: Ask"),
                Step::Type("!touch approved"),
                Step::Press("Enter"),
                Step::Wait("y allow once"),
                Step::Press("y"),
                Step::Type("!touch refused"),
                Step::Press("Enter"),
                Step::Wait("y allow once"),
                Step::Press("n"),
            ],
            env: &[(
                "WISP_CONFIG_FILE",
                root.join("config").display().to_string(),
            )],
            teardown: Teardown::Leave,
            wait_for: &[Evidence::once("DeniedByAsk")],
        },
    );
    let screen = run.screen.join("\n");
    assert!(screen.contains("DeniedByAsk"), "{screen}");
    assert_eq!(run.exit, 1, "{screen}");
    assert!(root.join("approved").is_file(), "{screen}");
    assert!(!root.join("refused").exists(), "{screen}");

    let failed = run_surface_command(
        "shell-check-failed",
        root,
        binary,
        "",
        "Enter to send",
        Case {
            script: &[
                Step::Type("!sh -c 'echo check-output && exit 7'"),
                Step::Press("Enter"),
                Step::Wait("y allow once"),
                Step::Press("y"),
                Step::Wait("[exit 7]"),
            ],
            env: &[(
                "WISP_CONFIG_FILE",
                root.join("config").display().to_string(),
            )],
            teardown: Teardown::Leave,
            wait_for: &[Evidence::once("failed: exit 7")],
        },
    );
    let frame = failed.screen.join("\n");
    assert_eq!(failed.exit, 1, "{frame}");
    assert!(frame.contains("failed: exit 7"), "{frame}");

    let started = root.join("check-started");
    let cancelled = run_surface_command(
        "shell-check-cancelled",
        root,
        binary,
        "",
        "Enter to send",
        Case {
            script: &[
                Step::Type("!echo started > check-started && sleep 30"),
                Step::Press("Enter"),
                Step::Wait("y allow once"),
                Step::Press("y"),
                Step::File(&started, "started\n"),
                Step::Press("Escape"),
                Step::Wait("tool cancelled"),
                Step::Type("!echo check-after-cancel"),
                Step::Press("Enter"),
                Step::Wait("y allow once"),
                Step::Press("y"),
                Step::Wait("[exit 0]"),
            ],
            env: &[(
                "WISP_CONFIG_FILE",
                root.join("config").display().to_string(),
            )],
            teardown: Teardown::Leave,
            wait_for: &[Evidence::once("check-after-cancel")],
        },
    );
    assert_eq!(cancelled.exit, 1, "{:?}", cancelled.screen);

    let journal = frontend::headless::HeadlessRunner::open(
        &root.join(".wisp-chat/segments"),
        corelib::SessionId::new("chat").unwrap(),
        "shell-approval-fixture",
    )
    .unwrap()
    .replay(None)
    .unwrap();
    assert!(journal.events.iter().any(|event| {
        event.kind == "call-settled"
            && event.payload[1] == 2
            && event.payload.ends_with(b"cancelled")
    }));
}

#[cfg(all(unix, feature = "tui"))]
#[test]
fn bare_wisp_file_completion_accepts_a_shorthand_match() {
    let dir = testsupport::scratch::scratch("wisp-pty-file-search");
    let root = dir.as_path();
    std::fs::create_dir(root.join("src")).unwrap();
    std::fs::write(root.join("src/application.rs"), "fixture").unwrap();
    std::fs::write(root.join("src/template.rs"), "another file").unwrap();
    let run = run_surface_command(
        "file-search",
        root,
        env!("CARGO_BIN_EXE_wisp"),
        "",
        "Enter to send",
        Case {
            script: &[
                Step::Type("Review @src/aplrs"),
                Step::Wait("application.rs"),
                Step::Press("Tab"),
                Step::Wait("Review @src/application.rs"),
                Step::Press("Enter"),
                Step::Wait("no model selected"),
            ],
            env: &[(
                "WISP_CONFIG_FILE",
                root.join("config").display().to_string(),
            )],
            teardown: Teardown::Keep,
            wait_for: &[
                Evidence::once("Review @src/application.rs"),
                Evidence::once("no model selected"),
            ],
        },
    );
    let screen = run.screen.join("\n");
    assert!(screen.contains("Review @src/application.rs"), "{screen}");
    assert!(screen.contains("no model selected"), "{screen}");
    assert!(!screen.contains("[exit"), "{screen}");
}

#[cfg(all(unix, feature = "tui"))]
#[test]
fn bare_wisp_model_picker_uses_all_words_and_switches_the_highlighted_row() {
    let dir = testsupport::scratch::scratch("wisp-pty-model-search");
    let root = dir.as_path();
    std::fs::write(
        root.join("catalog-menuaudit.json"),
        br#"{"ids":["audit-alpha","audit-beta","MiniMax-M3-Lightning","MiniMax-M3"]}"#,
    )
    .expect("catalog fixture");
    let run = run_surface_command(
        "model-search",
        root,
        env!("CARGO_BIN_EXE_wisp"),
        "",
        "Enter to send",
        Case {
            script: &[
                Step::Type("keep this draft"),
                Step::Wait("keep this draft"),
                Step::Press("C-l"),
                Step::Wait("search models"),
                Step::Type("audit-alpha xyz"),
                Step::Wait("audit-alpha xyz"),
                Step::Wait("no matching model"),
                Step::Press("Enter"),
                // The picker must stay open and accept edits after Enter.
                Step::Press("BSpace"),
                Step::Press("BSpace"),
                Step::Press("BSpace"),
                Step::Wait("models · 1 of 1"),
                Step::Press("Escape"),
                Step::Press("C-l"),
                Step::Type("menuaudit minmiax3"),
                Step::Wait("menuaudit minmiax3"),
                Step::Wait("models · 1 of 2"),
                Step::Press("Enter"),
            ],
            env: &[
                (
                    "WISP_CONFIG_FILE",
                    root.join("config").display().to_string(),
                ),
                ("WISP_PROVIDER_MENUAUDIT_API_KEY", "fixture-key".into()),
                (
                    "WISP_PROVIDER_MENUAUDIT_BASE_URL",
                    "http://127.0.0.1:9/v1".into(),
                ),
            ],
            teardown: Teardown::Keep,
            wait_for: &[
                Evidence::once("menuaudit/MiniMax-M3"),
                Evidence::once("keep this draft"),
            ],
        },
    );
    let frame = run.screen.join("\n");
    assert!(frame.contains("menuaudit/MiniMax-M3"), "{frame}");
    assert!(!frame.contains("menuaudit/MiniMax-M3-Lightning"), "{frame}");
    assert!(frame.contains("keep this draft"), "{frame}");
    assert!(!frame.contains("Enter switch"), "{frame}");
}

#[cfg(all(unix, feature = "tui"))]
#[test]
fn bare_wisp_resolves_an_ambiguous_start_inside_the_model_picker() {
    use std::io::{BufRead as _, Read as _, Write as _};

    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("loopback provider");
    listener.set_nonblocking(true).expect("nonblocking accept");
    let endpoint = format!(
        "http://{}/v1",
        listener.local_addr().expect("socket address")
    );
    let server = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(120);
        let mut stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "Wisp never called the selected model"
                    );
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("accept provider connection: {error}"),
            }
        };
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .expect("read timeout");
        stream
            .set_write_timeout(Some(Duration::from_secs(10)))
            .expect("write timeout");
        let mut request = std::io::BufReader::new(&mut stream);
        let mut length = 0;
        let mut header = String::new();
        loop {
            header.clear();
            assert_ne!(
                request.read_line(&mut header).expect("header"),
                0,
                "premature EOF"
            );
            if header == "\r\n" {
                break;
            }
            if let Some((name, value)) = header.split_once(':') {
                if name.eq_ignore_ascii_case("content-length") {
                    length = value.trim().parse::<usize>().expect("request length");
                }
            }
        }
        assert!((1..=1_048_576).contains(&length));
        let mut body = vec![0; length];
        request.read_exact(&mut body).expect("read model request");
        let sent = String::from_utf8(body).expect("JSON request");
        assert!(sent.contains("test-beta"), "{sent}");
        assert!(sent.contains("waiting for a model"), "{sent}");
        let reply = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"fixture model answered\"},\"finish_reason\":null}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n"
        );
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
            reply.len()
        ).expect("send model reply");
    });

    let dir = testsupport::scratch::scratch("wisp-pty-provider-choice");
    let root = dir.as_path();
    config::credentials::store_keyless(&root.join("credentials.env"), "loopback", &endpoint)
        .expect("configure a keyless loopback provider");
    for (provider, model) in [("pickalpha", "test-alpha"), ("loopback", "test-beta")] {
        std::fs::write(
            root.join(format!("catalog-{provider}.json")),
            format!(r#"{{"ids":["{model}"]}}"#),
        )
        .expect("cached model");
    }

    let run = run_surface_command(
        "provider-choice",
        root,
        env!("CARGO_BIN_EXE_wisp"),
        "",
        "search models",
        Case {
            script: &[
                Step::Wait("test-alpha"),
                Step::Wait("test-beta"),
                Step::Press("Escape"),
                Step::Type("waiting for a model"),
                Step::Press("Enter"),
                Step::Wait("no model selected"),
                Step::Press("C-l"),
                Step::Type("loopback"),
                Step::Wait("models · 1 of 1"),
                Step::Press("Enter"),
                Step::Wait("loopback/test-beta"),
                Step::Wait("waiting for a model"),
                Step::Press("Enter"),
            ],
            env: &[
                (
                    "WISP_CONFIG_FILE",
                    root.join("config").display().to_string(),
                ),
                ("WISP_PROVIDER_PICKALPHA_API_KEY", "fixture-key".into()),
                (
                    "WISP_PROVIDER_PICKALPHA_BASE_URL",
                    "http://127.0.0.1:9/v1".into(),
                ),
            ],
            teardown: Teardown::Keep,
            wait_for: &[
                Evidence::once("loopback/test-beta"),
                Evidence::once("fixture model answered"),
            ],
        },
    );
    let frame = run.screen.join("\n");
    assert!(frame.contains("fixture model answered"), "{frame}");
    server.join().expect("loopback provider completed");
    assert!(!frame.contains("echo: waiting for a model"), "{frame}");
    assert!(!frame.contains("Enter switch"), "{frame}");
}

#[cfg(all(unix, feature = "tui"))]
#[test]
fn bare_wisp_recovers_from_provider_failures_without_losing_the_draft() {
    use std::io::{BufRead, Read, Write};
    use std::net::TcpListener;

    const OLD_KEY: &str = "fixture-expired-key";
    const NEW_KEY: &str = "fixture-replacement-key";
    let mut binaries: Vec<_> = ["WISP_SMOKE_NATIVE_BIN", "WISP_SMOKE_SOURCE_BIN"]
        .into_iter()
        .filter_map(|key| std::env::var(key).ok())
        .collect();
    if binaries.is_empty() {
        binaries.push(env!("CARGO_BIN_EXE_wisp").into());
    }
    for binary in binaries {
        for scenario in [
            "offline-catalog",
            "removed-model",
            "rejected-key",
            "expired-oauth",
            "rate-limited",
        ] {
            let removed = scenario == "removed-model";
            let rejected = scenario == "rejected-key";
            let oauth = scenario == "expired-oauth";
            let rate_limited = scenario == "rate-limited";
            let provider = if rejected || oauth {
                "openai"
            } else {
                "loopback"
            };
            let dir = testsupport::scratch::scratch("wisp-pty-catalog-recovery");
            let root = dir.as_path();
            let cache = root.join(format!("catalog-{provider}.json"));
            let cached = r#"{"ids":["old-model"]}"#;
            std::fs::write(&cache, cached).unwrap();
            let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
            listener.set_nonblocking(true).unwrap();
            let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
            let credentials = root.join("credentials.env");
            if oauth {
                config::credentials::store_keyless(&credentials, provider, &endpoint).unwrap();
                config::credentials::store_oauth(
                    &credentials,
                    provider,
                    OLD_KEY,
                    "fixture-refresh-token",
                    1,
                    &format!("{endpoint}/token"),
                    "fixture-client",
                )
                .unwrap();
            } else if rejected {
                config::credentials::store(&credentials, provider, OLD_KEY, &endpoint).unwrap();
            } else {
                config::credentials::store_keyless(&credentials, provider, &endpoint).unwrap();
            }
            let server = std::thread::spawn(move || {
                let chat = "POST /v1/chat/completions";
                let requests: Vec<&str> = if rate_limited {
                    vec![chat, chat, chat, chat]
                } else if oauth {
                    vec!["POST /v1/token", chat]
                } else if rejected {
                    vec![chat, chat]
                } else {
                    vec!["GET /v1/models", chat]
                };
                for (index, method) in requests.into_iter().enumerate() {
                    let deadline = Instant::now() + Duration::from_secs(45);
                    let mut stream = loop {
                        match listener.accept() {
                            Ok((stream, _)) => break stream,
                            Err(error)
                                if error.kind() == std::io::ErrorKind::WouldBlock
                                    && Instant::now() < deadline =>
                            {
                                std::thread::sleep(Duration::from_millis(10))
                            }
                            Err(error) => panic!("waiting for {method}: {error}"),
                        }
                    };
                    stream
                        .set_read_timeout(Some(Duration::from_secs(5)))
                        .unwrap();
                    let mut reader = std::io::BufReader::new(&mut stream);
                    let mut header = String::new();
                    reader.read_line(&mut header).unwrap();
                    assert!(header.starts_with(method), "{header}");
                    let mut length = 0;
                    let mut auth = String::new();
                    loop {
                        header.clear();
                        assert_ne!(reader.read_line(&mut header).unwrap(), 0);
                        if header == "\r\n" {
                            break;
                        }
                        if let Some((key, value)) = header.split_once(':') {
                            if key.eq_ignore_ascii_case("content-length") {
                                length = value.trim().parse::<usize>().unwrap();
                            } else if key.eq_ignore_ascii_case("authorization") {
                                auth = value.trim().to_string();
                            }
                        }
                    }
                    let (kind, body) = if method.ends_with("/token") {
                        assert!(length <= 4096);
                        let mut request = vec![0; length];
                        reader.read_exact(&mut request).unwrap();
                        assert!(String::from_utf8_lossy(&request)
                            .contains("refresh_token=fixture-refresh-token"));
                        (
                            "application/json",
                            r#"{"access_token":"fixture-replacement-key","expires_in":3600}"#,
                        )
                    } else if method.starts_with("GET") {
                        if !removed {
                            continue;
                        }
                        ("application/json", r#"{"data":[{"id":"new-model"}]}"#)
                    } else {
                        assert!(length <= 1 << 20);
                        let mut bytes = vec![0; length];
                        reader.read_exact(&mut bytes).unwrap();
                        let request = provider::parse_json(&bytes).unwrap();
                        assert_eq!(
                            request.get("model").and_then(provider::JVal::as_str),
                            Some(if removed { "new-model" } else { "old-model" })
                        );
                        if oauth {
                            assert_eq!(auth, format!("Bearer {NEW_KEY}"));
                        }
                        if rejected {
                            let expected = if index == 0 { OLD_KEY } else { NEW_KEY };
                            assert_eq!(auth, format!("Bearer {expected}"));
                            if index == 0 {
                                let body = format!("rejected token {OLD_KEY}");
                                write!(stream, "HTTP/1.1 401 Unauthorized\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
                                continue;
                            }
                        }
                        assert!(String::from_utf8_lossy(&bytes).contains("keep my draft"));
                        if rate_limited && index < 3 {
                            let body = r#"{"error":"rate limited"}"#;
                            write!(stream, "HTTP/1.1 429 Too Many Requests\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
                            continue;
                        }
                        ("text/event-stream", concat!(
                            "data: {\"choices\":[{\"delta\":{\"content\":\"Recovery reply\"},\"finish_reason\":\"stop\"}]}\n\n",
                            "data: [DONE]\n\n"
                        ))
                    };
                    write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
                }
            });
            let mut script = if rejected {
                vec![
                    Step::Type("First attempt"),
                    Step::Press("Enter"),
                    Step::Wait("credentials rejected"),
                    Step::Type("keep my draft"),
                    Step::Press("C-l"),
                    Step::Wait("search providers"),
                    Step::Type("openai"),
                    Step::Press("Enter"),
                    Step::Wait("openai key:"),
                    Step::Resize(80, 24),
                    Step::Wait("openai key:"),
                    Step::Type(NEW_KEY),
                    Step::Press("Enter"),
                    Step::Wait("keep my draft"),
                ]
            } else if oauth {
                vec![Step::Type("keep my draft")]
            } else if rate_limited {
                vec![
                    Step::Type("keep my draft"),
                    Step::Press("Enter"),
                    Step::Wait("rate limited"),
                    Step::Wait("loopback/old-model"),
                    Step::Press("Up"),
                    Step::Wait("keep my draft"),
                ]
            } else {
                let mut steps = vec![
                    Step::Type("keep my draft"),
                    Step::Press("C-l"),
                    Step::Wait("search models"),
                    Step::Wait(if removed {
                        "new-model"
                    } else {
                        "cached models"
                    }),
                    Step::Resize(80, 24),
                    Step::Wait("search models"),
                ];
                if !removed {
                    steps.push(Step::Wait("cached models (0m old)"));
                    steps.push(Step::Wait("Refresh failed:"));
                }
                steps.extend([Step::Press("Escape"), Step::Wait("keep my draft")]);
                steps
            };
            if removed {
                script.extend([
                    Step::Press("Enter"),
                    Step::Wait("Selected model unavailable"),
                    Step::Wait("keep my draft"),
                    Step::Press("C-l"),
                    Step::Wait("new-model"),
                    Step::Press("Enter"),
                    Step::Wait("keep my draft"),
                ]);
            }
            script.push(Step::Press("Enter"));
            let run = run_sized_surface(
                scenario,
                root,
                &binary,
                "",
                "Enter to send",
                (44, 16),
                Case {
                    script: &script,
                    env: &[
                        ("HOME", root.display().to_string()),
                        (
                            "WISP_CONFIG_FILE",
                            root.join("config").display().to_string(),
                        ),
                        (
                            "WISP_CATALOG_TTL_SECS",
                            if rejected || oauth || rate_limited {
                                "86400"
                            } else {
                                "0"
                            }
                            .into(),
                        ),
                    ],
                    teardown: Teardown::Leave,
                    wait_for: &[Evidence::once("Recovery reply")],
                },
            );
            server.join().unwrap();
            assert_eq!(run.exit, 0, "{:?}", run.screen);
            let frame = run.screen.join("\n");
            let effective_model = if removed { "new-model" } else { "old-model" };
            assert!(
                frame.contains(&format!("{provider}/{effective_model}")),
                "{frame}"
            );
            if oauth {
                let entries = config::credentials::load_file(&credentials).unwrap();
                assert_eq!(
                    config::credentials::oauth_grant(&entries, provider)
                        .unwrap()
                        .access_token,
                    NEW_KEY
                );
            }
            if rejected || oauth {
                for key in [OLD_KEY, NEW_KEY] {
                    assert!(!run.screen.join("\n").contains(key));
                    for entry in std::fs::read_dir(root.join(".wisp-chat/segments"))
                        .unwrap()
                        .flatten()
                    {
                        if entry.path().extension().is_some_and(|ext| ext == "wispj") {
                            assert!(!String::from_utf8_lossy(
                                &std::fs::read(entry.path()).unwrap()
                            )
                            .contains(key));
                        }
                    }
                }
            }
            let after = std::fs::read_to_string(cache).unwrap();
            if removed {
                assert!(after.contains("new-model") && !after.contains("old-model"));
            } else {
                assert_eq!(after, cached);
            }
        }
    }
}

#[cfg(all(unix, feature = "tui"))]
#[test]
fn bare_wisp_cancels_a_repository_search_and_accepts_the_next_query() {
    use std::os::unix::fs::PermissionsExt;

    let dir = testsupport::scratch::scratch("wisp-search-cancel");
    let root = dir.as_path();
    assert!(Command::new("git")
        .args(["init", "-q"])
        .current_dir(root)
        .status()
        .unwrap()
        .success());
    std::fs::write(root.join("note.txt"), "next needle\n").unwrap();
    let wrapper = root.join("fixture-git");
    std::fs::write(
        &wrapper,
        concat!(
            "#!/bin/sh\n",
            "case \" $* \" in\n",
            "  *' ls-files '*) if [ ! -e search-started ]; then\n",
            "    echo started > search-started; exec sleep 30\n",
            "  fi;;\n",
            "esac\n",
            "exec git \"$@\"\n",
        ),
    )
    .unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700)).unwrap();
    let config = root.join("config");
    let started = root.join("search-started");
    let run = run_sized_surface(
        "search-cancel",
        root,
        env!("CARGO_BIN_EXE_wisp"),
        "",
        "Enter to send",
        (44, 16),
        Case {
            script: &[
                Step::Type("/find --files needle"),
                Step::Press("Enter"),
                Step::File(&started, "started\n"),
                Step::Press("Escape"),
                Step::Wait("repository search cancelled"),
                Step::Type("/find --files next"),
                Step::Press("Enter"),
            ],
            env: &[
                ("WISP_GIT_BINARY", wrapper.display().to_string()),
                ("WISP_CONFIG_FILE", config.display().to_string()),
            ],
            teardown: Teardown::Leave,
            wait_for: &[Evidence::once("note.txt:1: next needle")],
        },
    );
    assert_eq!(run.exit, 1, "{:?}", run.screen);
}

#[cfg(all(unix, feature = "tui"))]
#[test]
fn bare_wisp_connects_a_fresh_profile_and_approves_a_model_edit() {
    let mut binaries: Vec<_> = ["WISP_SMOKE_NATIVE_BIN", "WISP_SMOKE_SOURCE_BIN"]
        .into_iter()
        .filter_map(|key| std::env::var(key).ok())
        .collect();
    if binaries.is_empty() {
        binaries.push(env!("CARGO_BIN_EXE_wisp").into());
    }
    for binary in binaries {
        for size in [(44, 16), (80, 24)] {
            fresh_profile_edit(&binary, size);
        }
    }
}

#[cfg(all(unix, feature = "tui"))]
fn fresh_profile_edit(binary: &str, size: (u16, u16)) {
    use std::io::{BufRead, Read, Write};
    use std::net::TcpListener;

    let (release_stream, hold_stream) = std::sync::mpsc::channel();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let edit = concat!(
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"first-edit\",",
            "\"function\":{\"name\":\"fs/edit\",\"arguments\":\"{\\\"path\\\":\\\"note.txt\\\",",
            "\\\"expected\\\":\\\"before\\\",\\\"replacement\\\":\\\"after\\\"}\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: [DONE]\n\n"
        );
        let reply = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"First edit completed\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n"
        );
        let check = concat!(
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"failed-check\",",
            "\"function\":{\"name\":\"bash/run\",\"arguments\":\"{\\\"command\\\":\\\"grep -qx before note.txt\\\"}\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: [DONE]\n\n"
        );
        let failed = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"The note check failed\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n"
        );
        let review = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"[{\\\"path\\\":\\\"note.txt\\\",",
            "\\\"line\\\":1,\\\"message\\\":\\\"The check requires before.\\\"}]\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n"
        );
        let partial =
            "data: {\"choices\":[{\"delta\":{\"content\":\"Partial fixture reply\"}}]}\n\n";
        let resumed = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"Resumed fixture reply\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n"
        );
        for (method, expected, content_type, body) in [
            (
                "GET /v1/models",
                None,
                "application/json",
                r#"{"data":[{"id":"fixture-model"}]}"#,
            ),
            (
                "POST /v1/chat/completions",
                Some("Change the note"),
                "text/event-stream",
                edit,
            ),
            (
                "POST /v1/chat/completions",
                Some("first-edit"),
                "text/event-stream",
                reply,
            ),
            (
                "POST /v1/chat/completions",
                Some("Verify the note"),
                "text/event-stream",
                check,
            ),
            (
                "POST /v1/chat/completions",
                Some("exit-status(1)"),
                "text/event-stream",
                failed,
            ),
            (
                "POST /v1/chat/completions",
                Some("+++ b/note.txt"),
                "text/event-stream",
                review,
            ),
            (
                "POST /v1/chat/completions",
                Some("Interrupt this turn"),
                "text/event-stream",
                partial,
            ),
            (
                "POST /v1/chat/completions",
                Some("Continue the session"),
                "text/event-stream",
                resumed,
            ),
        ] {
            let deadline = Instant::now() + Duration::from_secs(150);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "waiting for {method}");
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(error) => panic!("loopback accept: {error}"),
                }
            };
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            stream
                .set_write_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = std::io::BufReader::new(&mut stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert!(line.starts_with(method), "{line:?}, expected {method}");
            let mut length = 0;
            loop {
                line.clear();
                assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                if let Some((key, value)) = line.split_once(':') {
                    if key.eq_ignore_ascii_case("content-length") {
                        length = value.trim().parse::<usize>().unwrap();
                    }
                }
            }
            assert!(length <= 1_048_576);
            let mut request = vec![0; length];
            reader.read_exact(&mut request).unwrap();
            if let Some(expected) = expected {
                let request = String::from_utf8(request).unwrap();
                assert!(
                    request.contains("fixture-model") && request.contains(expected),
                    "{request}"
                );
                if body == resumed {
                    assert!(request.contains("First edit completed"), "{request}");
                    assert!(!request.contains("Partial fixture reply"), "{request}");
                }
                if body == review {
                    assert!(request.contains("\"tools\":[]"), "{request}");
                    assert!(!request.contains("Verify the note"), "{request}");
                }
            }
            let length = if body == partial {
                body.len() + 4096
            } else {
                body.len()
            };
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                length
            ).unwrap();
            if body == partial {
                hold_stream.recv_timeout(Duration::from_secs(45)).unwrap();
            }
        }
    });
    let dir = testsupport::scratch::scratch("wisp-pty-first-edit");
    let root = dir.as_path();
    let home = root.join("home");
    std::fs::create_dir(&home).unwrap();
    let path = root.join("note.txt");
    std::fs::write(&path, "before\n").unwrap();

    let git = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", root.join("missing-global-config"))
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
    };
    git(&["init", "--quiet"]);
    git(&["add", "note.txt"]);
    git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "commit",
        "-qm",
        "base",
    ]);
    std::fs::write(root.join("staged.txt"), "operator staging\n").unwrap();
    git(&["add", "staged.txt"]);
    let index = std::fs::read(root.join(".git/index")).unwrap();
    let env = [
        ("HOME", home.display().to_string()),
        (
            "WISP_CONFIG_FILE",
            root.join("config").display().to_string(),
        ),
        (
            "WISP_PROJECT_CONFIG_FILE",
            root.join("project-config").display().to_string(),
        ),
        ("WISP_TRUST_FILE", root.join("trust").display().to_string()),
    ];

    let run = run_sized_surface(
        "first-edit",
        root,
        binary,
        "",
        "Enter to send",
        size,
        Case {
            script: &[
                Step::Type("/policy ask"),
                Step::Press("Enter"),
                Step::Wait("tool approval default: Ask"),
                Step::Type("Change the note"),
                Step::Press("C-p"),
                Step::Wait("filter commands"),
                Step::Wait("/login"),
                Step::Wait("/changes"),
                Step::Press("Escape"),
                Step::Wait("Change the note"),
                Step::Press("Enter"),
                Step::Wait("no model selected"),
                Step::Press("C-l"),
                Step::Wait("search providers"),
                Step::Type("loopback"),
                Step::Press("Enter"),
                Step::Wait("Server URL:"),
                Step::Press("Escape"),
                Step::Wait("Change the note"),
                Step::Press("C-l"),
                Step::Type("loopback"),
                Step::Press("Enter"),
                Step::Wait("Server URL:"),
                Step::Type("invalid"),
                Step::Press("Enter"),
                Step::Wait("valid HTTP"),
                Step::Press("BSpace"),
                Step::Press("BSpace"),
                Step::Press("BSpace"),
                Step::Press("BSpace"),
                Step::Press("BSpace"),
                Step::Press("BSpace"),
                Step::Press("BSpace"),
                Step::Type(&endpoint),
                Step::Press("Enter"),
                Step::Wait("fixture-model"),
                Step::Press("Enter"),
                Step::Wait("Change the note"),
                Step::Press("Enter"),
                Step::Wait("y allow once"),
                Step::File(&path, "before\n"),
                Step::Press("y"),
                Step::Wait("First edit completed"),
                Step::Type("Verify the note"),
                Step::Press("Enter"),
                Step::Wait("y allow once"),
                Step::Press("y"),
                Step::Wait("exit-status(1)"),
                Step::Wait("The note check failed"),
                Step::Type("/review --model unstaged note.txt"),
                Step::Press("Enter"),
                Step::Wait("note.txt:1: The check requires"),
                Step::Type("/changes unstaged note.txt"),
                Step::Press("Enter"),
                Step::Wait("unstaged changes against the index"),
                Step::Press("End"),
            ],
            env: &env,
            teardown: Teardown::Leave,
            wait_for: &[Evidence::once("+ after")],
        },
    );
    let frame = run.screen.join("\n");
    assert!(frame.contains("+ after"), "{size:?}\n{frame}");
    assert_eq!(run.exit, 1, "{frame}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "after\n");
    assert_eq!(std::fs::read(root.join(".git/index")).unwrap(), index);
    assert!(root.join("catalog-loopback.json").is_file());

    std::fs::write(&path, "after\noperator later line\n").unwrap();
    let untracked = root.join("operator.txt");
    std::fs::write(&untracked, "operator scratch\n").unwrap();
    let recovered = run_sized_surface(
        "recover-edit",
        root,
        binary,
        "",
        "Enter to send",
        size,
        Case {
            script: &[
                Step::Wait("1 failed tool call"),
                Step::Type("/recover preview first-edit"),
                Step::Press("Enter"),
                Step::Wait("file recovery preview"),
                Step::Wait("+ before"),
                Step::Press("Escape"),
                Step::Type("/recover apply first-edit"),
                Step::Press("Enter"),
                Step::Wait("y allow once"),
                Step::Wait("file recovery preview"),
                Step::Press("Escape"),
                Step::WaitGone("file recovery preview"),
                Step::WaitGone("y allow once"),
                Step::File(&path, "after\noperator later line\n"),
                Step::Type("/recover apply first-edit"),
                Step::Press("Enter"),
                Step::Wait("y allow once"),
                Step::File(&path, "after\noperator later line\n"),
                Step::Press("y"),
                Step::File(&path, "before\noperator later line\n"),
                Step::WaitGone("running"),
                Step::Type("!grep -x before note.txt"),
                Step::Press("Enter"),
                Step::Wait("y allow once"),
                Step::Press("y"),
                Step::WaitGone("y allow once"),
                Step::WaitGone("running"),
            ],
            env: &env,
            teardown: Teardown::Leave,
            wait_for: &[Evidence::once("done")],
        },
    );
    assert_eq!(recovered.exit, 0, "{:?}", recovered.screen);

    let interrupted = run_sized_surface(
        "interrupt-provider",
        root,
        binary,
        "",
        "Enter to send",
        size,
        Case {
            script: &[
                Step::Type("Interrupt this turn"),
                Step::Press("Enter"),
                Step::Wait("Partial fixture reply"),
                Step::Press("Escape"),
            ],
            env: &env,
            teardown: Teardown::Leave,
            wait_for: &[Evidence::once("turn cancelled")],
        },
    );
    assert_eq!(interrupted.exit, 1, "{:?}", interrupted.screen);
    assert!(
        interrupted.screen.join("\n").contains("turn cancelled"),
        "{:?}",
        interrupted.screen
    );
    release_stream.send(()).unwrap();

    let resumed = run_sized_surface(
        "resume-provider",
        root,
        binary,
        "",
        "Enter to send",
        size,
        Case {
            script: &[Step::Type("Continue the session"), Step::Press("Enter")],
            env: &env,
            teardown: Teardown::Leave,
            wait_for: &[Evidence::once("Resumed fixture reply")],
        },
    );
    assert!(resumed.screen.join("\n").contains("Resumed fixture reply"));
    assert_eq!(resumed.exit, 0, "{:?}", resumed.screen);
    server.join().unwrap();

    let journal = frontend::headless::HeadlessRunner::open(
        &root.join(".wisp-chat/segments"),
        corelib::SessionId::new("chat").unwrap(),
        "first-edit-fixture",
    )
    .unwrap()
    .replay(None)
    .unwrap();
    assert!(!journal.truncated);
    let sequence = |kind: &str, call: Option<&str>, contains: &str| {
        journal
            .events
            .iter()
            .find(|event| {
                event.kind == kind
                    && call.is_none_or(|id| event.call.as_deref() == Some(id))
                    && String::from_utf8_lossy(&event.payload).contains(contains)
            })
            .unwrap_or_else(|| panic!("missing {kind} {call:?} {contains:?}"))
            .sequence
    };
    let stages = [
        sequence("call-settled", Some("first-edit"), ""),
        sequence("custom", None, "eve/edit-receipt-v0"),
        sequence("call-settled", Some("failed-check"), "exit-status(1)"),
        sequence("message", None, "before\n[exit 0]"),
        sequence("message", None, "Resumed fixture reply"),
    ];
    assert!(
        stages.windows(2).all(|pair| pair[0] < pair[1]),
        "{stages:?}"
    );
    assert!(
        !journal.events.iter().any(|event| {
            String::from_utf8_lossy(&event.payload).contains("Partial fixture reply")
        }),
        "interrupted content must stay outside the journal"
    );
    assert_eq!(std::fs::read(root.join(".git/index")).unwrap(), index);
    assert_eq!(
        std::fs::read_to_string(untracked).unwrap(),
        "operator scratch\n"
    );
}

#[cfg(all(unix, feature = "tui"))]
#[test]
fn masked_first_use_types_the_key_behind_bullets_and_chats() {
    let mut binaries: Vec<_> = ["WISP_SMOKE_NATIVE_BIN", "WISP_SMOKE_SOURCE_BIN"]
        .into_iter()
        .filter_map(|key| std::env::var(key).ok())
        .collect();
    if binaries.is_empty() {
        binaries.push(env!("CARGO_BIN_EXE_wisp").into());
    }
    for binary in binaries {
        for size in [(44, 16), (80, 24)] {
            masked_first_use(&binary, size);
        }
    }
}

#[cfg(all(unix, feature = "tui"))]
fn masked_first_use(binary: &str, size: (u16, u16)) {
    use std::io::{BufRead as _, Read as _, Write as _};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
    let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let collector = Arc::clone(&seen);
    let server = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(240);
        loop {
            let stream = match listener.accept() {
                Ok((stream, _)) => stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    if std::time::Instant::now() > deadline {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                }
                Err(_) => return,
            };
            let collector = Arc::clone(&collector);
            std::thread::spawn(move || {
                let mut stream = stream;
                let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
                let mut reader = std::io::BufReader::new(&mut stream);
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    return;
                }
                let request_line = line.trim().to_string();
                let mut length = 0;
                let mut auth = String::new();
                loop {
                    line.clear();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        break;
                    }
                    if line == "\r\n" {
                        break;
                    }
                    if let Some((key, value)) = line.split_once(':') {
                        if key.eq_ignore_ascii_case("content-length") {
                            length = value.trim().parse().unwrap_or(0);
                        } else if key.eq_ignore_ascii_case("authorization") {
                            auth = value.trim().to_string();
                        }
                    }
                }
                let mut body = Vec::new();
                if length > 0 && length <= (1 << 20) {
                    body.resize(length, 0);
                    let _ = reader.read_exact(&mut body);
                }
                let text = String::from_utf8_lossy(&body).into_owned();
                let summary = format!("{request_line} | auth={auth} | body={text:.400}");
                collector.lock().unwrap().push(summary.clone());
                let payload = if request_line.starts_with("GET /v1/models") {
                    r#"{"data":[{"id":"deepseek-chat"}]}"#.to_string()
                } else {
                    concat!(
                        "data: {\"choices\":[{\"delta\":{\"content\":\"Masked first-use answered\"},\"finish_reason\":\"stop\"}]}\n\n",
                        "data: [DONE]\n\n"
                    )
                    .to_string()
                };
                let kind = if request_line.starts_with("GET") {
                    "application/json"
                } else {
                    "text/event-stream"
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    payload.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(payload.as_bytes());
                let _ = stream.flush();
            });
        }
    });
    let dir = testsupport::scratch::scratch("wisp-pty-masked-first-use");
    let root = dir.as_path();
    let credentials = root.join("credentials.env");
    std::fs::write(
        &credentials,
        format!("WISP_PROVIDER_DEEPSEEK_BASE_URL={endpoint}\n"),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&credentials, std::fs::Permissions::from_mode(0o600))
            .expect("credentials are owner-only");
    }
    let run = run_sized_surface(
        "masked-first-use",
        root,
        binary,
        "",
        "Enter to send",
        size,
        Case {
            script: &[
                Step::Press("C-l"),
                Step::Wait("search providers"),
                Step::Type("deepseek"),
                Step::Press("Enter"),
                Step::Wait("deepseek key:"),
                Step::Type(CANARY_KEY),
                Step::Press("Enter"),
                Step::Wait("deepseek-chat"),
                Step::Press("Enter"),
                Step::Type("Masked first-use prompt"),
                Step::Press("Enter"),
            ],
            env: &[(
                "WISP_CREDENTIALS_FILE",
                credentials.to_string_lossy().into_owned(),
            )],
            teardown: Teardown::Keep,
            wait_for: &[Evidence::once("Masked first-use answered")],
        },
    );
    let frame = run.screen.join("\n");
    assert!(
        frame.contains("Masked first-use answered"),
        "{size:?} the masked first use chatted:\n{frame}"
    );
    assert!(
        !frame.contains(CANARY_KEY),
        "{size:?} the key stayed behind the mask:\n{frame}"
    );
    let stored = std::fs::read_to_string(&credentials).unwrap_or_default();
    assert!(
        stored.contains(&format!("WISP_PROVIDER_DEEPSEEK_API_KEY={CANARY_KEY}")),
        "{stored}"
    );
    let requests = seen.lock().unwrap();
    assert!(
        requests.iter().any(|r| r.contains("GET /v1/models")),
        "{requests:?}"
    );
    assert!(
        requests
            .iter()
            .any(|r| r.contains("POST /v1/chat/completions")
                && r.contains(&format!("Bearer {CANARY_KEY}"))),
        "{requests:?}"
    );
    assert!(
        requests
            .iter()
            .any(|r| r.contains("Masked first-use prompt")),
        "{requests:?}"
    );
    drop(server);
}

#[cfg(all(unix, feature = "tui"))]
#[test]
fn oauth_first_use_logs_in_via_device_flow_and_chats_with_the_grant() {
    let mut binaries: Vec<_> = ["WISP_SMOKE_NATIVE_BIN", "WISP_SMOKE_SOURCE_BIN"]
        .into_iter()
        .filter_map(|key| std::env::var(key).ok())
        .collect();
    if binaries.is_empty() {
        binaries.push(env!("CARGO_BIN_EXE_wisp").into());
    }
    for binary in binaries {
        for size in [(44, 16), (80, 24)] {
            oauth_first_use(&binary, size);
        }
    }
}

#[cfg(all(unix, feature = "tui"))]
fn oauth_first_use(binary: &str, size: (u16, u16)) {
    use std::io::{BufRead as _, Read as _, Write as _};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let base = format!("http://127.0.0.1:{port}");
    let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let collector = Arc::clone(&seen);
    let token_polls = Arc::new(AtomicUsize::new(0));
    let polls = Arc::clone(&token_polls);
    let server = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(240);
        loop {
            let stream = match listener.accept() {
                Ok((stream, _)) => stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    if std::time::Instant::now() > deadline {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                }
                Err(_) => return,
            };
            let collector = Arc::clone(&collector);
            let polls = Arc::clone(&polls);
            std::thread::spawn(move || {
                let mut stream = stream;
                let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
                let mut reader = std::io::BufReader::new(&mut stream);
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    return;
                }
                let request_line = line.trim().to_string();
                let mut length = 0;
                let mut auth = String::new();
                loop {
                    line.clear();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        break;
                    }
                    if line == "\r\n" {
                        break;
                    }
                    if let Some((key, value)) = line.split_once(':') {
                        if key.eq_ignore_ascii_case("content-length") {
                            length = value.trim().parse().unwrap_or(0);
                        } else if key.eq_ignore_ascii_case("authorization") {
                            auth = value.trim().to_string();
                        }
                    }
                }
                let mut body = Vec::new();
                if length > 0 && length <= (1 << 20) {
                    body.resize(length, 0);
                    let _ = reader.read_exact(&mut body);
                }
                let text = String::from_utf8_lossy(&body).into_owned();
                collector
                    .lock()
                    .unwrap()
                    .push(format!("{request_line} | auth={auth} | body={text:.400}"));
                let path = request_line.split_whitespace().nth(1).unwrap_or_default();
                let (status, kind, payload) = if path == "/device" {
                    (
                        "200 OK",
                        "application/json",
                        r#"{"device_code":"dev-oauth-first","user_code":"USER-7X2","interval":1,"verification_uri":"http://127.0.0.1/x","expires_in":1800}"#,
                    )
                } else if path == "/token" {
                    let poll = polls.fetch_add(1, Ordering::SeqCst);
                    if poll == 0 {
                        (
                            "400 Bad Request",
                            "application/json",
                            r#"{"error":"authorization_pending"}"#,
                        )
                    } else {
                        (
                            "200 OK",
                            "application/json",
                            r#"{"access_token":"tok-oauth-first","refresh_token":"ref-oauth-first","expires_in":3600}"#,
                        )
                    }
                } else if path.starts_with("/v1/models") {
                    (
                        "200 OK",
                        "application/json",
                        r#"{"data":[{"id":"oauth-model"}]}"#,
                    )
                } else {
                    (
                        "200 OK",
                        "text/event-stream",
                        concat!(
                            "data: {\"choices\":[{\"delta\":{\"content\":\"OAuth first-use answered\"},\"finish_reason\":\"stop\"}]}\n\n",
                            "data: [DONE]\n\n"
                        ),
                    )
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    payload.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(payload.as_bytes());
                let _ = stream.flush();
            });
        }
    });
    let dir = testsupport::scratch::scratch("wisp-pty-oauth-first-use");
    let root = dir.as_path();
    let credentials = root.join("credentials.env");
    let login_binary = std::fs::canonicalize(binary)
        .unwrap_or_else(|error| panic!("binary {binary}: {error}"))
        .to_string_lossy()
        .into_owned();
    let login = std::process::Command::new(&login_binary)
        .args([
            "login",
            "--oauth",
            "oauthmock",
            "--device-url",
            &format!("{base}/device"),
            "--token-url",
            &format!("{base}/token"),
            "--client-id",
            "test-client",
        ])
        .env("WISP_CREDENTIALS_FILE", &credentials)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .output()
        .expect("login runs");
    assert!(
        login.status.success(),
        "device login: {} {}",
        String::from_utf8_lossy(&login.stdout),
        String::from_utf8_lossy(&login.stderr)
    );
    let logged = String::from_utf8_lossy(&login.stdout);
    assert!(logged.contains("USER-7X2"), "{logged}");
    assert!(!logged.contains("tok-oauth-first"), "{logged}");
    let stored = std::fs::read_to_string(&credentials).unwrap_or_default();
    assert!(
        stored.contains("WISP_PROVIDER_OAUTHMOCK_ACCESS_TOKEN=tok-oauth-first"),
        "{stored}"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&credentials, std::fs::Permissions::from_mode(0o600))
            .expect("credentials are owner-only");
    }
    let run = run_sized_surface(
        "oauth-first-use",
        root,
        binary,
        "",
        "Enter to send",
        size,
        Case {
            script: &[
                Step::Press("Escape"),
                Step::Press("C-l"),
                Step::Wait("search models"),
                Step::Type("oauth-model"),
                Step::Wait("oauth-model"),
                Step::Press("Enter"),
                Step::Type("OAuth first-use prompt"),
                Step::Press("Enter"),
            ],
            env: &[
                (
                    "WISP_CREDENTIALS_FILE",
                    credentials.to_string_lossy().into_owned(),
                ),
                ("WISP_PROVIDER_OAUTHMOCK_BASE_URL", format!("{base}/v1")),
            ],
            teardown: Teardown::Keep,
            wait_for: &[Evidence::once("OAuth first-use answered")],
        },
    );
    let frame = run.screen.join("\n");
    assert!(
        frame.contains("OAuth first-use answered"),
        "{size:?} the oauth first use chatted:\n{frame}"
    );
    assert!(
        !frame.contains("tok-oauth-first"),
        "{size:?} the grant never prints:\n{frame}"
    );
    let requests = seen.lock().unwrap();
    assert!(
        requests.iter().any(|r| r.contains("client_id=test-client")),
        "{requests:?}"
    );
    assert!(
        requests
            .iter()
            .any(|r| r.contains("GET /v1/models") && r.contains("Bearer tok-oauth-first")),
        "{requests:?}"
    );
    assert!(
        requests.iter().any(
            |r| r.contains("POST /v1/chat/completions") && r.contains("Bearer tok-oauth-first")
        ),
        "{requests:?}"
    );
    assert!(
        requests
            .iter()
            .any(|r| r.contains("OAuth first-use prompt")),
        "{requests:?}"
    );
    drop(server);
}
