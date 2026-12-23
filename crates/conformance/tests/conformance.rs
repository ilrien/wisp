//! Conformance-runner matrix: good fixtures pass, broken
//! fixtures fail exactly their targeted checks with
//! actionable diagnostics, and every hang is bounded by a
//! deadline (elapsed assertions, never sleeps).
use std::path::PathBuf;
use std::time::{Duration, Instant};

use conformance::{
    CancelCase, PluginTarget, ProviderCase, RunnerConfig, Suite, ToolCase, ToolExpect,
};

fn good(mode: &str) -> PluginTarget {
    PluginTarget::new(
        PathBuf::from(env!("CARGO_BIN_EXE_fixture-good")),
        vec![mode.to_string()],
    )
}

fn broken(mode: &str, extra: &[&str]) -> PluginTarget {
    let mut args = vec![mode.to_string()];
    args.extend(extra.iter().map(|s| s.to_string()));
    PluginTarget::new(PathBuf::from(env!("CARGO_BIN_EXE_fixture-broken")), args)
}

fn quick() -> RunnerConfig {
    RunnerConfig {
        handshake_deadline: Duration::from_millis(300),
        call_deadline: Duration::from_millis(300),
        shutdown_grace: Duration::from_millis(200),
        stderr_cap_bytes: 4096,
    }
}

fn echo_case() -> ToolCase {
    ToolCase {
        method: "tool/echo".to_string(),
        params_json: "{\"text\":\"hi\"}".to_string(),
        expect: ToolExpect::OkEquals("{\"text\":\"hi\"}".as_bytes().to_vec()),
    }
}

fn only_failure(report: &conformance::Report, check: &str) -> String {
    assert_eq!(
        report.failed(),
        1,
        "exactly one check fails: {}",
        report.render(&PluginTarget::new("x".into(), vec![]))
    );
    let result = report
        .results
        .iter()
        .find(|r| !r.pass)
        .expect("one failure");
    assert_eq!(result.name, check);
    result.detail.clone()
}

#[test]
fn good_echo_passes_standard_suite() {
    let report = Suite::new(RunnerConfig::default())
        .protocol()
        .lifecycle()
        .tools(vec![echo_case()])
        .run(&good("echo"));
    assert!(report.runner_error.is_none());
    assert_eq!(report.failed(), 0, "{}", report.render(&good("echo")));
    assert_eq!(report.passed(), 5);
}

#[test]
fn good_cancel_settles_cooperatively() {
    let report = Suite::new(RunnerConfig::default())
        .cancel(CancelCase {
            method: "do/work".to_string(),
            params_json: "{}".to_string(),
            expect_code: -32000,
        })
        .run(&good("cancel-ack"));
    assert_eq!(report.failed(), 0, "{}", report.render(&good("cancel-ack")));
}

#[test]
fn provider_contract_rejects_false_cancel_ack() {
    let report = Suite::new(RunnerConfig::default())
        .providers(vec![ProviderCase {
            polls: 2,
            terminal_event: "finish".to_string(),
        }])
        .run(&broken("provider-false-ack", &[]));
    let detail = only_failure(&report, "provider poll");
    assert!(detail.contains("cancel ack"), "names ack: {detail}");
}

#[test]
fn provider_contract_rejects_malformed_and_nested_event_objects() {
    for mode in ["provider-nested-event", "provider-trailing-event"] {
        let report = Suite::new(RunnerConfig::default())
            .providers(vec![ProviderCase {
                polls: 1,
                terminal_event: "text".to_string(),
            }])
            .run(&broken(mode, &[]));
        let detail = only_failure(&report, "provider poll");
        assert!(
            detail.contains("event object") || detail.contains("known provider event"),
            "names event validation: {detail}"
        );
    }
}

#[test]
fn good_provider_walks_and_closes() {
    let report = Suite::new(RunnerConfig::default())
        .providers(vec![ProviderCase {
            polls: 2,
            terminal_event: "finish".to_string(),
        }])
        .run(&good("provider"));
    assert_eq!(report.failed(), 0, "{}", report.render(&good("provider")));
}

