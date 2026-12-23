//! Subprocess supervision against real fixture processes: crash,
//! hang, malformed output, and shutdown fixtures must all preserve host
//! responsiveness. No test sleeps: every wait is a supervisor-side
//! deadline or grace window, and outcomes never depend on timing — only
//! a slow machine makes them later, never different.
use corelib::ids::PluginId;
use std::path::PathBuf;
use std::time::Duration;
use supervise::{SuperviseConfig, SuperviseError, Supervisor};

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_fixture-plugin"))
}

fn pid(name: &str) -> PluginId {
    PluginId::new(name).unwrap()
}

fn test_config() -> SuperviseConfig {
    SuperviseConfig {
        handshake_deadline: Duration::from_secs(2),
        shutdown_grace: Duration::from_secs(1),
        stderr_cap_bytes: 4096,
        max_restarts: 2,
        restart_base: Duration::ZERO,
        restart_max: Duration::ZERO,
    }
}

fn supervisor() -> Supervisor {
    Supervisor::new(test_config())
}

fn args(mode: &str) -> Vec<String> {
    vec![mode.to_string()]
}

fn args1(mode: &str, extra: &str) -> Vec<String> {
    vec![mode.to_string(), extra.to_string()]
}

#[test]
fn activation_is_explicit_and_roundtrip_echoes() {
    let bin = fixture();
    let mut supervised = supervisor();
    // Relative programs are refused before any process exists.
    let err = supervised
        .spawn(
            pid("p-rel"),
            std::path::Path::new("fixture-plugin"),
            &args("ok"),
        )
        .unwrap_err();
    assert_eq!(
        err,
        SuperviseError::AbsolutePathRequired {
            plugin: pid("p-rel"),
            program: "fixture-plugin".to_string(),
        }
    );
    assert!(supervised.is_empty());
    // A healthy plugin handshakes and echoes.
    supervised.spawn(pid("p-ok"), &bin, &args("ok")).unwrap();
    let reply = supervised
        .call(
            &pid("p-ok"),
            "tool/echo",
            &[1, 2, 3],
            Duration::from_secs(2),
        )
        .unwrap();
    assert_eq!(reply, Ok(vec![1, 2, 3]));
    // Plugin error responses are outcomes: the child stays registered.
    let failure = supervised
        .call(&pid("p-ok"), "tool/nope", &[], Duration::from_secs(2))
        .unwrap();
    let error = failure.expect_err("unknown method must fail the call, not the child");
    assert_eq!(error.code, -32601);
    assert!(supervised.is_running(&pid("p-ok")));
    // Locally invalid calls never touch the child.
    let err = supervised
        .call(&pid("p-ok"), "", &[], Duration::from_secs(2))
        .unwrap_err();
    assert!(matches!(err, SuperviseError::InvalidCall { .. }));
    assert!(supervised.is_running(&pid("p-ok")));
    let report = supervised.shutdown_plugin(&pid("p-ok"));
    assert!(report.was_running && report.reaped);
}

