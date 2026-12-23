//! `wisp-bash` against controlled local fixtures only (`echo`,
//! `exit`, `sleep`, floods): no untrusted repository commands, no
//! user data. Every wait is a supervisor-side deadline; the only
//! local loop is a `yield_now` reap watch with a hard bound.

use bash::{descriptors, manifest, CANCEL_EVENT, MAX_COMMAND_BYTES, MAX_OUTPUT_BYTES, METHODS};
use corelib::ids::PluginId;
#[cfg(unix)]
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use supervise::{CallFailure, SuperviseConfig, Supervisor};

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_wisp-bash"))
}

fn plugin() -> PluginId {
    PluginId::new("p-sh").unwrap()
}

fn config() -> SuperviseConfig {
    SuperviseConfig {
        handshake_deadline: Duration::from_secs(5),
        shutdown_grace: Duration::from_secs(1),
        stderr_cap_bytes: 4096,
        max_restarts: 0,
        restart_base: Duration::ZERO,
        restart_max: Duration::ZERO,
    }
}

fn spawn() -> Supervisor {
    let mut supervised = Supervisor::new(config());
    supervised
        .spawn(plugin(), &bin(), &[])
        .expect("wisp-bash spawns");
    supervised
}

fn call(supervised: &mut Supervisor, params: &str) -> Result<Vec<u8>, i32> {
    call_failure(supervised, params).map_err(|failure| failure.code)
}

/// The same call, keeping the whole error reply. The frame layer
/// rejects a message holding `"`, `\`, or any byte outside 32..=126
/// (`token` in `pluginapi::framing`), so a handler that returned
/// unsanitized text would not reach the caller as its own error at
/// all — only the code tells you the difference.
fn call_failure(supervised: &mut Supervisor, params: &str) -> Result<Vec<u8>, CallFailure> {
    supervised
        .call(
            &plugin(),
            "bash/run",
            params.as_bytes(),
            Duration::from_secs(30),
        )
        .expect("transport works")
}

fn workspace(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "wisp-bash-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    root
}