#[test]
fn stubborn_discrimination() {
    let started = Instant::now();
    // The kill check passes on a stubborn binary...
    let report = Suite::new(RunnerConfig::default())
        .stubborn()
        .run(&good("stubborn"));
    assert_eq!(report.failed(), 0);
    // The `stubborn` fixture parks forever and ignores EOF, so this
    // check is only safe because the grace-bounded kill happens. Without
    // an elapsed bound, a kill path that stopped killing would hang the
    // suite rather than fail it -- and a hung suite reports nothing at
    // all, which is the one outcome a conformance gate must never have.
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "a parked child is killed within one grace, not forever"
    );
    // ...while clean-eof fails it by design, with the fix named.
    let report = Suite::new(RunnerConfig::default())
        .lifecycle()
        .run(&good("stubborn"));
    let detail = only_failure(&report, "clean-eof");
    assert!(detail.contains("killed=true"), "names the kill: {detail}");
    assert!(
        detail.contains("exit(0) at stdin EOF"),
        "names the fix: {detail}"
    );
}

#[test]
fn bad_version_names_the_version() {
    let report = Suite::new(quick())
        .check(conformance::Check::HandshakeOk)
        .run(&broken("bad-version", &[]));
    let detail = only_failure(&report, "handshake-ok");
    assert!(detail.contains("9.9.9"), "names the version: {detail}");
    assert!(detail.contains("hint:"), "actionable: {detail}");
}

#[test]
fn garbage_handshake_rejected() {
    let report = Suite::new(quick())
        .check(conformance::Check::HandshakeOk)
        .run(&broken("garbage", &[]));
    let detail = only_failure(&report, "handshake-ok");
    assert!(detail.contains("handshake rejected"), "names it: {detail}");
}

#[test]
fn hang_handshake_times_out_bounded() {
    let started = Instant::now();
    let report = Suite::new(quick())
        .check(conformance::Check::HandshakeOk)
        .run(&broken("hang-handshake", &[]));
    let detail = only_failure(&report, "handshake-ok");
    assert!(
        detail.contains("timed out after 300ms"),
        "names deadline: {detail}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "one deadline, not forever"
    );
}

#[test]
fn early_exit_names_the_status() {
    let report = Suite::new(quick())
        .check(conformance::Check::HandshakeOk)
        .run(&broken("exit-early", &["3"]));
    let detail = only_failure(&report, "handshake-ok");
    assert!(
        detail.contains("exited during handshake"),
        "names it: {detail}"
    );
    assert!(detail.contains("exit code 3"), "names status: {detail}");
}

#[test]
fn crash_on_call_loses_child() {
    let report = Suite::new(quick())
        .tools(vec![echo_case()])
        .run(&broken("exit-on-call", &["7"]));
    let detail = only_failure(&report, "tool tool/echo");
    assert!(detail.contains("lost its child"), "names it: {detail}");
    assert!(detail.contains("exit code 7"), "names status: {detail}");
}

#[test]
fn hang_call_times_out_bounded() {
    let started = Instant::now();
    let report = Suite::new(quick())
        .tools(vec![echo_case()])
        .run(&broken("hang-call", &[]));
    let detail = only_failure(&report, "tool tool/echo");
    assert!(
        detail.contains("timed out after 300ms"),
        "names deadline: {detail}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "one deadline, not forever"
    );
}

#[test]
fn output_limit_kills_never_truncates() {
    // The two ways this check can end are *the host killing for output*
    // and *the call deadline firing*, and the check is a discrimination
    // between them -- so the deadline has to be far enough away that the
    // output limit is what actually happens. Under `quick()` (a 300ms call
    // deadline) the 70 KiB reply and the deadline were racing, and on a
    // loaded host the deadline won: the check failed with "call c-1 timed
    // out after 300ms" instead of `CallOutputLimit`, which says nothing
    // about output limits at all.
    let roomy = RunnerConfig {
        call_deadline: Duration::from_secs(5),
        ..RunnerConfig::default()
    };
    // The oversize double passes: the HOST kill is exercised.
    let report = Suite::new(roomy)
        .output_limit("tool/echo", "{}")
        .run(&broken("oversize", &[]));
    assert_eq!(
        report.failed(),
        0,
        "{}",
        report.render(&broken("oversize", &[]))
    );
    // A healthy echo plugin fails the same check: success bytes
    // were accepted, and the detail says why that is wrong.
    let report = Suite::new(roomy)
        .output_limit("tool/echo", "{}")
        .run(&good("echo"));
    let detail = only_failure(&report, "output-limit tool/echo");
    assert!(detail.contains("accepted"), "names acceptance: {detail}");
    assert!(
        detail.contains("truncation is a silent lie"),
        "names why: {detail}"
    );
}