#[test]
fn crash_reports_status_and_host_survives() {
    let bin = fixture();
    let mut supervised = supervisor();
    supervised
        .spawn(pid("p-crash"), &bin, &args1("exit-on-call", "7"))
        .unwrap();
    let err = supervised
        .call(&pid("p-crash"), "tool/echo", &[9], Duration::from_secs(2))
        .unwrap_err();
    match &err {
        SuperviseError::ExitedDuringCall { plugin, status, .. } => {
            assert_eq!(plugin, &pid("p-crash"));
            assert_eq!(*status, Some(7));
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert!(err.to_string().contains("p-crash"));
    assert!(!supervised.is_running(&pid("p-crash")));
    // The dead entry is already gone: shutdown stays total.
    let report = supervised.shutdown_plugin(&pid("p-crash"));
    assert!(!report.was_running);
    // Host responsiveness: a fresh plugin activates and serves.
    supervised.spawn(pid("p-next"), &bin, &args("ok")).unwrap();
    let reply = supervised
        .call(&pid("p-next"), "tool/echo", &[5], Duration::from_secs(2))
        .unwrap();
    assert_eq!(reply, Ok(vec![5]));
    supervised.shutdown_all();
}

#[test]
fn hang_hits_handshake_deadline() {
    let bin = fixture();
    let mut supervised = supervisor();
    let err = supervised
        .spawn(pid("p-hang"), &bin, &args("hang-handshake"))
        .unwrap_err();
    match &err {
        SuperviseError::HandshakeTimeout { plugin, after, .. } => {
            assert_eq!(plugin, &pid("p-hang"));
            // Tracks `test_config().handshake_deadline`, raised to 2s
            // so this fixture does not depend on a loaded host
            // scheduling the handshake inside 300ms.
            assert_eq!(*after, Duration::from_secs(2));
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert!(err.to_string().starts_with("plugin p-hang:"));
    assert!(!supervised.is_running(&pid("p-hang")));
    // The hung child was killed: the host immediately serves another.
    supervised.spawn(pid("p-ok"), &bin, &args("ok")).unwrap();
    supervised.shutdown_all();
}

#[test]
fn hang_call_hits_deadline_and_kills() {
    let bin = fixture();
    let mut supervised = supervisor();
    supervised
        .spawn(pid("p-hang"), &bin, &args("hang-call"))
        .unwrap();
    let err = supervised
        .call(
            &pid("p-hang"),
            "tool/echo",
            &[1],
            Duration::from_millis(300),
        )
        .unwrap_err();
    match &err {
        SuperviseError::CallTimeout {
            plugin, id, after, ..
        } => {
            assert_eq!(plugin, &pid("p-hang"));
            assert_eq!(id, "c-1");
            assert_eq!(*after, Duration::from_millis(300));
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert!(!supervised.is_running(&pid("p-hang")));
    supervised.shutdown_all();
}

#[test]
fn call_write_obeys_deadline_when_child_stops_draining_stdin() {
    let bin = fixture();
    let mut supervised = supervisor();
    supervised
        .spawn(pid("p-nowrite"), &bin, &args("no-read-call"))
        .unwrap();
    let err = supervised
        .call(
            &pid("p-nowrite"),
            "tool/echo",
            &vec![b'x'; 512 * 1024],
            Duration::from_millis(100),
        )
        .unwrap_err();
    assert!(
        matches!(err, SuperviseError::CallTimeout { .. }),
        "write must be bounded: {err:?}"
    );
    assert!(!supervised.is_running(&pid("p-nowrite")));
    supervised.shutdown_all();
}

#[test]
fn malformed_output_kills_and_reports() {
    let bin = fixture();
    let mut supervised = supervisor();
    let err = supervised
        .spawn(pid("p-garbage"), &bin, &args("garbage"))
        .unwrap_err();
    match &err {
        SuperviseError::HandshakeRejected { plugin, reason, .. } => {
            assert_eq!(plugin, &pid("p-garbage"));
            assert!(!reason.is_empty());
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert!(!supervised.is_running(&pid("p-garbage")));
    assert!(supervised.is_empty());
}

#[test]
fn stderr_flood_stays_bounded_on_a_live_child() {
    let bin = fixture();
    let mut supervised = supervisor();
    supervised
        .spawn(pid("p-flood"), &bin, &args("stderr-flood"))
        .unwrap();
    let reply = supervised
        .call(&pid("p-flood"), "tool/echo", &[8], Duration::from_secs(2))
        .unwrap();
    assert_eq!(reply, Ok(vec![8]));
    let (tail, truncated) = supervised.stderr_tail(&pid("p-flood")).unwrap();
    assert!(tail.len() <= 4096, "tail grew past the cap: {}", tail.len());
    assert!(truncated, "1 MiB of flood must truncate a 4 KiB ring");
    assert!(tail.iter().all(|&b| b == b'n'));
    supervised.shutdown_all();
}

#[test]
fn restart_budget_exhausts_deterministically() {
    let bin = fixture();
    let mut supervised = supervisor();
    let err = supervised
        .spawn_supervised(pid("p-flap"), &bin, &args1("exit-early", "3"))
        .unwrap_err();
    match &err {
        SuperviseError::RestartBudgetExhausted {
            plugin,
            attempts,
            last,
        } => {
            assert_eq!(plugin, &pid("p-flap"));
            // One initial spawn plus two bounded restarts.
            assert_eq!(*attempts, 3);
            match last.as_ref() {
                SuperviseError::ExitedDuringHandshake { status, .. } => {
                    assert_eq!(*status, Some(3));
                }
                other => panic!("unexpected last error: {other:?}"),
            }
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert!(!supervised.is_running(&pid("p-flap")));
}

#[test]
fn shutdown_reaps_cooperative_and_kills_stubborn() {
    let bin = fixture();
    let mut supervised = supervisor();
    supervised
        .spawn(pid("p-clean"), &bin, &args("exit-on-eof"))
        .unwrap();
    supervised
        .spawn(pid("p-stubborn"), &bin, &args("ignore-eof"))
        .unwrap();
    let clean = supervised.shutdown_plugin(&pid("p-clean"));
    assert!(clean.was_running);
    assert!(clean.graceful, "EOF-respecting child must exit cleanly");
    assert_eq!(clean.status, Some(0));
    assert!(!clean.killed);
    assert!(clean.reaped);
    let stubborn = supervised.shutdown_plugin(&pid("p-stubborn"));
    assert!(stubborn.was_running);
    assert!(!stubborn.graceful);
    assert!(stubborn.killed, "parked child must be killed after grace");
    assert!(stubborn.reaped);
    // Idempotent: the entry is gone.
    let again = supervised.shutdown_plugin(&pid("p-stubborn"));
    assert!(!again.was_running);
    assert!(supervised.is_empty());
}

#[test]
fn oversize_reply_kills_without_truncation() {
    let bin = fixture();
    let mut supervised = supervisor();
    supervised
        .spawn(pid("p-big"), &bin, &args("oversize-reply"))
        .unwrap();
    let err = supervised
        .call(&pid("p-big"), "tool/echo", &[1], Duration::from_secs(5))
        .unwrap_err();
    match &err {
        SuperviseError::CallOutputLimit { plugin, id, .. } => {
            assert_eq!(plugin, &pid("p-big"));
            assert_eq!(id, "c-1");
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert!(!supervised.is_running(&pid("p-big")));
    supervised.shutdown_all();
}

/// A supervised plugin's descendants must die with it. This crate did not
/// put the child in its own process group, so `shutdown_all` (and a call
/// timeout, and `Drop`) killed only the direct child: anything the plugin
/// forked kept running with the user's uid, environment, and file
/// descriptors, while the architecture doc claimed descendant-aware kill.
#[cfg(unix)]
/// A plugin that reports a failure has not ended its lifetime.
///
/// The contract says error responses "are ordinary outcomes, not
/// supervision failures: the child stays registered" -- and nothing
/// showed it, because the only fixture that emitted an error result also
/// exited immediately afterwards. That left the rule indistinguishable
/// from the alternative: `PluginFailure` and a fatal framing fault are
/// both errors, and routing the first through the same kill-reap-remove
/// path as the second would tear down the session's plugin on every
/// ordinary refused tool call, silently, with the host still healthy.
///
/// So the fixture plugin fails its first call and then stays alive to
/// answer the next one, and the host must still be holding that child.
#[test]
fn a_plugin_error_is_an_outcome_and_the_child_stays_registered() {
    let bin = fixture();
    let mut supervised = supervisor();
    supervised
        .spawn(pid("p-fail"), &bin, &args("fail-then-ok"))
        .unwrap();
    assert!(
        supervised.is_running(&pid("p-fail")),
        "the plugin is registered after its handshake"
    );

    // The failure is reported to the caller, code and message intact.
    let failure = supervised
        .call(
            &pid("p-fail"),
            "tool/echo",
            b"first",
            Duration::from_secs(5),
        )
        .expect("the call is answered")
        .expect_err("the plugin refused it");
    assert_eq!(
        failure.code, -32_001,
        "the plugin's own code survives: {failure:?}"
    );
    assert!(failure.message.contains("tool refused"), "{failure:?}");

    // And the child is still there: still running, still registered, and
    // still answering calls.
    assert!(
        supervised.is_running(&pid("p-fail")),
        "a refused call is not a supervision failure: the child stays registered"
    );
    let reply = supervised
        .call(
            &pid("p-fail"),
            "tool/echo",
            b"second",
            Duration::from_secs(5),
        )
        .expect("the same child answers the next call")
        .expect("and this one succeeds");
    assert_eq!(
        reply,
        b"second".to_vec(),
        "the surviving child works normally"
    );

    // Shutdown still owns it, which is the other half: not reaped early,
    // not leaked.
    let report = supervised.shutdown_plugin(&pid("p-fail"));
    assert!(
        report.was_running,
        "the child the plugin failed on was still running to be shut down"
    );
}

/// An error frame that violates the frozen token rule settles its
/// call as a per-call failure; the connection survives. The
/// fixture answers its first call with raw bytes whose message
/// carries a control character (encoded `\n`), the framing rules
/// refuse it, and the host reports it as a CallFailure, still
/// holding the same live child for the next call.
#[test]
fn an_invalid_error_frame_settles_one_call_and_the_child_survives() {
    let bin = fixture();
    let mut supervised = supervisor();
    supervised
        .spawn(pid("p-baderr"), &bin, &args("bad-error-then-ok"))
        .unwrap();
    assert!(
        supervised.is_running(&pid("p-baderr")),
        "the plugin is registered after its handshake"
    );

    // The invalid error frame is not a valid frame, but it is this
    // call's answer: the host must report a per-call failure, not
    // tear down the connection over it.
    let failure = supervised
        .call(
            &pid("p-baderr"),
            "tool/echo",
            b"first",
            Duration::from_secs(5),
        )
        .expect("the call is answered")
        .expect_err("the plugin's bad error settles the call as a failure");
    assert_eq!(
        failure.code, -32_000,
        "the plugin's code survives: {failure:?}"
    );
    assert!(
        failure.message.contains("invalid error frame"),
        "the synthesized message names the non-conforming frame: {failure:?}"
    );

    // And the connection is exactly as healthy as before:
    // same child, still answering normally.
    assert!(
        supervised.is_running(&pid("p-baderr")),
        "a bad error frame is not a supervision failure: the child stays registered"
    );
    let reply = supervised
        .call(
            &pid("p-baderr"),
            "tool/echo",
            b"second",
            Duration::from_secs(5),
        )
        .expect("the same child answers the next call")
        .expect("and this one succeeds");
    assert_eq!(
        reply,
        b"second".to_vec(),
        "the surviving child works normally"
    );

    let report = supervised.shutdown_plugin(&pid("p-baderr"));
    assert!(
        report.was_running,
        "the child the bad frame arrived on was still running to be shut down"
    );
}

#[test]
fn shutdown_kills_the_plugins_whole_process_group() {
    let bin = fixture();
    let record = std::env::temp_dir().join(format!(
        "wisp-supervise-fork-{}-{}.pid",
        std::process::id(),
        "group"
    ));
    let _ = std::fs::remove_file(&record);
    let mut supervised = supervisor();
    supervised
        .spawn(
            pid("p-fork"),
            &bin,
            &args1("fork-park", &record.to_string_lossy()),
        )
        .unwrap();
    let grandchild = std::fs::read_to_string(&record)
        .expect("the fixture recorded its grandchild pid")
        .trim()
        .to_string();
    assert!(!grandchild.is_empty(), "a grandchild pid was recorded");
    assert!(
        alive(&grandchild),
        "the grandchild runs while the plugin does"
    );

    supervised.shutdown_all();

    // Bounded reap watch: `yield_now`, never a sleep. A zombie or an absent
    // /proc entry both prove the group kill landed.
    let start = std::time::Instant::now();
    while alive(&grandchild) {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "the grandchild died with the plugin's process group"
        );
        std::thread::yield_now();
    }
    let _ = std::fs::remove_file(&record);
}

/// A pid that is gone (or a zombie awaiting init) counts as cleaned.
#[cfg(unix)]
fn alive(pid: &str) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(_) => false,
        Ok(stat) => !stat
            .rsplit(')')
            .next()
            .is_some_and(|tail| tail.trim_start().starts_with('Z')),
    }
}

/// Waits, without sleeping, for `predicate` to hold. Every wait in this
/// suite is a bounded spin: a slow machine makes it later, never
/// different.
#[cfg(unix)]
fn wait_for(what: &str, mut predicate: impl FnMut() -> bool) {
    let start = std::time::Instant::now();
    while !predicate() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "timed out waiting for {what}"
        );
        std::thread::yield_now();
    }
}

/// The platform-limits section says escalation "kills the whole process
/// group, not just the direct child", so "a plugin that double-forks
/// does *not* detach grandchildren beyond reach: they die with the
/// plugin, and a finished fan-out leaves no descendant behind".
///
/// That is true of the *escalation* path, and only of it. `shutdown_plugin`
/// closes stdin, waits the grace, and takes the kill path **only** when
/// the child is still running; a plugin that exits on stdin EOF is
/// reaped gracefully and its group is never signalled. So a
/// double-forking plugin that *finishes* leaves its grandchildren running
/// with the user's uid, environment, and descriptors — the exact
/// outcome the sentence denies.
///
/// `shutdown_kills_the_plugins_whole_process_group` proves the other
/// branch, and nothing pinned this one: the doc claimed a guarantee
/// whose false half was invisible. Both halves are asserted here and
/// there, which is what makes the corrected sentence true.
#[cfg(unix)]
#[test]
fn a_cooperatively_exiting_plugin_leaves_its_orphan_descendant_running() {
    let bin = fixture();
    let record = std::env::temp_dir().join(format!(
        "wisp-supervise-fork-{}-{}.pid",
        std::process::id(),
        "cooperative"
    ));
    let _ = std::fs::remove_file(&record);
    let mut supervised = supervisor();
    supervised
        .spawn(
            pid("p-coop"),
            &bin,
            &args1("fork-exit-on-eof", &record.to_string_lossy()),
        )
        .expect("the fixture handshakes before it waits for EOF");
    let pids = std::fs::read_to_string(&record).expect("the fixture recorded its pids");
    let mut recorded = pids.split_whitespace();
    let grandchild = recorded.next().expect("a grandchild pid").to_string();
    let plugin = recorded.next().expect("the fixture's own pid").to_string();
    assert!(
        alive(&grandchild),
        "the grandchild runs while the plugin does"
    );

    let reports = supervised.shutdown_all();
    let report = reports
        .iter()
        .find(|report| report.plugin == pid("p-coop"))
        .expect("one report per child");
    assert!(report.graceful, "the plugin left on stdin EOF: {report:?}");
    assert!(
        !report.killed,
        "so no kill path ran, and no group was signalled"
    );
    assert!(report.reaped, "and the host still reaped it: {report:?}");
    // The plugin is gone; its grandchild is not, because the group was
    // never signalled. An unconditional group kill would end it here,
    // which is why the assertion is not vacuous.
    wait_for("the plugin to be reaped", || !alive(&plugin));
    assert!(
        alive(&grandchild),
        "a descendant of a plugin that exited first survives shutdown: the \
         group guarantee holds on the kill path, not the graceful one"
    );

    // Cleanup: this grandchild is the point of the test, so the test
    // removes it. Nothing in the supervisor will.
    let _ = std::process::Command::new("kill")
        .args(["-KILL", &grandchild])
        .status();
    wait_for("the grandchild to be cleaned up", || !alive(&grandchild));
    let _ = std::fs::remove_file(&record);
}

/// The stderr ring is a **last-N-bytes** ring with a truncation flag
/// that is inclusive at the cap.
///
/// `stderr_flood_stays_bounded_on_a_live_child` proves the tail stays
/// bounded and that a flood sets the flag, but it floods 1 MiB of
/// `'n'` into a 4 KiB ring. Uniform bytes make first-N and last-N
/// literally indistinguishable, so the property the doc names - *last*
/// N - was never actually asserted. It also never used the default
/// cap: every fixture overrides it to 4096, so the documented 64 KiB
/// default was untested.
///
/// Keeping the tail is what makes the ring useful for diagnosis. A
/// child that floods and then fails writes its error last; a
/// first-N ring would show the flood and drop the error.
#[test]
fn the_stderr_ring_keeps_the_tail_and_flags_truncation_only_when_bytes_are_dropped() {
    let default_cap = SuperviseConfig::default().stderr_cap_bytes;
    assert_eq!(
        default_cap,
        64 * 1024,
        "the documented default cap is the one exercised here"
    );
    let bin = fixture();

    // `counting(n)` is the payload the fixture writes: byte i is
    // `i % 251`, so the offset of any retained byte is recoverable.
    let counting = |n: usize| -> Vec<u8> { (0..n).map(|i| (i % 251) as u8).collect() };
    // `stderr_tail` is a *snapshot*: the drain thread updates the ring
    // asynchronously, so reading it the instant a correlated call
    // returns can observe fewer bytes than the child has written. An
    // earlier version of this fixture did exactly that and flaked once
    // under host load with an empty tail. Wait for the expected length
    // instead, bounded so a genuine failure still reports.
    let tail_of = |supervised: &mut Supervisor, name: &str, n: usize| -> (Vec<u8>, bool) {
        supervised
            .spawn(pid(name), &bin, &args1("stderr-exact", &n.to_string()))
            .expect("spawns");
        let _ = supervised.call(&pid(name), "tool/echo", &[8], Duration::from_secs(2));
        let want = n.min(default_cap);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let (bytes, truncated) = supervised.stderr_tail(&pid(name)).expect("tail");
            if bytes.len() == want || std::time::Instant::now() >= deadline {
                return (bytes, truncated);
            }
            std::thread::yield_now();
        }
    };

    // Exactly the cap: everything is kept and nothing was dropped, so
    // the flag stays false. The cap is inclusive.
    let mut supervised = Supervisor::new(SuperviseConfig::default());
    let (tail, truncated) = tail_of(&mut supervised, "p-at-cap", default_cap);
    assert_eq!(
        tail.len(),
        default_cap,
        "a payload of exactly the cap is kept whole"
    );
    assert!(
        !truncated,
        "nothing was dropped, so the truncation flag must stay false"
    );
    assert_eq!(tail, counting(default_cap), "and it is the whole payload");
    supervised.shutdown_all();

    // One byte over: the ring drops from the front, so what survives
    // is the *tail*, and the flag is set.
    let mut supervised = Supervisor::new(SuperviseConfig::default());
    let (tail, truncated) = tail_of(&mut supervised, "p-over-cap", default_cap + 1);
    assert_eq!(tail.len(), default_cap, "the ring never exceeds its cap");
    assert!(truncated, "one dropped byte sets the flag");
    let expected = counting(default_cap + 1);
    let expected_tail = &expected[1..];
    assert_eq!(
        tail, expected_tail,
        "the ring keeps the last N bytes, not the first N"
    );
    assert_ne!(
        tail,
        &counting(default_cap)[..],
        "which a first-N ring would have produced"
    );
    supervised.shutdown_all();

    // Several caps' worth: still exactly the tail, still bounded.
    let mut supervised = Supervisor::new(SuperviseConfig::default());
    let (tail, truncated) = tail_of(&mut supervised, "p-far-over", 4 * default_cap);
    assert_eq!(tail.len(), default_cap, "four caps in, one cap held");
    assert!(truncated, "and the flag stays set");
    let expected = counting(4 * default_cap);
    assert_eq!(tail, &expected[3 * default_cap..], "the newest bytes win");
    supervised.shutdown_all();
}

/// A chatty child backs up on its own full pipe, never on host memory
/// (`docs/design/subprocess-supervision-v0.md`).
///
/// The frame channel is a `sync_channel(PUMP_CHANNEL_BOUND)` and the
/// pump uses a **blocking** `send`, so a child that outruns the host
/// is throttled at its own stdout pipe and every frame it writes is
/// eventually delivered. Nothing asserted that.
///
/// The alternative implementation - `try_send`, dropping frames when
/// the channel is full - is not merely slower: it drops the child's
/// *response* frame, so the correlated call never arrives and the call
/// times out. That is data loss, not backpressure, and it is what this
/// test distinguishes. A burst well past the documented bound of 16
/// frames is the case that separates them.
#[test]
fn a_burst_of_frames_pressures_the_child_and_never_the_host() {
    let bin = fixture();

    // 8 frames fits inside the 16-frame bound, so it is the control:
    // both implementations pass, which is why a small burst cannot
    // tell them apart.
    // 64 and 512 are past the bound. With blocking sends they all
    // arrive; with drop-on-full the response is lost.
    for frames in [8usize, 64, 512] {
        let mut supervised = supervisor();
        supervised
            .spawn(
                pid("p-burst"),
                &bin,
                &args1("burst-notify", &frames.to_string()),
            )
            .expect("the burst fixture spawns");
        // The host reads nothing while the burst lands; the pump must
        // block rather than buffer, and the child's pipe must fill.
        let reply = supervised
            .call(&pid("p-burst"), "tool/echo", &[7], Duration::from_secs(5))
            .unwrap_or_else(|error| panic!("{frames} frames: transport failed: {error}"));
        assert_eq!(
            reply,
            Ok(vec![7]),
            "{frames} frames: the call still completes, so no frame was dropped"
        );
        supervised.shutdown_all();
    }

    // And the child is still usable afterwards - backpressure is not
    // a one-way ratchet that degrades the connection.
    let mut supervised = supervisor();
    supervised
        .spawn(pid("p-burst"), &bin, &args1("burst-notify", "256"))
        .expect("spawns");
    for round in 0..3u8 {
        let reply = supervised
            .call(
                &pid("p-burst"),
                "tool/echo",
                &[round],
                Duration::from_secs(5),
            )
            .expect("a pressured child still answers");
        assert_eq!(reply, Ok(vec![round]), "round {round} answered");
    }
    supervised.shutdown_all();
}

/// Shutting down a plugin that is not running reports "nothing
/// happened", in every field.
///
/// `docs/design/subprocess-supervision-v0.md` says `shutdown_plugin`
/// is idempotent and that unknown ids report `was_running: false`,
/// and that the report states `graceful`, the status when known,
/// whether kill was used, and that the child was reaped. The existing
/// fixtures check `was_running` alone (twice: after a crash, and again
/// after a shutdown). The other four fields were asserted nowhere.
///
/// That matters because `reaped` is the field a caller would read to
/// decide whether a zombie is outstanding. For an id that never ran,
/// `reaped` must be **false** - nothing was reaped - and a "harmless"
/// edit making it unconditionally true would report a reap that never
/// happened. The whole report is the falsifiable claim.
///
/// No process is started and no deadline is involved: this is a
/// registry lookup, so it holds regardless of host load.
#[test]
fn shutting_down_an_unregistered_plugin_reports_nothing_happened() {
    let mut supervised = supervisor();
    let unknown = pid("p-never-ran");

    let report = supervised.shutdown_plugin(&unknown);
    assert_eq!(
        report.plugin, unknown,
        "the report names the plugin it was asked about"
    );
    assert!(!report.was_running, "no child was registered for this id");
    // The rest of the record is a complete negative, not a partial
    // success. `reaped: false` is the load-bearing one.
    assert!(
        !report.graceful,
        "nothing exited during a grace window that never began"
    );
    assert_eq!(report.status, None, "there is no exit status to report");
    assert!(!report.killed, "nothing was killed");
    assert!(
        !report.reaped,
        "nothing was reaped: reporting `reaped` here would claim a reap \
         that never happened and hide an outstanding zombie"
    );

    // The registry is untouched, so the same answer comes back every
    // time: this is what idempotent means here.
    let again = supervised.shutdown_plugin(&unknown);
    assert_eq!(
        again, report,
        "a repeated shutdown returns the identical negative report"
    );
    assert!(supervised.is_empty(), "and registers nothing");
    assert!(!supervised.is_running(&unknown));

    // `shutdown_all` over an empty registry yields no reports rather
    // than synthesising one per unknown.
    assert!(
        supervised.shutdown_all().is_empty(),
        "no children means no reports"
    );
}

#[test]
fn a_child_env_pair_layers_onto_the_inherited_host_environment() {
    let bin = fixture();
    let inherited = "PATH";
    let stamped = "WISP_SUPERVISE_CHILD_ENV_PROBE";
    let record = std::env::temp_dir().join(format!(
        "wisp-supervise-env-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos()
    ));
    let mut supervised = Supervisor::new(test_config()).with_child_env(stamped, "set-by-the-host");
    let child_args = vec![
        "record-env".to_string(),
        record.display().to_string(),
        inherited.to_string(),
        stamped.to_string(),
    ];
    supervised.spawn(pid("p-env"), &bin, &child_args).unwrap();
    // The child records and exits, so the handshake already proved it ran.
    supervised.shutdown_all();
    let seen = std::fs::read_to_string(&record).expect("the child recorded its environment");
    let mut lines = seen.lines();
    let inherited_seen = lines.next().unwrap_or_default();
    let stamped_seen = lines.next().unwrap_or_default();
    assert!(
        !inherited_seen.is_empty(),
        "the inherited host environment still reaches the child: {inherited_seen:?}"
    );
    assert_eq!(
        stamped_seen, "set-by-the-host",
        "the host's pair is layered on top of it"
    );
    let _ = std::fs::remove_file(&record);
}

/// A control that counts the yields the wait hands back and stops the
/// call when asked to.
struct CountingControl {
    yields: usize,
    stop_after: Option<usize>,
}

impl supervise::CallControl for CountingControl {
    fn on_yield(&mut self) -> bool {
        self.yields += 1;
        self.stop_after.is_some_and(|limit| self.yields >= limit)
    }
}

/// A silent child must hand the turn back while the deadline still has
/// room left.
///
/// The fixture never answers a call, so the wait has nothing but polls
/// to do. The caller is asked on every one of them: a wait that held
/// the turn for the whole deadline would never ask, and the surface
/// would sit on one frame for the whole call.
#[test]
fn a_silent_child_hands_the_turn_back_before_the_deadline() {
    let bin = fixture();
    let mut supervised = supervisor();
    supervised
        .spawn(pid("p-hang"), &bin, &args("hang-call"))
        .unwrap();
    let mut control = CountingControl {
        yields: 0,
        stop_after: None,
    };
    let err = supervised
        .call_with_control(
            &pid("p-hang"),
            "tool/echo",
            &[],
            Duration::from_secs(2),
            &mut control,
        )
        .expect_err("the fixture never answers a call");
    assert!(
        matches!(err, SuperviseError::CallTimeout { .. }),
        "the deadline still ends the call: {err:?}"
    );
    assert!(
        control.yields >= 1,
        "a silent child must hand the turn back before the deadline"
    );
}

/// A running call can be cancelled before it ends.
///
/// The stop arrives through the same yield that keeps the frame live,
/// so a call that would otherwise wait out its whole deadline stops
/// when the caller says so. The child is retired with it: the call's
/// effects are unknown, exactly as they are for a timeout.
#[test]
fn a_running_call_is_cancelled_before_it_ends() {
    let bin = fixture();
    let mut supervised = supervisor();
    supervised
        .spawn(pid("p-hang"), &bin, &args("hang-call"))
        .unwrap();
    let mut control = CountingControl {
        yields: 0,
        stop_after: Some(1),
    };
    let started = std::time::Instant::now();
    let err = supervised
        .call_with_control(
            &pid("p-hang"),
            "tool/echo",
            &[],
            Duration::from_secs(30),
            &mut control,
        )
        .expect_err("the caller stopped the call");
    let elapsed = started.elapsed();
    assert!(
        matches!(
            err,
            SuperviseError::CallCancelled {
                ref plugin,
                ref id,
                ..
            } if plugin == &pid("p-hang") && id == "c-1"
        ),
        "the call ends as cancelled, not as a timeout: {err:?}"
    );
    assert!(
        elapsed < Duration::from_secs(30),
        "the call must end before its deadline, not at it: {elapsed:?}"
    );
    assert!(
        !supervised.is_running(&pid("p-hang")),
        "a cancelled call retires the child"
    );
}

/// The wait still answers: a child that replies is not disturbed by the
/// yield.
#[test]
fn a_child_that_answers_is_not_disturbed_by_the_yield() {
    let bin = fixture();
    let mut supervised = supervisor();
    supervised.spawn(pid("p-ok"), &bin, &args("ok")).unwrap();
    let mut control = CountingControl {
        yields: 0,
        stop_after: Some(1),
    };
    let reply = supervised
        .call_with_control(
            &pid("p-ok"),
            "tool/echo",
            &[7, 8, 9],
            Duration::from_secs(2),
            &mut control,
        )
        .expect("the call answers");
    assert_eq!(reply, Ok(vec![7, 8, 9]));
    assert!(
        supervised.is_running(&pid("p-ok")),
        "a call that answered keeps its child"
    );
}

/// Dropping a supervisor reaps the children it kills.
///
/// `Drop` used to `kill()` then `try_wait()` once. `try_wait`
/// immediately after `SIGKILL` normally returns `Ok(None)` — the child
/// has not been reparented yet — so nobody reaped it and it stayed a
/// zombie charged to this process for the life of the test binary.
///
/// The assertion counts zombies whose PARENT is this process, because
/// that is the only set this process can reap. A grandchild the fixture
/// forked is reparented away when its parent dies, so waiting on it
/// would assert something the test cannot control.
#[cfg(target_os = "linux")]
#[test]
fn dropping_a_supervisor_reaps_the_children_it_kills() {
    /// Pids whose parent is this process and whose state is `Z`.
    fn own_zombies() -> Vec<u32> {
        let me = std::process::id();
        let mut found = Vec::new();
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return found;
        };
        for entry in entries.flatten() {
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|n| n.parse::<u32>().ok())
            else {
                continue;
            };
            let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
                continue;
            };
            // Field order after the parenthesised command: state, ppid.
            let Some(tail) = stat.rsplit(')').next() else {
                continue;
            };
            let mut fields = tail.split_whitespace();
            let state = fields.next().unwrap_or("");
            let ppid = fields.next().and_then(|f| f.parse::<u32>().ok());
            if state == "Z" && ppid == Some(me) {
                found.push(pid);
            }
        }
        found
    }

    let before = own_zombies();
    let mut supervised = supervisor();
    supervised
        .spawn(pid("p-drop"), &fixture(), &args("ok"))
        .expect("spawns");
    drop(supervised);

    // Reaping is synchronous in Drop, so any survivor is already there.
    // A short bounded spin covers the kernel's reparent window.
    let start = std::time::Instant::now();
    loop {
        let new: Vec<u32> = own_zombies()
            .into_iter()
            .filter(|p| !before.contains(p))
            .collect();
        if new.is_empty() {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "Drop left unreaped zombie child(ren) of this process: {new:?}"
        );
        std::thread::yield_now();
    }
}