#[test]
fn echo_and_workdir_fixtures() {
    let mut supervised = spawn();
    let out = call(&mut supervised, r#"{"command": "echo hello"}"#).expect("echo works");
    assert_eq!(out, b"hello\n");
    let root = workspace("workdir");
    let out = call(
        &mut supervised,
        &format!(r#"{{"command": "pwd", "workdir": "{}"}}"#, root.display()),
    )
    .expect("workdir works");
    assert_eq!(out, format!("{}\n", root.display()).into_bytes());
}

#[test]
fn nonzero_exit_reports_status() {
    let mut supervised = spawn();
    let code = call(&mut supervised, r#"{"command": "echo oops >&2; exit 3"}"#)
        .expect_err("nonzero fails");
    assert_eq!(code, -32020);
    // The plugin survives a failed command.
    let out = call(&mut supervised, r#"{"command": "echo again"}"#).expect("alive");
    assert_eq!(out, b"again\n");
}

/// The stderr half of the merge was asserted only on its quiet side:
/// `echo_and_workdir_fixtures` proves the separator is *absent* when
/// stderr is empty, and nothing proved stderr bytes reach the returned
/// buffer at all, nor that the separator is written once.
///
/// `stderr_open` in the pump is the whole mechanism, and it can only
/// show up when a pump reads more than once — so the fixture has to
/// force a second read. One shell loop writing 20 500 bytes to stderr
/// crosses the 8 KiB pump buffer no matter how the two threads are
/// scheduled, so a guard that regressed to per-read emission would
/// print the separator three or more times. A sleep-separated writer
/// would have been schedule-dependent; this is not.
///
/// The stdout and stderr pumps contend for one buffer, so their
/// relative order is genuinely racy and is not asserted. What is
/// deterministic is that the same pump thread, under one lock hold,
/// writes the separator before the chunk that introduced it.
#[test]
fn stderr_merges_once_under_one_separator() {
    const SEPARATOR: &str = "\n[stderr stream]\n";
    let mut supervised = spawn();
    let out = call(
        &mut supervised,
        r#"{"command": "echo kept; i=0; while [ $i -lt 500 ]; do printf '0123456789012345678901234567890123456789\n' >&2; i=$((i+1)); done"}"#,
    )
    .expect("a command that writes stderr still succeeds");
    let text = String::from_utf8_lossy(&out);
    assert_eq!(
        text.matches(SEPARATOR).count(),
        1,
        "the separator is written once, not once per pump read: {:?}",
        &text[..text.len().min(120)]
    );
    let separator = text.find(SEPARATOR).expect("stderr is merged at all");
    let first_stderr = text
        .find("0123456789")
        .expect("stderr bytes survive the merge");
    assert!(
        separator < first_stderr,
        "the separator precedes the stderr it introduces"
    );
    assert!(
        text.contains("kept\n"),
        "stdout survives the merge: {:?}",
        &text[..text.len().min(120)]
    );
    assert!(
        out.len() > 20_500,
        "every stderr byte is kept: {}",
        out.len()
    );
}

/// The nonzero-exit *message* was never asserted: `call` throws the
/// message away and keeps only the code, so `nonzero_exit_reports_status`
/// proved `-32020` arrived and nothing more. Yet the message is the
/// half that can break the wire.
///
/// `head_line` sanitizes to the frame layer's token alphabet, and that
/// is load-bearing, not cosmetic: `Frame::validate` rejects any error
/// message holding `"`, `\`, or a byte outside 32..=126, and
/// `wisp-bash`'s `reply` then *discards the correlation* and falls back
/// to an uncorrelated `-32603 invalid_handler_output`. A command whose
/// output contained a quote would therefore have answered "invalid
/// handler output" and lost its exit status entirely, with no test
/// anywhere noticing.
///
/// The scripts are written to files rather than inlined, so the test
/// states the exact hostile bytes the shell emits instead of
/// double-escaping them through JSON.
#[test]
fn nonzero_exit_head_is_sanitized_for_the_frame_layer() {
    /// The frame layer's own predicate, restated so this test fails
    /// with the offending message rather than as a bare -32603.
    fn encodes_as_a_token(message: &str) -> bool {
        !message.is_empty()
            && message.len() <= 1024
            && message
                .bytes()
                .all(|b| (32..=126).contains(&b) && b != b'"' && b != b'\\')
    }

    let root = workspace("head");
    let script = root.join("hostile.sh");
    // Prints a double quote, a backslash, an embedded tab, and two
    // non-ASCII bytes, then a blank line, then exits 7.
    std::fs::write(
        &script,
        "printf '%s\\n' 'q\"uote and back\\slash'\n\
         printf '%b\\n' 'mid\\tdle'\n\
         printf '%b\\n' 'caf\\303\\251'\n\
         \n\
         exit 7\n",
    )
    .expect("hostile script written");

    let mut supervised = spawn();
    let failed = call_failure(
        &mut supervised,
        &format!(r#"{{"command": "sh {}"}}"#, script.display()),
    )
    .expect_err("nonzero exit fails");
    // The load-bearing assertion: an unsanitized head turns this into
    // the uncorrelated -32603 fallback, not -32020.
    assert_eq!(
        failed.code, -32020,
        "the exit status survived, so the head was sanitized: {:?}",
        failed.message
    );
    assert!(
        encodes_as_a_token(&failed.message),
        "the reply encodes as a frame token: {:?}",
        failed.message
    );
    assert!(
        failed.message.starts_with("exit-status(7): "),
        "the head is carried under the status: {:?}",
        failed.message
    );
    assert!(
        failed.message.contains("q'uote and back/slash"),
        "a double quote becomes an apostrophe and a backslash a slash: {:?}",
        failed.message
    );
    assert!(
        failed.message.contains("mid dle"),
        "an embedded tab becomes a space: {:?}",
        failed.message
    );
    assert!(
        failed.message.contains("caf ") && !failed.message.contains('é'),
        "non-ASCII becomes a space, not a multi-byte frame: {:?}",
        failed.message
    );
    // Blank lines are skipped and survivors joined, so the head is
    // one line however many the command wrote.
    assert!(
        !failed.message.contains('\n'),
        "no newline reaches the frame: {:?}",
        failed.message
    );

    // A silent nonzero exit still says something.
    let silent = call_failure(&mut supervised, r#"{"command": "exit 9"}"#)
        .expect_err("silent nonzero exit fails");
    assert_eq!(silent.code, -32020);
    assert_eq!(silent.message, "exit-status(9): <empty>");

    // The 896-char cap exists because the frame limit is 1024: an
    // uncapped head would exceed it and downgrade to -32603.
    let root = workspace("headlong");
    let script = root.join("long.sh");
    std::fs::write(&script, "printf 'L%.0s' $(seq 1 4000)\nexit 5\n").expect("long script written");
    let long = call_failure(
        &mut supervised,
        &format!(r#"{{"command": "sh {}"}}"#, script.display()),
    )
    .expect_err("long nonzero exit fails");
    assert_eq!(
        long.code,
        -32020,
        "a 4000-byte head still encodes: {}",
        long.message.len()
    );
    assert!(
        encodes_as_a_token(&long.message),
        "the capped head is a frame token: {}",
        long.message.len()
    );
    // The plugin survives both.
    let out = call(&mut supervised, r#"{"command": "echo alive"}"#).expect("alive");
    assert_eq!(out, b"alive\n");
}

#[test]
fn timeout_kills_and_plugin_survives() {
    let mut supervised = spawn();
    let start = Instant::now();
    let code = call(
        &mut supervised,
        r#"{"command": "sleep 30", "timeout_ms": 500}"#,
    )
    .expect_err("sleep times out");
    assert_eq!(code, -32021);
    assert!(
        start.elapsed() < Duration::from_secs(10),
        "timeout is prompt"
    );
    let out = call(&mut supervised, r#"{"command": "echo back"}"#).expect("alive after kill");
    assert_eq!(out, b"back\n");
}

#[test]
fn saturation_caps_output_with_marker() {
    let mut supervised = spawn();
    let start = Instant::now();
    // The documented settle: past the cap the process group is killed and the
    // call still succeeds with the capped prefix plus the marker
    // (docs/design/shell-plugin-v0.md). `run_command_reporting` is where a
    // host learns that this command did not run to completion — see
    // `saturation_is_reported_so_hosts_can_refuse_a_killed_build`.
    let out = call(
        &mut supervised,
        r#"{"command": "yes", "timeout_ms": 15000}"#,
    )
    .expect("flood saturates instead of failing");
    assert!(
        start.elapsed() < Duration::from_secs(15),
        "saturation is prompt"
    );
    assert!(
        out.len() < 65536,
        "under the call budget, got {}",
        out.len()
    );
    assert!(
        out.len() > MAX_OUTPUT_BYTES,
        "cap plus marker, got {}",
        out.len()
    );
    let marker = format!("\n[wisp-bash: output truncated at {MAX_OUTPUT_BYTES} bytes]\n");
    assert!(out.ends_with(marker.as_bytes()), "marker terminates output");
}

#[test]
fn saturation_is_reported_so_hosts_can_refuse_a_killed_build() {
    // The wire contract reports a saturated call as success, so a host that
    // must know a command ran to completion needs the report. This is what
    // stops `install::approve_build` from recording approved+ran for a
    // build the cap killed at 48 KiB: before the report existed, the
    // installer saw only `Ok` and enabled a plugin with no binary.
    let cancel = bash::CancelState::new();
    let flood = bash::run_command_reporting("yes", Duration::from_secs(15), None, &cancel)
        .expect("a flood settles, it does not hang");
    assert!(
        flood.saturated,
        "the flood is reported as saturation-killed"
    );
    assert!(
        flood.output.len() > MAX_OUTPUT_BYTES,
        "the capped prefix plus marker is returned as evidence: {}",
        flood.output.len()
    );
    let marker = format!("\n[wisp-bash: output truncated at {MAX_OUTPUT_BYTES} bytes]\n");
    assert!(
        flood.output.ends_with(marker.as_bytes()),
        "marker terminates the evidence"
    );
    let quiet = bash::run_command_reporting("echo quiet", Duration::from_secs(15), None, &cancel)
        .expect("a quiet command runs");
    assert!(
        !quiet.saturated,
        "a bounded command is not saturation-killed"
    );
    assert_eq!(quiet.output, b"quiet\n");
    // `run_command` keeps the documented byte-only contract.
    let plain = bash::run_command("echo quiet", Duration::from_secs(15), None, &cancel)
        .expect("run_command still returns bytes");
    assert_eq!(plain, b"quiet\n");
}

#[test]
#[cfg(unix)]
fn a_cancel_before_spawn_prevents_command_side_effects() {
    let root = workspace("cancel-before-spawn");
    let cancel = bash::CancelState::new();
    cancel.cancel();
    let error = bash::run_command(
        ": > should-not-exist",
        Duration::from_secs(5),
        Some(&root),
        &cancel,
    )
    .expect_err("a cancelled call cannot spawn");
    assert_eq!(error.code, -32022);
    assert!(!root.join("should-not-exist").exists());

    let error = bash::run_argv_reporting(
        &root.join("missing-executable"),
        &[],
        Duration::from_secs(5),
        Some(&root),
        &cancel,
    )
    .expect_err("cancellation wins before even a failing spawn");
    assert_eq!(error.code, -32022);
}

#[cfg(unix)]
fn cleaned(pid: &str) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(_) => true,
        Ok(stat) => stat
            .rsplit(')')
            .next()
            .is_some_and(|tail| tail.trim_start().starts_with('Z')),
    }
}

/// A plugin that dies on a fatal frame must not orphan the command it
/// was running.
///
/// The shell child leads its OWN process group, so the supervisor's
/// group kill — which reaches the plugin's group — never reaches it.
/// A plugin that exited on a fatal frame while a command was running
/// therefore left that command running with the user's uid and no
/// handle on it: an unowned process the host could neither signal nor
/// account for.
#[test]
#[cfg(unix)]
fn a_fatal_frame_does_not_orphan_the_running_command() {
    use std::io::{BufRead as _, Write as _};
    let root = workspace("fatal-exit");
    let mut child = std::process::Command::new(bin())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit())
        .spawn()
        .expect("wisp-bash spawns");
    let mut stdin = child.stdin.take().expect("stdin");
    let mut stdout = std::io::BufReader::new(child.stdout.take().expect("stdout"));

    // The canonical encoder, not a hand-written frame: the wire puts
    // the call's params in a base64 `data` member, and a frame that
    // is not in the canonical shape is a fatal frame.
    let handshake = pluginapi::encode_frame(
        &pluginapi::Frame::new(
            pluginapi::FrameKind::HandshakeRequest,
            pluginapi::Payload::Handshake {
                id: "h1".to_string(),
                protocol: pluginapi::PROTOCOL_VERSION.to_string(),
            },
        )
        .expect("handshake frame"),
    )
    .expect("handshake encodes");
    stdin
        .write_all(handshake.as_bytes())
        .expect("handshake written");
    stdin.flush().expect("handshake flushed");
    let mut reply = String::new();
    stdout.read_line(&mut reply).expect("handshake reply");
    assert!(reply.contains("protocol"), "the plugin handshook: {reply}");

    let call = pluginapi::encode_frame(
        &pluginapi::Frame::new(
            pluginapi::FrameKind::Request,
            pluginapi::Payload::Call {
                id: "c1".to_string(),
                method: "bash/run".to_string(),
                params: format!(
                    r#"{{"command":"sleep 60 & echo $! > pid.txt; wait","timeout_ms":60000,"workdir":"{}"}}"#,
                    root.display()
                )
                .into_bytes(),
            },
        )
        .expect("call frame"),
    )
    .expect("call encodes");
    stdin.write_all(call.as_bytes()).expect("call written");
    stdin.flush().expect("call flushed");

    // The pid file proves the command reached the plugin. The shell
    // creates it before it writes the pid, so "exists" is not
    // enough: the file is read until it holds a pid.
    let started = Instant::now();
    let pid = loop {
        let recorded = std::fs::read_to_string(root.join("pid.txt")).unwrap_or_default();
        if let Ok(pid) = recorded.trim().parse::<u32>() {
            break pid.to_string();
        }
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the command starts"
        );
        std::thread::yield_now();
    };

    // A frame the plugin cannot dispatch is a fatal frame: the plugin
    // exits rather than answering.
    // A response frame: the plugin answers calls, so a response is a
    // frame it cannot dispatch, and that is fatal.
    let fatal = pluginapi::encode_frame(
        &pluginapi::Frame::new(
            pluginapi::FrameKind::Response,
            pluginapi::Payload::Result {
                id: "x".to_string(),
                outcome: Ok(Vec::new()),
            },
        )
        .expect("fatal frame"),
    )
    .expect("fatal encodes");
    stdin
        .write_all(fatal.as_bytes())
        .expect("fatal frame written");
    stdin.flush().expect("fatal frame flushed");

    let status = child.wait().expect("the plugin exits");
    assert_eq!(status.code(), Some(64), "the fatal frame ends the plugin");

    // The command must not outlive the plugin that ran it.
    while !cleaned(&pid) {
        assert!(
            started.elapsed() < Duration::from_secs(15),
            "the orphaned command is gone with the plugin"
        );
        std::thread::yield_now();
    }
}

#[test]
#[cfg(unix)]
fn cancel_kills_inflight_call_and_plugin_survives() {
    use std::sync::{Arc, Mutex};
    let root = workspace("cancel");
    let supervised = Arc::new(Mutex::new(spawn()));
    let control = supervised
        .lock()
        .expect("lock")
        .control_for(&plugin())
        .expect("control handle");
    let worker = Arc::clone(&supervised);
    let params = format!(
        r#"{{"command": "sleep 60 & echo $! > pid.txt; wait", "timeout_ms": 60000, "workdir": "{}"}}"#,
        root.display()
    );
    let started = Instant::now();
    let handle = std::thread::spawn(move || {
        worker.lock().expect("lock").call(
            &plugin(),
            "bash/run",
            params.as_bytes(),
            Duration::from_secs(20),
        )
    });
    // Sync on the shell itself: the pid file proves the in-flight
    // call reached the plugin before the cancel is sent. Bounded
    // `yield_now` watch, never sleep.
    while !root.join("pid.txt").exists() {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "in-flight call starts"
        );
        std::thread::yield_now();
    }
    assert!(
        control.try_notify(CANCEL_EVENT, b""),
        "cooperative cancel delivers"
    );
    let inner = handle
        .join()
        .expect("worker joined")
        .expect("transport works");
    let code = inner.expect_err("cancel settles as error").code;
    assert_eq!(code, -32022);
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "cancel is prompt, not a timeout"
    );
    let pid = std::fs::read_to_string(root.join("pid.txt"))
        .expect("grandchild recorded")
        .trim()
        .to_string();
    // Diagnostic anchor for the loaded-suite flake: the 15s bound below
    // runs from test start, so a bare failure cannot tell a slow cancel
    // round-trip from a grandchild that genuinely survived the group
    // kill. Recording where the join landed separates the two.
    let join_elapsed = started.elapsed();
    while !cleaned(&pid) {
        assert!(
            started.elapsed() < Duration::from_secs(15),
            "grandchild reaped after cancel (join settled at {join_elapsed:?})"
        );
        std::thread::yield_now();
    }
    let out = supervised
        .lock()
        .expect("lock")
        .call(
            &plugin(),
            "bash/run",
            br#"{"command": "echo resumed"}"#,
            Duration::from_secs(5),
        )
        .expect("transport works")
        .expect("alive after cancel");
    assert_eq!(out, b"resumed\n");
}

#[test]
#[cfg(unix)]
fn timeout_cleans_grandchildren() {
    let root = workspace("grandchild");
    let mut supervised = spawn();
    // The pid is written to a temp name and renamed, so a reader never
    // observes a truncated file: `> pid.txt` alone opens with O_TRUNC,
    // so a kill landing between the open and the write left an EMPTY
    // pid.txt, which failed this assertion roughly one full-suite run
    // in three. Rename is atomic, so the file is either absent or
    // complete. The deadline is 2s rather than 500ms so the shell has
    // room to record before the group kill fires on a loaded box.
    let code = call(
        &mut supervised,
        &format!(
            r#"{{"command": "sleep 60 & echo $! > pid.tmp && mv pid.tmp pid.txt; wait", "timeout_ms": 2000, "workdir": "{}"}}"#,
            root.display()
        ),
    )
    .expect_err("wait times out");
    assert_eq!(code, -32021);
    let pid = std::fs::read_to_string(root.join("pid.txt"))
        .expect("grandchild recorded")
        .trim()
        .to_string();
    assert!(!pid.is_empty());
    // Bounded reap watch: `yield_now`, never sleep. A zombie (Z) or
    // absent entry both prove the group kill landed; init reaps the
    // orphan promptly.
    let start = Instant::now();
    while !cleaned(&pid) {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "grandchild reaped after group kill"
        );
        std::thread::yield_now();
    }
}

#[test]
fn malformed_and_bounds_map_to_taxonomy() {
    let mut supervised = spawn();
    let cases: &[(&str, i32)] = &[
        (r#"{"command": ""}"#, -32602),
        (r#"{"command": "echo x", "timeout_ms": 0}"#, -32602),
        (r#"{"command": "echo x", "timeout_ms": 300001}"#, -32602),
        (r#"{"command": "echo x", "timeout_ms": "fast"}"#, -32602),
        (r#"{"command": "echo x", "workdir": "relative"}"#, -32011),
        (
            r#"{"command": "echo x", "workdir": "/no/such/dir/wisp-bash"}"#,
            -32011,
        ),
    ];
    for (params, want) in cases {
        let code = call(&mut supervised, params).expect_err("rejected");
        assert_eq!(code, *want, "for {params}");
    }
    let big = "x".repeat(32 * 1024 + 1);
    let code = call(&mut supervised, &format!(r#"{{"command": "{big}"}}"#))
        .expect_err("oversize command refused");
    assert_eq!(code, -32013);
    let code = supervised
        .call(&plugin(), "bash/exec", b"{}", Duration::from_secs(5))
        .expect("transport works")
        .expect_err("unknown method fails")
        .code;
    assert_eq!(code, -32601);
}

/// The error table in `docs/design/shell-plugin-v0.md` reads `-32013 |
/// too-large (command over \`MAX_COMMAND_BYTES\`)` — *over*, not *at or
/// over**.
///
/// `malformed_and_bounds_map_to_taxonomy` only ever offers a command of
/// `32 * 1024 + 1`, typed as a literal rather than the constant, so the
/// accepted side of the bound is untested. Changing the guard to `>=`
/// would still pass that fixture while refusing a command of exactly
/// the cap — a real command, refused with a "too large" message that
/// does not describe anything the caller did wrong.
///
/// The contrast is what makes the acceptance mean something: one byte
/// more is still refused, so the at-cap case is not passing because the
/// check vanished.
#[test]
fn a_command_of_exactly_the_cap_runs_and_one_byte_over_is_too_large() {
    let mut supervised = spawn();

    // The parameter table states the cap numerically — "`command`:
    // non-empty string, `<= 32768` bytes" — so the constant is a
    // documented value, not just "some limit". The boundary checks
    // below are written against the constant and so follow it wherever
    // it moves; without this, halving it would refuse commands the
    // guide says are legal and every fixture here would still pass.
    assert_eq!(
        MAX_COMMAND_BYTES, 32768,
        "docs/design/shell-plugin-v0.md states `<= 32768` bytes"
    );

    // `exit 0` plus a comment padded to exactly the cap: a real
    // command that exits cleanly, so acceptance means it ran rather
    // than merely escaping the size check.
    let prefix = "exit 0 #";
    let at_cap = format!("{prefix}{}", "x".repeat(MAX_COMMAND_BYTES - prefix.len()));
    assert_eq!(
        at_cap.len(),
        MAX_COMMAND_BYTES,
        "the fixture is exactly at the cap"
    );
    call(&mut supervised, &format!(r#"{{"command": "{at_cap}"}}"#))
        .expect("a command of exactly MAX_COMMAND_BYTES is not too large");

    // One byte more is the documented refusal, with the documented code.
    let over_cap = format!("{at_cap}x");
    let code = call(&mut supervised, &format!(r#"{{"command": "{over_cap}"}}"#))
        .expect_err("one byte over the cap is refused");
    assert_eq!(code, -32013, "too-large for a command over the cap");

    // The refusal names the bound, so it is actionable rather than a
    // bare code: an operator who is being refused can see which limit
    // they hit without reading the source.
    let failure = call_failure(&mut supervised, &format!(r#"{{"command": "{over_cap}"}}"#))
        .expect_err("one byte over the cap is refused");
    let text = failure.message.as_str();
    assert!(
        text.contains(&MAX_COMMAND_BYTES.to_string()),
        "the too-large message names the bound it hit: {text:?}"
    );

    supervised.shutdown_all();
}

#[test]
fn manifest_matches_served_method() {
    assert_eq!(METHODS, ["bash/run"]);
    let staged = manifest();
    assert_eq!(staged.id.as_str(), "eve-bash");
    assert_eq!(staged.contributions.len(), 1);
    assert_eq!(staged.contributions[0].name, "bash/run");
    let catalog = descriptors();
    assert_eq!(catalog.len(), 1);
    assert_eq!(catalog[0].name, "bash/run");
    assert_eq!(catalog[0].params.required.len(), 1);
}

/// The shared conformance suite runs the production binary:
/// protocol + clean shutdown + one echo roundtrip proving the
/// exact success bytes.
#[test]
fn shared_conformance_suite() {
    use conformance::{PluginTarget, Suite, ToolCase, ToolExpect};
    let target = PluginTarget::new(bin(), vec![]);
    let report = Suite::new(Default::default())
        .protocol()
        .lifecycle()
        .tools(vec![ToolCase {
            method: "bash/run".to_string(),
            params_json: r#"{"command": "echo hello"}"#.to_string(),
            expect: ToolExpect::OkEquals(b"hello\n".to_vec()),
        }])
        .run(&target);
    assert_eq!(report.failed(), 0, "{}", report.render(&target));
}

/// A timed-out call returns no output, even when the command had
/// produced some before it hung.
///
/// The taxonomy says `-32021` is "timeout (group killed, **no output
/// returned**)". The existing timeout fixture runs `sleep 30`, which
/// produces nothing — so it proves the deadline fires and the plugin
/// survives, and cannot tell "output was discarded" from "there was
/// none". The property under test was never in reach.
///
/// That distinction is the whole point of the clause. A killed build is
/// the case where partial output is most tempting to return: it looks
/// like progress, it looks like a result, and a host that renders it has
/// no way to know the command was cut off mid-write. Returning it would
/// let a truncated compile error, a partial file write, or half a test
/// run read as a finished answer. Discarding it costs the caller a
/// re-run, which is cheap; returning it costs a wrong conclusion, which
/// is not.
///
/// Saturation is the deliberate exception and is already covered
/// elsewhere: a command that floods output and is killed reports
/// *saturation* with a capped body rather than a timeout, so a host can
/// refuse it explicitly. This fixture deliberately stays under that cap
/// so it exercises the plain-timeout path.
#[test]
fn a_timed_out_call_returns_no_output_even_after_printing_some() {
    let mut supervised = spawn();
    // Print, then hang: output exists at the moment of the kill.
    let failure = call_failure(
        &mut supervised,
        r#"{"command": "printf partial-then-hang; sleep 30", "timeout_ms": 500}"#,
    )
    .expect_err("the command hangs and is killed at the deadline");

    assert_eq!(
        failure.code, -32021,
        "a plain timeout is the timeout code, not saturation: {:?}",
        failure.message
    );
    assert!(
        !failure.message.contains("partial-then-hang"),
        "and none of the pre-kill output is returned: {:?}",
        failure.message
    );

    // The plugin is still usable, and the discarded output did not
    // leak into the next call either.
    let out = call(
        &mut supervised,
        r#"{"command": "echo after", "timeout_ms": 5000}"#,
    )
    .expect("alive after the kill");
    assert_eq!(out, b"after\n", "no residue from the killed call");
}

/// A very long first non-blank output line stays **correlated**.
///
/// The doc used to say "the head is capped at 896 chars ... a longer
/// head downgrades the same way" - i.e. that an over-long head loses
/// its correlation and falls back to an uncorrelated `-32603`. It does
/// not: `head_line` runs every byte through `token_clean(.., 896)`,
/// which caps the length *and* maps the alphabet, so the reply never
/// reaches the frame layer's 1024-byte limit that would cause the
/// downgrade. Measured against a 20,000-char head: correlated
/// `-32020`, message 912 bytes.
#[test]
fn a_very_long_nonzero_exit_head_stays_correlated_and_bounded() {
    /// The frame layer's own predicate: failing it is exactly what an
    /// uncorrelated `-32603` fallback would mean.
    fn encodes_as_a_token(message: &str) -> bool {
        !message.is_empty()
            && message.len() <= 1024
            && message
                .bytes()
                .all(|b| (32..=126).contains(&b) && b != b'"' && b != b'\\')
    }

    let root = workspace("long-head");
    let script = root.join("long.sh");
    // One long non-blank line that is also hostile (quotes and a
    // backslash), so this pins length capping *and* alphabet
    // sanitizing together. An all-'x' line would still pass with the
    // sanitizer removed, because 'x' is already a legal token byte.
    let body = r#"q\"uote and back\slash "#;
    let long_line = body.repeat(1000);
    let mut script_body = String::from("#!/bin/sh\nprintf '%s\\n' '");
    script_body.push_str(&long_line.replace('\\', "\\\\").replace('\'', "'\\''"));
    script_body.push_str("'\nexit 9\n");
    std::fs::write(&script, script_body).expect("script written");

    let mut supervised = spawn();
    let failed = call_failure(
        &mut supervised,
        &format!(r#"{{"command": "sh {}"}}"#, script.display()),
    )
    .expect_err("nonzero exit fails");

    // Correlated, not the uncorrelated -32603 fallback.
    assert_eq!(
        failed.code, -32020,
        "a long head stays correlated: {}",
        failed.message
    );
    assert!(
        encodes_as_a_token(&failed.message),
        "the capped head still encodes as a single-line frame token: {} bytes",
        failed.message.len()
    );
    // The head itself is capped at 896; the remainder is the
    // `exit-status(9): ` prefix, so the message stays under 1024.
    let head = failed.message.trim_start_matches("exit-status(9): ").len();
    assert!(head <= 896, "the head is capped at 896 chars, got {head}");
    // The plugin survives and still serves the next call.
    assert!(
        call(&mut supervised, r#"{"command": "echo alive"}"#).is_ok(),
        "plugin usable after a long head"
    );
}

/// The command runs "with stdin `/dev/null`"
/// (`docs/design/shell-plugin-v0.md`), and nothing asserted it.
///
/// This is load-bearing for more than tidiness. If the child inherited
/// the plugin's stdin it would be reading the plugin protocol stream
/// — the host's requests — and a command could consume or block on it.
/// The claim had no fixture at all: `dev/null` appeared nowhere in
/// this suite.
///
/// The discriminating shape is a command that *reads* stdin. Against
/// `/dev/null` it sees EOF at once. Against an inherited stdin it
/// blocks - or worse, consumes the host's stream - and the call
/// answers `-32021`.
///
/// What is pinned is the observable contract, not the `Stdio` variant:
/// `Stdio::piped()` with the unused write end dropped behaves
/// identically and also passes, because the command still sees EOF. An
/// `inherit()` mutation fails. The property a caller depends on is
/// "the command's stdin is at EOF and is never the protocol stream",
/// and that is what this holds.
#[test]
fn a_command_reads_stdin_as_end_of_file_never_the_protocol_stream() {
    let root = workspace("stdin-eof");
    let mut supervised = spawn();

    // A read returns nothing, immediately.
    assert_eq!(
        call(
            &mut supervised,
            &format!(r#"{{"command": "cat", "workdir": "{}"}}"#, root.display()),
        )
        .map(|out| String::from_utf8_lossy(&out).into_owned()),
        Ok(String::new()),
        "cat sees EOF, not the plugin's protocol stream"
    );

    // Zero bytes are available to read.
    assert_eq!(
        call(
            &mut supervised,
            &format!(
                r#"{{"command": "cat | wc -c", "workdir": "{}"}}"#,
                root.display()
            )
        )
        .expect("byte count"),
        b"0\n".to_vec(),
        "there is nothing on the command's stdin"
    );

    // `read` fails rather than blocking, and yields an empty value.
    assert_eq!(
        call(
            &mut supervised,
            &format!(
                r#"{{"command": "read line; echo got=[$line]", "workdir": "{}"}}"#,
                root.display()
            )
        )
        .expect("read"),
        b"got=[]\n".to_vec(),
        "read hits EOF immediately"
    );

    // The discriminator: a command that reads to end-of-file must
    // *complete*, well inside a short deadline. With an inherited or
    // unclosed piped stdin this would block and answer -32021.
    let started = std::time::Instant::now();
    assert_eq!(
        call(
            &mut supervised,
            &format!(
                r#"{{"command": "cat > /dev/null; echo DONE", "timeout_ms": 700, "workdir": "{}"}}"#,
                root.display()
            )
        )
        .expect("a reading command must not hit the deadline"),
        b"DONE\n".to_vec(),
        "stdin is at EOF, so the read returns instead of blocking"
    );
    assert!(
        started.elapsed() < std::time::Duration::from_millis(600),
        "and it returns promptly, not at the 700ms deadline: {:?}",
        started.elapsed()
    );

    // The plugin itself is untouched: its own stdin still carries the
    // protocol, so later calls still work.
    assert_eq!(
        call(&mut supervised, r#"{"command": "echo alive"}"#).expect("later call"),
        b"alive\n".to_vec(),
        "the plugin's own stdin is unaffected"
    );
}

/// The command runs with the environment "inherited (documented, not
/// scrubbed)" (`docs/design/shell-plugin-v0.md`).
///
/// The word *documented* is doing real work in that sentence. Wisp's
/// credential handling keeps secrets in environment variables by
/// design (`provider.api_key_env`), so a command that inherits the
/// environment can see them. That is a stated risk, not an accident,
/// and nothing asserted it: `Command::new(SHELL)` is called with no
/// `env()` call at all, so inheritance is implicit and a future
/// "harmless hardening" edit could add a filter without any test
/// noticing.
///
/// No environment variable is set here. House style forbids mutating
/// process env in tests, and mutating it is racy under the parallel
/// test runner, so this pins inheritance against variables the host
/// already has.
///
/// What that covers, verified by mutation: `env_clear()` fails it, so
/// inheritance is held. What it does **not** cover: a scrubber that
/// removes variables by *name*. That mutation also passes, because
/// proving it would need a planted `*_KEY` variable and this suite may
/// not set one. The doc says so rather than implying full coverage.
#[test]
fn a_command_inherits_the_plugin_environment_unscrubbed() {
    let root = workspace("env-inherit");
    let mut supervised = spawn();
    let sh = |supervised: &mut Supervisor, command: &str| -> String {
        String::from_utf8(
            call(
                supervised,
                &format!(
                    r#"{{"command": "{command}", "workdir": "{}"}}"#,
                    root.display()
                ),
            )
            .unwrap_or_else(|code| panic!("{command:?} exited {code}")),
        )
        .expect("output is UTF-8")
        .trim()
        .to_string()
    };

    // PATH reaches the command with its real value, not a sanitised
    // one: the host's value survives the whole plugin -> shell hop.
    let host_path = std::env::var("PATH").expect("the host has a PATH");
    let seen_path = sh(&mut supervised, "printenv PATH");
    assert_eq!(
        seen_path, host_path,
        "the command sees the inherited PATH verbatim"
    );

    // HOME likewise.
    let host_home = std::env::var("HOME").expect("the host has a HOME");
    assert_eq!(
        sh(&mut supervised, "printenv HOME"),
        host_home,
        "HOME is inherited too"
    );

    // And the environment is not cleared or thinned: the child sees
    // the whole host environment, however large the host is. The old
    // absolute floor (>= 50) failed in minimal CI environments with
    // fewer than 50 host vars even though passthrough was correct;
    // the invariant is passthrough relative to the host, not size.
    let host_count = std::env::vars().count();
    let count: usize = sh(&mut supervised, "env | wc -l")
        .parse()
        .expect("wc -l prints a number");
    assert!(
        count >= host_count,
        "the whole environment is passed through, not an allowlist: {count} vars seen against {host_count} host vars"
    );
    // No PATH-segment comparison: the number of `:` entries in PATH
    // is unrelated to the number of environment variables (a NixOS
    // PATH alone has dozens of segments, so a 2-var host passing all
    // 31 vars through failed `count > segments` despite correct
    // passthrough). The PATH/HOME verbatim checks above plus the
    // host-relative count already prove inheritance.

    // A variable the host does not have is not fabricated, so this is
    // inheritance rather than a canned environment.
    assert_eq!(
        call(
            &mut supervised,
            &format!(
                r#"{{"command": "printenv WISP_DEFINITELY_NOT_SET_{}", "workdir": "{}"}}"#,
                std::process::id(),
                root.display()
            ),
        ),
        Err(-32020),
        "an absent variable stays absent rather than being invented"
    );

    // The plugin keeps working, and the command cannot reach the
    // plugin's own machinery through the environment.
    assert_eq!(sh(&mut supervised, "echo alive"), "alive");
}

/// `timeout_ms` is "integer `1..=300000`, default `30000`"
/// (`docs/design/shell-plugin-v0.md`), and only the rejecting side was
/// covered.
///
/// `malformed_and_bounds_map_to_taxonomy` checks `0` and `300001`. So an
/// off-by-one range - `2..=300000` or `1..=299999` - passes every
/// existing test, as does a default wired to the maximum, which would
/// hand a runaway command five minutes instead of thirty seconds.
///
/// The lower bound is asserted as "accepted, not refused" rather than
/// "completes": a 1 ms deadline may or may not finish a real command,
/// and the acceptance is the contract, the timing is not.
///
/// Scope, verified rather than assumed: the *range* is held by
/// behaviour - `2..=300000` and `1..=299999` both fail this. The
/// *default* is not: wiring `None` to `MAX_TIMEOUT_MS` still passes,
/// because telling a 30 s default from a 300 s one behaviourally means
/// waiting 30 s. The default is pinned as a constant only, which is
/// what the doc quotes anyway.
#[test]
fn bash_timeout_ms_honours_both_ends_of_its_range_and_its_default() {
    // The advertised values, which the doc quotes verbatim.
    assert_eq!(bash::DEFAULT_TIMEOUT_MS, 30_000, "documented default");
    assert_eq!(bash::MAX_TIMEOUT_MS, 300_000, "documented maximum");

    let root = workspace("timeout-bounds");
    let mut supervised = spawn();
    let run =
        |supervised: &mut Supervisor, params: &str| call(supervised, params).map_err(|code| code);

    // The upper bound is accepted, and a quick command completes well
    // inside it rather than being refused.
    assert_eq!(
        run(
            &mut supervised,
            &format!(
                r#"{{"command": "echo hi", "timeout_ms": 300000, "workdir": "{}"}}"#,
                root.display()
            ),
        ),
        Ok(b"hi\n".to_vec()),
        "the upper bound of the range is accepted"
    );

    // The lower bound is accepted too: it may time out on a real
    // command, but it must never be refused as malformed.
    let lower = run(
        &mut supervised,
        &format!(
            r#"{{"command": "echo hi", "timeout_ms": 1, "workdir": "{}"}}"#,
            root.display()
        ),
    );
    assert_ne!(
        lower.as_ref().err().copied(),
        Some(-32602),
        "timeout_ms 1 is inside the range and must be accepted: {lower:?}"
    );

    // Outside the range it is malformed, not a timeout - the plugin
    // must not appear to accept a deadline it will not honour.
    for outside in ["0", "300001", "999999999", "-1"] {
        assert_eq!(
            run(
                &mut supervised,
                &format!(
                    r#"{{"command": "echo hi", "timeout_ms": {outside}, "workdir": "{}"}}"#,
                    root.display()
                ),
            ),
            Err(-32602),
            "timeout_ms {outside} is outside the range"
        );
    }

    // Omitting it uses the default rather than an unbounded wait. A
    // quick command still completes, which is what distinguishes a
    // sane default from "no deadline at all".
    assert_eq!(
        run(
            &mut supervised,
            &format!(
                r#"{{"command": "echo hi", "workdir": "{}"}}"#,
                root.display()
            ),
        ),
        Ok(b"hi\n".to_vec()),
        "an omitted timeout_ms falls back to the default"
    );
}

/// An argv-exact spawn delivers an operand containing a space verbatim.
///
/// `run_command` hands its string to `/bin/sh -c`, which splits `my
/// plugins.tar.gz` into two words and `cat` then opens a file that does
/// not exist. The host that legitimately owns an operator-chosen path
/// (`wisp plugin add <bundle>`, scratch dirs) must not lose that operand,
/// so the argv runner — same deadline, same group kill, same output cap,
/// no shell — is what `install` uses for `tar` and the cargo build.
///
/// Both the workdir and the operand carry a space here, so the test
/// fails the moment either is re-parsed as shell text.
#[test]
fn an_argv_with_a_space_runs_verbatim_in_a_workdir_with_a_space() {
    let scratch = std::env::temp_dir().join(format!("wisp-bash-argv-{}", std::process::id()));
    let spaced = scratch.join("store dir");
    std::fs::create_dir_all(&spaced).expect("scratch dir");
    std::fs::write(spaced.join("my plugins.tar.gz"), b"payload").expect("fixture");

    let report = bash::run_argv_reporting(
        Path::new("cat"),
        &["my plugins.tar.gz"],
        Duration::from_secs(15),
        Some(&spaced),
        &bash::CancelState::new(),
    )
    .expect("cat a spaced operand inside a spaced workdir");

    assert_eq!(report.output, b"payload", "the operand survived verbatim");
    assert!(!report.saturated, "the listing was not killed at the cap");

    // The bound is shared, not waived for the argv path: a program that
    // never exits dies at the deadline instead of hanging the caller.
    let timed_out = bash::run_argv_reporting(
        Path::new("sh"),
        &["-c", "sleep 60"],
        Duration::from_millis(300),
        None,
        &bash::CancelState::new(),
    );
    assert!(
        timed_out.is_err(),
        "the argv runner keeps the deadline the shell runner has"
    );

    std::fs::remove_dir_all(&scratch).ok();
}

/// Discriminating proof that the gate blocks a recycled pid's group
/// signal, using a signal counter rather than an outcome probe.
///
/// The first version of this test probed the child with
/// `kill -0 -<pid>` and asserted `alive`. That probe cannot
/// discriminate: the test held the `Child` unreaped, so a wrongful
/// SIGKILL left a zombie that still answered `kill -0` with
/// `alive`. The counter is the discriminator the auditor asked for —
/// it counts *attempts* to signal the group, so a guard that lets
/// the signal through is caught even when the delivery finds
/// nothing.
///
/// The matrix is three cells: (1) a reaped child is not signalled
/// (counter stays 0), (2) a live child is signalled exactly once
/// (counter goes 0 to 1), (3) the pump's saturation kill is gated
/// too. Cells 1 and 3 fail without the guard; cell 2 proves the
/// test is not vacuous in the other direction.
#[test]
fn a_cancel_after_the_reaped_child_the_group_signal_is_not_attempted() {
    use bash::group_signals;

    // Cell 1: a reaped child must not have its group signalled.
    // The child is spawned, reaped by the test, and installed via
    // `install_reaped_child` — the state a raced waiter leaves
    // behind, where the pid is recyclable but the `Child` handle
    // is still installed.
    let cancel = bash::CancelState::new();
    let mut spent = std::process::Command::new("true")
        .process_group(0)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("sentinel spawns");
    let spent_pid = spent.id();
    let status = spent.wait().expect("sentinel reaps");
    assert!(status.success(), "the sentinel exits cleanly");
    // The pid only, with the reaped flag set — the shape a cancel
    // racing a waiter that already took the `Child` back out of the
    // shared mutex leaves behind. No `Child` is installed, so this
    // cell discriminates the flag fast path itself: with it removed
    // the None arm falls through to the pid-only `kill_group`.
    cancel.set_pid(spent_pid);
    cancel.mark_reaped();
    cancel.cancel();
    assert_eq!(
        group_signals(spent_pid),
        0,
        "a reaped child's group is never signalled; the counter is the \
         discriminator, because an outcome probe would see a zombie as alive"
    );

    // Cell 2: the same gate is not vacuous — a live child is
    // signalled exactly once, which is what makes cell 1 a real
    // assertion rather than a constant.
    // A fresh handle: cell 1's `cancel` is reaped by construction, and
    // cell 2 must exercise an *unreaped* child through the same gate.
    let cancel2 = bash::CancelState::new();
    let live = std::process::Command::new("sleep")
        .arg("30")
        .process_group(0)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("sleep spawns");
    let live_pid = live.id();
    cancel2.install_live_child(live, live_pid);
    cancel2.cancel();
    assert_eq!(
        group_signals(live_pid),
        1,
        "a live child's group is signalled once, so cell 1 is a real gate"
    );

    // Cell 3: the pre-reap `try_wait` gate itself, with the flag
    // deliberately left unset. A cancel that lands after the child
    // exited but before the waiter's `reaped` store — the window the
    // flag cannot cover — must still not signal, because the OS still
    // holds the pid inside `Child`. Installing the already-reaped
    // `Child` without `mark_reaped` reproduces that exact state: the
    // exit is visible to `try_wait` while the flag is silent, so this
    // cell fails if the `try_wait` check is removed even though the
    // flag path above stays green.
    let cancel3 = bash::CancelState::new();
    let mut spent3 = std::process::Command::new("true")
        .process_group(0)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("sentinel spawns");
    let spent_pid3 = spent3.id();
    let status = spent3.wait().expect("sentinel reaps");
    assert!(status.success(), "the sentinel exits cleanly");
    // `install_live_child`, not `install_reaped_child`: the `Child` is
    // installed and the pid is recorded, but `reaped` stays false.
    cancel3.install_live_child(spent3, spent_pid3);
    assert!(
        !cancel3.is_reaped(),
        "cell 3 must exercise the try_wait gate, not the flag gate"
    );
    cancel3.cancel();
    assert_eq!(
        group_signals(spent_pid3),
        0,
        "an exited child whose reaped flag has not been stored yet still \
         has its pid held by the OS, so its group id must not be signalled"
    );
}

/// A symlinked workdir resolves to its target: canonicalizing at
/// check time must not reject legitimate links, and the held spawn
/// lands in the link target rather than failing on the link.
#[cfg(unix)]
#[test]
fn symlinked_workdir_runs_in_target() {
    let mut supervised = spawn();
    let root = workspace("linkdir");
    let target = root.join("real");
    std::fs::create_dir_all(&target).unwrap();
    std::os::unix::fs::symlink(&target, root.join("link")).unwrap();
    let out = call(
        &mut supervised,
        &format!(
            r#"{{"command": "pwd", "workdir": "{}"}}"#,
            root.join("link").display()
        ),
    )
    .expect("symlinked workdir works");
    let canonical = std::fs::canonicalize(&target).unwrap();
    assert_eq!(out, format!("{}\n", canonical.display()).into_bytes());
    let _ = std::fs::remove_dir_all(&root);
}