#[test]
fn wrong_id_is_uncorrelated() {
    let report = Suite::new(quick())
        .tools(vec![echo_case()])
        .run(&broken("wrong-id", &[]));
    let detail = only_failure(&report, "tool tool/echo");
    assert!(
        detail.contains("uncorrelated response"),
        "names it: {detail}"
    );
}

#[test]
fn error_always_mismatches_ok() {
    let report = Suite::new(quick())
        .tools(vec![echo_case()])
        .run(&broken("error-always", &[]));
    let detail = only_failure(&report, "tool tool/echo");
    assert!(detail.contains("-32000"), "names the code: {detail}");
    assert!(detail.contains("broken"), "shows the message: {detail}");
}

#[test]
fn relative_path_is_runner_error() {
    let target = PluginTarget::new(PathBuf::from("relative/bin"), vec![]);
    let report = Suite::new(quick()).protocol().run(&target);
    assert!(report.runner_error.is_some());
    assert!(report.runner_error.unwrap().contains("absolute"));
}

fn cli() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_wisp-conformance"))
}

#[test]
fn cli_pass_fail_and_runner_error() {
    let good_bin = env!("CARGO_BIN_EXE_fixture-good");
    let broken_bin = env!("CARGO_BIN_EXE_fixture-broken");
    let ok = std::process::Command::new(cli())
        .args(["--protocol", "--lifecycle", "--", good_bin, "echo"])
        .output()
        .expect("cli runs");
    assert!(ok.status.success(), "good passes: {ok:?}");
    let body = String::from_utf8_lossy(&ok.stdout);
    assert!(
        body.contains("4 passed, 0 failed"),
        "report renders: {body}"
    );

    let bad = std::process::Command::new(cli())
        .args(["--protocol", "--", broken_bin, "exit-early"])
        .output()
        .expect("cli runs");
    assert_eq!(bad.status.code(), Some(1), "checks fail: {bad:?}");

    let lost = std::process::Command::new(cli())
        .args(["--protocol", "--", "relative/bin"])
        .output()
        .expect("cli runs");
    assert_eq!(lost.status.code(), Some(2), "runner error: {lost:?}");
}

/// A check's name appears verbatim in the diagnostic, so it has to
/// identify the check that produced it.
///
/// The design note is blunt about this: "Diagnostics are the product. A
/// failing check reports `check '<name>': expected <E>, observed <O>
/// (hint: <H>)`". That name is the only thing tying a failure line to a
/// check. If a normal tool walk and a cancel walk over the *same*
/// method both reported `tool echo`, a user reading the output would
/// have two identical failures and no way to tell which one regressed.
///
/// The prefixes are what keep them apart — `tool <method>` against
/// `tool-cancel <method>` — and nothing asserted that. A tidy-up that
/// unified them, or that shortened both to the bare method name, would
/// look like a cosmetic change and would destroy the only handle a
/// failure report gives the reader.
///
/// The provider name is a documented exception, not an oversight: the
/// note says one check per `ProviderCase` is shaped `provider poll`,
/// and `Check::Provider` carries no method to distinguish cases by. It
/// is asserted here so the asymmetry is recorded rather than left to be
/// rediscovered as a bug.
#[test]
fn check_names_distinguish_a_tool_walk_from_a_cancel_walk_of_one_method() {
    use conformance::{CancelCase, Suite, ToolCase, ToolExpect};

    let method = "tool/echo";
    let tool = conformance::Check::Tool(ToolCase {
        method: method.to_string(),
        params_json: "{}".to_string(),
        expect: ToolExpect::OkEquals(b"hi".to_vec()),
    })
    .name();
    let cancel = conformance::Check::Cancel(CancelCase {
        method: method.to_string(),
        params_json: "{}".to_string(),
        expect_code: 0,
    })
    .name();

    assert_eq!(tool, format!("tool {method}"));
    assert_eq!(cancel, format!("tool-cancel {method}"));
    assert_ne!(
        tool, cancel,
        "the same method under two check kinds must not produce one name: \\
         a failure line would then be ambiguous"
    );

    // The distinction also holds across a suite that carries both: the
    // builder is the only public way to assemble checks, so naming them
    // through it is what a reader's report is built from.
    let _suite = Suite::new(conformance::RunnerConfig::default())
        .tools(vec![ToolCase {
            method: method.to_string(),
            params_json: "{}".to_string(),
            expect: ToolExpect::OkEquals(b"hi".to_vec()),
        }])
        .cancel(CancelCase {
            method: method.to_string(),
            params_json: "{}".to_string(),
            expect_code: 0,
        });

    // The documented provider shape, recorded so its asymmetry with the
    // method-keyed names above is deliberate and visible.
    let provider = conformance::Check::Provider(conformance::ProviderCase {
        polls: 2,
        terminal_event: "message".to_string(),
    });
    assert_eq!(provider.name(), "provider poll");
}

/// A runner error fails the run without blaming any check.
///
/// The design note draws the distinction deliberately: `runner_error` is
/// a "bad target, not a plugin fault", and it "fails the run without
/// blaming any check". The existing test asserts only that the error is
/// present and mentions an absolute path. Every part of the *behaviour*
/// around it was untested.
///
/// That behaviour is the whole point. A conformance runner's verdict is
/// something people act on: a plugin that fails here gets rewritten, a
/// release gets held. If a host-side fault — a bad path, a missing
/// binary, a supervisor that could not start — were allowed to produce
/// per-check failures, the environment would be reported as the plugin
/// being broken, and the response would be aimed at exactly the wrong
/// thing. A suite that cries wolf about plugins gets ignored, and then it
/// catches nothing.
///
/// So the assertion is the whole contract, in four parts: no results, no
/// failed count, the run does not pass, and the rendered output mentions
/// no check at all. Any one of those alone would let the others drift —
/// a report can hold results and still render cleanly, and can render
/// `0 failed` while reporting success.
#[test]
fn a_runner_error_fails_the_run_without_attributing_failures_to_checks() {
    let target = PluginTarget::new(PathBuf::from("relative/bin"), vec![]);
    let report = Suite::new(quick()).protocol().run(&target);

    // Premise: this really is the runner-error path, not a plugin fault.
    let error = report
        .runner_error
        .clone()
        .expect("a relative binary path is a runner error");
    assert!(
        error.contains("absolute"),
        "and it names the actual problem: {error}"
    );

    // No check is blamed.
    assert!(
        report.results.is_empty(),
        "no per-check results exist, because no check ever ran: {:?}",
        report.results
    );
    assert_eq!(report.failed(), 0, "and no check is counted as failed");
    assert_eq!(
        report.passed(),
        0,
        "nor as passed — a runner error is not a check that happened to \
         succeed"
    );

    // The run fails. This is the half that could plausibly be lost: an
    // empty result set with no failures is exactly the shape `ok()` has
    // to guard against, and `ok()` already requires a non-empty result
    // set for the same reason.
    assert!(
        !report.ok(),
        "a run that never started cannot be a passing conformance run"
    );

    // And the rendered output says what happened without naming a check.
    let rendered = report.render(&target);
    assert!(
        rendered.starts_with("runner error:"),
        "the report leads with the runner error: {rendered}"
    );
    for forbidden in ["PASS", "FAIL", "passed,", "handshake-ok", "unknown-method"] {
        assert!(
            !rendered.contains(forbidden),
            "a runner error must not print check output ({forbidden:?} \
             appears): {rendered}"
        );
    }
}
