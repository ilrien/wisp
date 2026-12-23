//! Black-box plugin conformance: protocol, lifecycle, tool
//! and provider checks against LOCAL binaries.
//!
//! Doctrine (from `docs/design/conformance-runner-v0.md`):
//! one fresh supervised child per check (`spawn`, never
//! `spawn_supervised` — restarts would mask broken fixtures),
//! absolute binary paths only, every wait a configured
//! deadline, and diagnostics that name the broken expectation
//! plus the fix. Per-check children are reaped with
//! `shutdown_plugin`; the final `shutdown_all` after the last
//! check is terminal cleanup, not supervision — it reaps only
//! what a check already left dead. The runner never imports plugin code; the
//! provider event shapes are re-stated here (a third party
//! would do the same from the spec).

use std::path::PathBuf;
use std::time::Duration;

use corelib::ids::PluginId;
use supervise::{SuperviseConfig, SuperviseError, Supervisor};

/// Wire protocol version the runner handshakes.
pub const PROTOCOL_VERSION: &str = "0.1.0";
/// Method guaranteed absent from every plugin.
pub const UNKNOWN_METHOD: &str = "eve/no-such-method";
/// Advisory event guaranteed unknown to every plugin.
pub const UNKNOWN_EVENT: &str = "eve/conform-note";
/// Cooperative-cancel event (EVE-17).
pub const CANCEL_EVENT: &str = "eve/cancel";
/// Provider event names (EVE-27 wire, re-stated).
pub const PROVIDER_EVENTS: &[&str] = &["text", "tool_call", "finish", "usage", "idle", "run_end"];
/// Stable provider-fixture error for a poll without its clock field.
pub const PROVIDER_MISSING_NOW_MS: (i32, &str) = (-32602, "missing now_ms");

/// Binary under test. The path MUST be absolute: the host
/// never searches `PATH`.
#[derive(Debug, Clone)]
pub struct PluginTarget {
    pub binary: PathBuf,
    pub args: Vec<String>,
}

impl PluginTarget {
    pub fn new(binary: PathBuf, args: Vec<String>) -> Self {
        PluginTarget { binary, args }
    }
}

/// Every wait in the suite is one of these. No sleeps, no
/// ambient suite timeout: each check is already bounded, so a
/// hung binary burns at most one deadline per check.
#[derive(Debug, Clone, Copy)]
pub struct RunnerConfig {
    pub handshake_deadline: Duration,
    pub call_deadline: Duration,
    pub shutdown_grace: Duration,
    pub stderr_cap_bytes: usize,
}

impl Default for RunnerConfig {
    fn default() -> Self {
        RunnerConfig {
            handshake_deadline: Duration::from_secs(5),
            call_deadline: Duration::from_secs(5),
            shutdown_grace: Duration::from_millis(500),
            stderr_cap_bytes: 4096,
        }
    }
}

/// Expected outcome of one tool call.
#[derive(Debug, Clone)]
pub enum ToolExpect {
    /// Success with exactly these bytes.
    OkEquals(Vec<u8>),
    /// Plugin error with this code and message fragment.
    ErrCode { code: i32, message_contains: String },
}

/// One tool check: call `method` with raw JSON params.
#[derive(Debug, Clone)]
pub struct ToolCase {
    pub method: String,
    pub params_json: String,
    pub expect: ToolExpect,
}

/// Opt-in cooperative cancel: the call runs on a worker
/// thread while the main thread sends `eve/cancel`. The
/// fixture must remember an early notify (either pipe
/// interleaving settles cooperatively).
#[derive(Debug, Clone)]
pub struct CancelCase {
    pub method: String,
    pub params_json: String,
    pub expect_code: i32,
}

/// One provider walk: `polls` polls, the last of which must
/// carry `terminal_event`, then cancel-ack plus a
/// `finish`/...`cancelled` close.
#[derive(Debug, Clone)]
pub struct ProviderCase {
    pub polls: u32,
    pub terminal_event: String,
}

/// One catalogued check.
#[derive(Debug, Clone)]
pub enum Check {
    HandshakeOk,
    UnknownMethod,
    NotifyIgnored,
    CleanEof,
    /// Stubborn-only: shutdown must kill after the grace.
    StubbornKill,
    Tool(ToolCase),
    Cancel(CancelCase),
    Provider(ProviderCase),
    /// Oversize reply must kill (`CallOutputLimit`), never
    /// truncate.
    OutputLimit {
        method: String,
        params_json: String,
    },
}

impl Check {
    pub fn name(&self) -> String {
        match self {
            Check::HandshakeOk => "handshake-ok".to_string(),
            Check::UnknownMethod => "unknown-method".to_string(),
            Check::NotifyIgnored => "notify-ignored".to_string(),
            Check::CleanEof => "clean-eof".to_string(),
            Check::StubbornKill => "kill-after-grace".to_string(),
            Check::Tool(case) => format!("tool {}", case.method),
            Check::Cancel(case) => format!("tool-cancel {}", case.method),
            Check::Provider(_) => "provider poll".to_string(),
            Check::OutputLimit { method, .. } => format!("output-limit {method}"),
        }
    }
}

/// One check's verdict. `detail` is the product: on failure
/// it reads `expected <E>, observed <O> (hint: <H>)`.
#[derive(Debug, Clone)]
pub struct CheckResult {
    pub name: String,
    pub pass: bool,
    pub detail: String,
}

/// Suite outcome. `runner_error` (bad target, not a plugin
/// fault) fails the run without blaming any check.
#[derive(Debug)]
pub struct Report {
    pub results: Vec<CheckResult>,
    pub runner_error: Option<String>,
}

impl Report {
    pub fn passed(&self) -> usize {
        self.results.iter().filter(|r| r.pass).count()
    }

    pub fn failed(&self) -> usize {
        self.results.iter().filter(|r| !r.pass).count()
    }

    pub fn ok(&self) -> bool {
        self.runner_error.is_none() && self.failed() == 0 && !self.results.is_empty()
    }

    pub fn render(&self, target: &PluginTarget) -> String {
        let mut out = String::new();
        if let Some(error) = &self.runner_error {
            out.push_str(&format!("runner error: {error}\n"));
            return out;
        }
        out.push_str(&format!(
            "conformance {}: {} passed, {} failed\n",
            target.binary.display(),
            self.passed(),
            self.failed()
        ));
        for result in &self.results {
            let verdict = if result.pass { "PASS" } else { "FAIL" };
            out.push_str(&format!("  {verdict} {}: {}\n", result.name, result.detail));
        }
        out
    }
}

/// Caller-composed suite over one target.
#[derive(Debug)]
pub struct Suite {
    config: RunnerConfig,
    checks: Vec<Check>,
}

impl Suite {
    pub fn new(config: RunnerConfig) -> Self {
        Suite {
            config,
            checks: Vec::new(),
        }
    }

    /// Overrides the deadlines after building (the CLI sets
    /// flags in any order; checks read config at run time).
    pub fn set_config(&mut self, config: RunnerConfig) {
        self.config = config;
    }

    pub fn check(mut self, check: Check) -> Self {
        self.checks.push(check);
        self
    }

    /// Binary-agnostic protocol checks.
    pub fn protocol(self) -> Self {
        self.check(Check::HandshakeOk)
            .check(Check::UnknownMethod)
            .check(Check::NotifyIgnored)
    }

    /// Graceful-shutdown check (cooperative binaries).
    pub fn lifecycle(self) -> Self {
        self.check(Check::CleanEof)
    }

    /// Stubborn-binary kill check.
    pub fn stubborn(self) -> Self {
        self.check(Check::StubbornKill)
    }

    pub fn tools(mut self, cases: Vec<ToolCase>) -> Self {
        for case in cases {
            self.checks.push(Check::Tool(case));
        }
        self
    }

    pub fn cancel(self, case: CancelCase) -> Self {
        self.check(Check::Cancel(case))
    }

    pub fn providers(mut self, cases: Vec<ProviderCase>) -> Self {
        for case in cases {
            self.checks.push(Check::Provider(case));
        }
        self
    }

    pub fn output_limit(self, method: &str, params_json: &str) -> Self {
        self.check(Check::OutputLimit {
            method: method.to_string(),
            params_json: params_json.to_string(),
        })
    }

    /// Runs every check against a fresh child per check.
    pub fn run(&self, target: &PluginTarget) -> Report {
        if !target.binary.is_absolute() {
            return Report {
                results: Vec::new(),
                runner_error: Some(format!(
                    "binary path must be absolute, got {} (hint: the host never searches PATH)",
                    target.binary.display()
                )),
            };
        }
        let mut supervisor = Supervisor::new(SuperviseConfig {
            handshake_deadline: self.config.handshake_deadline,
            shutdown_grace: self.config.shutdown_grace,
            stderr_cap_bytes: self.config.stderr_cap_bytes,
            max_restarts: 0,
            restart_base: Duration::from_millis(10),
            restart_max: Duration::from_millis(50),
        });
        let mut results = Vec::with_capacity(self.checks.len());
        for (index, check) in self.checks.iter().enumerate() {
            results.push(run_check(
                &mut supervisor,
                target,
                &self.config,
                check,
                index,
            ));
        }
        supervisor.shutdown_all();
        Report {
            results,
            runner_error: None,
        }
    }
}

fn fail(name: &str, expected: &str, observed: &str, hint: &str) -> CheckResult {
    CheckResult {
        name: name.to_string(),
        pass: false,
        detail: format!("expected {expected}, observed {observed} (hint: {hint})"),
    }
}

fn pass(name: &str, detail: &str) -> CheckResult {
    CheckResult {
        name: name.to_string(),
        pass: true,
        detail: detail.to_string(),
    }
}

/// Short preview for byte payloads (lossy, capped).
fn preview(bytes: &[u8]) -> String {
    const CAP: usize = 120;
    let text = String::from_utf8_lossy(bytes);
    let mut short: String = text.chars().take(CAP).collect();
    if text.len() > short.len() {
        short.push('…');
    }
    short
}

fn spawn_child(
    supervisor: &mut Supervisor,
    target: &PluginTarget,
    index: usize,
) -> Result<PluginId, SuperviseError> {
    let id = PluginId::new(format!("conform-{index}")).expect("check id is valid");
    supervisor.spawn(id.clone(), &target.binary, &target.args)?;
    Ok(id)
}

fn handshake_hint(error: &SuperviseError) -> &'static str {
    match error {
        SuperviseError::HandshakeTimeout { .. } => {
            "answer eve/handshake with protocol 0.1.0 inside the handshake deadline"
        }
        SuperviseError::HandshakeRejected { .. } => {
            "echo the handshake id with result protocol exactly 0.1.0, one opening only"
        }
        SuperviseError::ExitedDuringHandshake { .. } => {
            "stay alive until the handshake completes; exit codes surface here, not in logs"
        }
        _ => "the child never became a plugin; fix spawn/pipe errors first",
    }
}

fn run_check(
    supervisor: &mut Supervisor,
    target: &PluginTarget,
    config: &RunnerConfig,
    check: &Check,
    index: usize,
) -> CheckResult {
    let name = check.name();
    match check {
        Check::HandshakeOk => match spawn_child(supervisor, target, index) {
            Ok(id) => {
                supervisor.shutdown_plugin(&id);
                pass(
                    &name,
                    &format!("handshake accepted (protocol {PROTOCOL_VERSION})"),
                )
            }
            Err(error) => fail(
                &name,
                &format!("handshake accept (protocol {PROTOCOL_VERSION})"),
                &error.to_string(),
                handshake_hint(&error),
            ),
        },
        Check::UnknownMethod => {
            let id = match spawn_child(supervisor, target, index) {
                Ok(id) => id,
                Err(error) => {
                    return fail(
                        &name,
                        "live child after handshake",
                        &error.to_string(),
                        handshake_hint(&error),
                    );
                }
            };
            let outcome = supervisor.call(&id, UNKNOWN_METHOD, b"{}", config.call_deadline);
            supervisor.shutdown_plugin(&id);
            match outcome {
                Ok(Err(failure))
                    if failure.code == -32601 && failure.message == "unknown_method" =>
                {
                    pass(
                        &name,
                        &format!(
                            "correlated -32601 ({})",
                            preview(failure.message.as_bytes())
                        ),
                    )
                }
                Ok(Err(failure)) => fail(
                    &name,
                    "error -32601 unknown_method",
                    &format!(
                        "error {} {}",
                        failure.code,
                        preview(failure.message.as_bytes())
                    ),
                    "return -32601 for any syntactically valid call to an unknown method",
                ),
                Ok(Ok(bytes)) => fail(
                    &name,
                    "error -32601 unknown_method",
                    &format!("success {} bytes {}", bytes.len(), preview(&bytes)),
                    "unknown methods must fail, never answer",
                ),
                Err(error) => fail(
                    &name,
                    "correlated -32601 with child alive",
                    &error.to_string(),
                    "unknown-method dispatch must not kill the child",
                ),
            }
        }
        Check::NotifyIgnored => {
            let id = match spawn_child(supervisor, target, index) {
                Ok(id) => id,
                Err(error) => {
                    return fail(
                        &name,
                        "live child after handshake",
                        &error.to_string(),
                        handshake_hint(&error),
                    );
                }
            };
            let control = supervisor.control_for(&id);
            let enqueued = control
                .as_ref()
                .map(|c| c.try_notify(UNKNOWN_EVENT, b"{}"))
                .unwrap_or(false);
            let outcome = supervisor.call(&id, UNKNOWN_METHOD, b"{}", config.call_deadline);
            supervisor.shutdown_plugin(&id);
            if !enqueued {
                return fail(
                    &name,
                    "notify enqueued",
                    "try_notify refused",
                    "the child died between handshake and notify; fix liveness first",
                );
            }
            match outcome {
                Ok(Err(failure))
                    if failure.code == -32601 && failure.message == "unknown_method" =>
                {
                    pass(&name, "unknown notify ignored; next call still correlates")
                }
                Ok(Err(failure)) => fail(
                    &name,
                    "correlated -32601 after notify",
                    &format!(
                        "error {} {}",
                        failure.code,
                        preview(failure.message.as_bytes())
                    ),
                    "a notify must not desync the call stream",
                ),
                Ok(Ok(bytes)) => fail(
                    &name,
                    "correlated -32601 after notify",
                    &format!("success {} bytes", bytes.len()),
                    "a notify must not desync the call stream",
                ),
                Err(error) => fail(
                    &name,
                    "child alive after unknown notify",
                    &error.to_string(),
                    "unknown notifications are ignored, never fatal",
                ),
            }
        }
        Check::CleanEof => {
            let id = match spawn_child(supervisor, target, index) {
                Ok(id) => id,
                Err(error) => {
                    return fail(
                        &name,
                        "live child after handshake",
                        &error.to_string(),
                        handshake_hint(&error),
                    );
                }
            };
            let report = supervisor.shutdown_plugin(&id);
            if report.graceful && report.status == Some(0) && !report.killed {
                pass(&name, "stdin close exits 0 inside the grace")
            } else {
                fail(
                    &name,
                    "graceful exit 0 on stdin close",
                    &format!(
                        "graceful={} status={:?} killed={}",
                        report.graceful, report.status, report.killed
                    ),
                    "exit(0) at stdin EOF; hold no call open past EOF",
                )
            }
        }
        Check::StubbornKill => {
            let id = match spawn_child(supervisor, target, index) {
                Ok(id) => id,
                Err(error) => {
                    return fail(
                        &name,
                        "live child after handshake",
                        &error.to_string(),
                        handshake_hint(&error),
                    );
                }
            };
            let report = supervisor.shutdown_plugin(&id);
            if report.killed && !report.graceful {
                pass(
                    &name,
                    &format!(
                        "stubborn child killed after {:?} grace",
                        config.shutdown_grace
                    ),
                )
            } else {
                fail(
                    &name,
                    "kill after grace (stubborn fixture)",
                    &format!(
                        "graceful={} status={:?} killed={}",
                        report.graceful, report.status, report.killed
                    ),
                    "this check only passes against a binary that ignores EOF",
                )
            }
        }
        Check::Tool(case) => run_tool(supervisor, target, config, index, &name, case),
        Check::Cancel(case) => run_cancel(supervisor, target, config, index, &name, case),
        Check::Provider(case) => run_provider(supervisor, target, config, index, &name, case),
        Check::OutputLimit {
            method,
            params_json,
        } => {
            let id = match spawn_child(supervisor, target, index) {
                Ok(id) => id,
                Err(error) => {
                    return fail(
                        &name,
                        "live child after handshake",
                        &error.to_string(),
                        handshake_hint(&error),
                    );
                }
            };
            let outcome =
                supervisor.call(&id, method, params_json.as_bytes(), config.call_deadline);
            // Reap the child before judging, like every other arm:
            // the oversize kill leaves a dead child behind.
            supervisor.shutdown_plugin(&id);
            match outcome {
                Err(SuperviseError::CallOutputLimit { .. }) => pass(
                    &name,
                    "oversize reply killed with CallOutputLimit, never truncated",
                ),
                Ok(Ok(bytes)) => fail(
                    &name,
                    "CallOutputLimit kill",
                    &format!("success {} bytes accepted", bytes.len()),
                    "replies over 64 KiB must kill the child; truncation is a silent lie",
                ),
                Ok(Err(failure)) => fail(
                    &name,
                    "CallOutputLimit kill",
                    &format!(
                        "plugin error {} {}",
                        failure.code,
                        preview(failure.message.as_bytes())
                    ),
                    "answer the oversize call with oversize bytes so the host kill is exercised",
                ),
                Err(error) => fail(
                    &name,
                    "CallOutputLimit kill",
                    &error.to_string(),
                    "the kill must name CallOutputLimit, not another fault",
                ),
            }
        }
    }
}

fn run_tool(
    supervisor: &mut Supervisor,
    target: &PluginTarget,
    config: &RunnerConfig,
    index: usize,
    name: &str,
    case: &ToolCase,
) -> CheckResult {
    let id = match spawn_child(supervisor, target, index) {
        Ok(id) => id,
        Err(error) => {
            return fail(
                name,
                "live child after handshake",
                &error.to_string(),
                handshake_hint(&error),
            );
        }
    };
    let outcome = supervisor.call(
        &id,
        &case.method,
        case.params_json.as_bytes(),
        config.call_deadline,
    );
    supervisor.shutdown_plugin(&id);
    match (&case.expect, outcome) {
        (ToolExpect::OkEquals(want), Ok(Ok(got))) if got == *want => {
            pass(name, &format!("{} ok {} bytes", case.method, got.len()))
        }
        (ToolExpect::OkEquals(_), Ok(Ok(got))) => fail(
            name,
            "exact success bytes",
            &format!("success {} bytes {}", got.len(), preview(&got)),
            "return exactly the contract bytes; prefixes and wrappers fail here",
        ),
        (ToolExpect::OkEquals(_), Ok(Err(failure))) => fail(
            name,
            "success",
            &format!(
                "error {} {}",
                failure.code,
                preview(failure.message.as_bytes())
            ),
            "this call must succeed; error taxonomy belongs in ErrCode cases",
        ),
        (
            ToolExpect::ErrCode {
                code,
                message_contains,
            },
            Ok(Err(failure)),
        ) => {
            if failure.code == *code && failure.message.contains(message_contains) {
                pass(
                    name,
                    &format!(
                        "{} fails {} {}",
                        case.method,
                        failure.code,
                        preview(failure.message.as_bytes())
                    ),
                )
            } else {
                fail(
                    name,
                    &format!("error {code} containing {message_contains:?}"),
                    &format!(
                        "error {} {}",
                        failure.code,
                        preview(failure.message.as_bytes())
                    ),
                    "error codes and message fragments are the taxonomy; match them exactly",
                )
            }
        }
        (ToolExpect::ErrCode { code, .. }, Ok(Ok(got))) => fail(
            name,
            &format!("error {code}"),
            &format!("success {} bytes {}", got.len(), preview(&got)),
            "this call must fail; succeeding hides the error path",
        ),
        (_, Err(error)) => fail(
            name,
            "settled call with child alive",
            &error.to_string(),
            "transport faults fail the check; fix crash/timeout/limit first",
        ),
    }
}

fn run_cancel(
    supervisor: &mut Supervisor,
    target: &PluginTarget,
    config: &RunnerConfig,
    index: usize,
    name: &str,
    case: &CancelCase,
) -> CheckResult {
    let id = match spawn_child(supervisor, target, index) {
        Ok(id) => id,
        Err(error) => {
            return fail(
                name,
                "live child after handshake",
                &error.to_string(),
                handshake_hint(&error),
            );
        }
    };
    // Grab the control BEFORE the scoped call borrows the
    // supervisor mutably; the control is an owned handle.
    let control = supervisor.control_for(&id);
    let Some(control) = control else {
        supervisor.shutdown_plugin(&id);
        return fail(
            name,
            "control handle for live child",
            "control_for returned None",
            "the child died between handshake and cancel; fix liveness first",
        );
    };
    let method = case.method.clone();
    let params = case.params_json.as_bytes().to_vec();
    let deadline = config.call_deadline;
    let outcome = std::thread::scope(|scope| {
        let worker = scope.spawn(|| supervisor.call(&id, &method, &params, deadline));
        // Either pipe interleaving settles cooperatively: the
        // fixture remembers an early notify.
        let enqueued = control.try_notify(CANCEL_EVENT, b"{}");
        (worker.join(), enqueued)
    });
    let alive = supervisor.is_running(&id);
    supervisor.shutdown_plugin(&id);
    let (joined, enqueued) = outcome;
    if !enqueued {
        return fail(
            name,
            "cancel notify enqueued",
            "try_notify refused",
            "the child died before the notify landed",
        );
    }
    let call = match joined {
        Ok(call) => call,
        Err(_) => {
            return fail(
                name,
                "joined call thread",
                "worker thread panicked",
                "the supervised call must return, never panic",
            );
        }
    };
    match call {
        Ok(Err(failure)) if failure.code == case.expect_code && alive => pass(
            name,
            &format!(
                "cooperative cancel settles {} ({})",
                failure.code,
                preview(failure.message.as_bytes())
            ),
        ),
        Ok(Err(failure)) => fail(
            name,
            &format!("error {} with child alive", case.expect_code),
            &format!(
                "error {} {} alive={alive}",
                failure.code,
                preview(failure.message.as_bytes())
            ),
            "settle the open call with the cancel error and stay alive",
        ),
        Ok(Ok(bytes)) => fail(
            name,
            &format!("error {}", case.expect_code),
            &format!("success {} bytes", bytes.len()),
            "a cancelled call must fail, never answer",
        ),
        Err(error) => fail(
            name,
            "cooperative cancel settlement",
            &error.to_string(),
            "cancel must settle in-band, not via transport death",
        ),
    }
}

fn run_provider(
    supervisor: &mut Supervisor,
    target: &PluginTarget,
    config: &RunnerConfig,
    index: usize,
    name: &str,
    case: &ProviderCase,
) -> CheckResult {
    let id = match spawn_child(supervisor, target, index) {
        Ok(id) => id,
        Err(error) => {
            return fail(
                name,
                "live child after handshake",
                &error.to_string(),
                handshake_hint(&error),
            );
        }
    };
    let polls = case.polls.max(1);
    for turn in 0..polls {
        let params = format!(r#"{{"now_ms":{}}}"#, turn + 1);
        let outcome = supervisor.call(
            &id,
            "provider/poll",
            params.as_bytes(),
            config.call_deadline,
        );
        let body = match outcome {
            Ok(Ok(body)) => body,
            Ok(Err(failure)) => {
                supervisor.shutdown_plugin(&id);
                return fail(
                    name,
                    "success event object",
                    &format!(
                        "error {} {}",
                        failure.code,
                        preview(failure.message.as_bytes())
                    ),
                    "polls answer success event objects; errors belong in finish events",
                );
            }
            Err(error) => {
                supervisor.shutdown_plugin(&id);
                return fail(
                    name,
                    "settled poll with child alive",
                    &error.to_string(),
                    "transport faults fail the check; fix crash/timeout first",
                );
            }
        };
        let Some(event) = event_kind(&body) else {
            supervisor.shutdown_plugin(&id);
            return fail(
                name,
                "event object with a known \"event\" member",
                &preview(&body),
                "every poll answers one of text/tool_call/finish/usage/idle/run_end",
            );
        };
        if !PROVIDER_EVENTS.contains(&event.as_str()) {
            supervisor.shutdown_plugin(&id);
            return fail(
                name,
                "known provider event",
                &event,
                "every poll answers one of text/tool_call/finish/usage/idle/run_end",
            );
        }
        if turn + 1 == polls && event != case.terminal_event {
            supervisor.shutdown_plugin(&id);
            return fail(
                name,
                &format!("terminal event {}", case.terminal_event),
                &event,
                "script the fixture so the final poll carries the terminal event",
            );
        }
    }
    let ack = supervisor.call(&id, "provider/cancel", b"{}", config.call_deadline);
    let acked = matches!(ack, Ok(Ok(body)) if provider_cancel_ack(&body));
    let outcome = supervisor.call(
        &id,
        "provider/poll",
        b"{\"now_ms\":999999}",
        config.call_deadline,
    );
    supervisor.shutdown_plugin(&id);
    if !acked {
        return fail(
            name,
            "provider/cancel ack",
            "cancel call failed",
            "answer provider/cancel with success so the ack is observable",
        );
    }
    match outcome {
        Ok(Ok(body)) => {
            if finish_reason_cancelled(&body) {
                pass(name, "poll walk, terminal, and cancel-ack close the stream")
            } else {
                fail(
                    name,
                    "finish/cancelled after cancel",
                    &preview(&body),
                    "after cancel the next poll finishes cancelled",
                )
            }
        }
        Ok(Err(failure)) => fail(
            name,
            "finish/cancelled after cancel",
            &format!("error {}", failure.code),
            "cancel closes via a finish event, not a call error",
        ),
        Err(error) => fail(
            name,
            "poll after cancel with child alive",
            &error.to_string(),
            "cancel must not kill the provider",
        ),
    }
}

fn provider_cancel_ack(body: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(body) else {
        return false;
    };
    let text = text.trim();
    text == "{\"cancelled\":true}"
}

/// True iff `body` is a `finish` event whose `reason` member is
/// exactly `"cancelled"`. The wire format
/// (`crates/providerhost/src/wire.rs:461`) emits
/// `{"event":"finish","reason":"<value>"}` and `parse_event`
/// (`:344`) accepts only `"stop"`, `"length"`, `"tool_calls"`, or
/// `"cancelled"` for `reason`, so the runner must compare the
/// member exactly. A whole-body substring check
/// (`body.contains("cancelled")`) would accept any `finish` event
/// that happens to mention the word somewhere — e.g.
/// `{"event":"finish","reason":"stop","note":"uncancelled"}` or
/// `{"event":"finish","reason":"error","detail":"cancelled by server"}` —
/// and the post-cancel close would silently pass for a plugin
/// that never actually cancelled.
fn finish_reason_cancelled(body: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(body) else {
        return false;
    };
    let text = text.trim();
    if event_kind(text.as_bytes()).as_deref() != Some("finish") {
        return false;
    }
    json_string_member(text, "reason").as_deref() == Some("cancelled")
}

fn json_string_at(bytes: &[u8], text: &str, start: usize) -> Option<(String, usize)> {
    if bytes.get(start) != Some(&b'"') {
        return None;
    }
    let mut pos = start + 1;
    let mut value = String::new();
    loop {
        let byte = *bytes.get(pos)?;
        pos += 1;
        match byte {
            b'"' => return Some((value, pos)),
            b'\\' => {
                let escaped = *bytes.get(pos)?;
                pos += 1;
                match escaped {
                    b'"' => value.push('"'),
                    b'\\' => value.push('\\'),
                    b'/' => value.push('/'),
                    b'b' => value.push('\u{8}'),
                    b'f' => value.push('\u{c}'),
                    b'n' => value.push('\n'),
                    b'r' => value.push('\r'),
                    b't' => value.push('\t'),
                    b'u' => return None,
                    _ => return None,
                }
            }
            0..=0x1f => return None,
            _ => {
                let ch = text[pos - 1..].chars().next()?;
                value.push(ch);
                pos += ch.len_utf8() - 1;
            }
        }
    }
}

fn skip_json_space(bytes: &[u8], mut pos: usize) -> usize {
    while matches!(bytes.get(pos), Some(b' ' | b'\t' | b'\r' | b'\n')) {
        pos += 1;
    }
    pos
}

fn skip_json_value(bytes: &[u8], text: &str, start: usize) -> Option<usize> {
    let first = *bytes.get(start)?;
    match first {
        b'"' => json_string_at(bytes, text, start).map(|(_, end)| end),
        b'{' | b'[' => {
            // The opening brace/bracket is consumed by `start + 1`
            // but must be counted in the matching depth, otherwise
            // the first closer at depth 0 trips the "wrong closer"
            // guard and a flat nested object/array returns `None`
            // — which makes every conformant provider event that
            // carries a structured payload (e.g. `{"x":1}` as a
            // value) look broken to `provider poll`.
            let mut pos = start + 1;
            let mut object_depth = if first == b'{' { 1 } else { 0 };
            let mut array_depth = if first == b'[' { 1 } else { 0 };
            while pos < bytes.len() {
                match bytes[pos] {
                    b'"' => {
                        pos = json_string_at(bytes, text, pos)?.1;
                        continue;
                    }
                    b'{' => object_depth += 1,
                    b'[' => array_depth += 1,
                    b'}' => {
                        // A `}` closes an object. It is valid only
                        // when we are currently inside one — that
                        // is, when `object_depth > 0`. The earlier
                        // check `first == b'['` was too strict: it
                        // rejected a `}` inside a nested object
                        // that lives inside an array, which is
                        // exactly the case the `[{"a":1},{"b":2}]`
                        // payload in the finding exercises.
                        if object_depth == 0 {
                            return None;
                        }
                        object_depth -= 1;
                        if object_depth == 0 && array_depth == 0 {
                            return Some(pos + 1);
                        }
                    }
                    b']' => {
                        // A `]` closes an array. It is valid only
                        // when we are currently inside one — that
                        // is, when `array_depth > 0`. The earlier
                        // check `first == b'{' || object_depth != 0`
                        // was too strict: it rejected a `]` inside
                        // a nested array that lives inside an
                        // object, which is exactly the case the
                        // `tags:["a"]` payload in the finding
                        // exercises.
                        if array_depth == 0 {
                            return None;
                        }
                        array_depth -= 1;
                        if object_depth == 0 && array_depth == 0 {
                            return Some(pos + 1);
                        }
                    }
                    _ => {}
                }
                pos += 1;
            }
            None
        }
        b't' if text[start..].starts_with("true") => Some(start + 4),
        b'f' if text[start..].starts_with("false") => Some(start + 5),
        b'n' if text[start..].starts_with("null") => Some(start + 4),
        b'-' | b'0'..=b'9' => {
            let mut pos = start;
            if bytes[pos] == b'-' {
                pos += 1;
            }
            while matches!(
                bytes.get(pos),
                Some(b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-')
            ) {
                pos += 1;
            }
            (pos > start).then_some(pos)
        }
        _ => None,
    }
}

/// Returns a top-level string member and rejects duplicate members or
/// a non-string value for the requested key. Nested values are skipped
/// as complete JSON values, so nested `"event"` text cannot impersonate
/// a top-level provider field.
fn json_string_member(text: &str, key: &str) -> Option<String> {
    let bytes = text.as_bytes();
    if bytes.first() != Some(&b'{') || bytes.last() != Some(&b'}') {
        return None;
    }
    let mut pos = 1usize;
    let mut found: Option<String> = None;
    loop {
        pos = skip_json_space(bytes, pos);
        if bytes.get(pos) == Some(&b'}') {
            return if skip_json_space(bytes, pos + 1) == bytes.len() {
                found
            } else {
                None
            };
        }
        let (name, end) = json_string_at(bytes, text, pos)?;
        pos = skip_json_space(bytes, end);
        if bytes.get(pos) != Some(&b':') {
            return None;
        }
        pos = skip_json_space(bytes, pos + 1);
        let value_start = pos;
        if name == key {
            if found.is_some() || bytes.get(pos) != Some(&b'"') {
                return None;
            }
            let (value, end) = json_string_at(bytes, text, pos)?;
            found = Some(value);
            pos = end;
        } else {
            pos = skip_json_value(bytes, text, value_start)?;
        }
        pos = skip_json_space(bytes, pos);
        match bytes.get(pos) {
            Some(b',') => {
                pos += 1;
            }
            Some(b'}') => {
                return if skip_json_space(bytes, pos + 1) == bytes.len() {
                    found
                } else {
                    None
                };
            }
            _ => return None,
        }
    }
}

/// Extracts the top-level `"event"` member from a complete provider
/// event object. The runner still keeps this parser independent of
/// plugin code, but it now rejects trailing bytes and duplicate event
/// members instead of accepting the first substring it can see.
fn event_kind(body: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(body).ok()?.trim();
    if !text.starts_with('{') || !text.ends_with('}') {
        return None;
    }
    let value = json_string_member(text, "event")?;
    if value.is_empty() {
        return None;
    }
    Some(value)
}

#[cfg(test)]
mod tests {
    //! Unit tests for the JSON skip/extract helpers.
    //!
    //! These pin the `skip_json_value` fix: before the fix, a
    //! flat nested object or array returned `None` because the
    //! opening brace/bracket was consumed by `start + 1` but
    //! never counted in the matching depth, so the first closer
    //! at depth 0 tripped the "wrong closer" guard. Every
    //! conformant provider event carrying a structured payload
    //! (`{"event":"text","delta":{"x":1}}`,
    //! `{"event":"usage","usage":{"prompt":10}}`,
    //! `{"event":"text","tags":["a"]}`) was reported as broken
    //! by `provider poll` — a false gate failure aimed at exactly
    //! the third-party audience this runner exists for.

    use super::{finish_reason_cancelled, json_string_member, skip_json_value};

    /// Flat nested object: the case the bug broke.
    #[test]
    fn skip_json_value_handles_flat_nested_object() {
        let text = r#"{"x":1}"#;
        let bytes = text.as_bytes();
        assert_eq!(skip_json_value(bytes, text, 0), Some(text.len()));
    }

    /// Flat nested array: the other case the bug broke.
    #[test]
    fn skip_json_value_handles_flat_nested_array() {
        let text = r#"[1,2]"#;
        let bytes = text.as_bytes();
        assert_eq!(skip_json_value(bytes, text, 0), Some(text.len()));
    }

    /// Empty object: edge case the original code handled but
    /// the fix must not regress.
    #[test]
    fn skip_json_value_handles_empty_object() {
        let text = r#"{}"#;
        let bytes = text.as_bytes();
        assert_eq!(skip_json_value(bytes, text, 0), Some(text.len()));
    }

    /// Empty array: edge case the original code handled but
    /// the fix must not regress.
    #[test]
    fn skip_json_value_handles_empty_array() {
        let text = r#"[]"#;
        let bytes = text.as_bytes();
        assert_eq!(skip_json_value(bytes, text, 0), Some(text.len()));
    }

    /// Nested object inside an object: the bug would have
    /// returned `None` at the inner closing brace.
    #[test]
    fn skip_json_value_handles_nested_object_inside_object() {
        let text = r#"{"a":{"b":2}}"#;
        let bytes = text.as_bytes();
        assert_eq!(skip_json_value(bytes, text, 0), Some(text.len()));
    }

    /// Nested array inside an object: same family of case.
    #[test]
    fn skip_json_value_handles_nested_array_inside_object() {
        let text = r#"{"a":[1,2,3]}"#;
        let bytes = text.as_bytes();
        assert_eq!(skip_json_value(bytes, text, 0), Some(text.len()));
    }

    /// Object inside an array: the bug would have miscounted
    /// the `}` because the outer container is `[`.
    #[test]
    fn skip_json_value_handles_object_inside_array() {
        let text = r#"[{"a":1},{"b":2}]"#;
        let bytes = text.as_bytes();
        assert_eq!(skip_json_value(bytes, text, 0), Some(text.len()));
    }

    /// Mismatched closer is still rejected: an object opened
    /// with `{` must not be closed by `]`, even after the fix.
    #[test]
    fn skip_json_value_rejects_mismatched_closer() {
        let text = r#"[1,2}"#;
        let bytes = text.as_bytes();
        assert_eq!(skip_json_value(bytes, text, 0), None);
    }

    /// Unterminated value is still rejected: the loop must
    /// return `None` when it walks off the end without finding
    /// the matching closer.
    #[test]
    fn skip_json_value_rejects_unterminated_object() {
        let text = r#"{"x":1"#;
        let bytes = text.as_bytes();
        assert_eq!(skip_json_value(bytes, text, 0), None);
    }

    /// The end-to-end case the finding names: a correct
    /// plugin answering `{"event":"text","delta":{"x":1}}`
    /// must be accepted by `json_string_member`. Before the
    /// fix, `skip_json_value` returned `None` on the inner
    /// `{"x":1}`, so the whole `json_string_member` returned
    /// `None`, and `event_kind` reported the plugin as broken.
    #[test]
    fn json_string_member_accepts_event_with_nested_object_value() {
        let text = r#"{"event":"text","delta":{"x":1}}"#;
        assert_eq!(json_string_member(text, "event"), Some("text".to_string()));
    }

    /// The second case the finding names: a correct plugin
    /// answering `{"event":"usage","usage":{"prompt":10}}`
    /// must be accepted.
    #[test]
    fn json_string_member_accepts_event_with_usage_object() {
        let text = r#"{"event":"usage","usage":{"prompt":10}}"#;
        assert_eq!(json_string_member(text, "event"), Some("usage".to_string()));
    }

    /// The third case the finding names: a correct plugin
    /// answering `{"event":"text","tags":["a"]}` must be
    /// accepted.
    #[test]
    fn json_string_member_accepts_event_with_nested_array_value() {
        let text = r#"{"event":"text","tags":["a"]}"#;
        assert_eq!(json_string_member(text, "event"), Some("text".to_string()));
    }

    /// The contract is unchanged for nested lookalikes: an
    /// `event` member that is not at the top level must not
    /// be returned. Before the fix, the fixture
    /// `provider-nested-event` (which sends
    /// `{"data":{"event":"text"},"other":1}`) failed for the
    /// wrong reason (the inner `{"event":"text"}` could not
    /// be skipped). After the fix, it fails for the right
    /// reason: the top-level object has no `event` member.
    #[test]
    fn json_string_member_rejects_nested_event_lookalike() {
        let text = r#"{"data":{"event":"text"},"other":1}"#;
        assert_eq!(json_string_member(text, "event"), None);
    }

    /// Trailing bytes after the closing `}` are still
    /// rejected, so the `provider-trailing-event` fixture
    /// (which sends `{"event":"text"} {"event":"text"}`)
    /// continues to fail with the same diagnostic.
    #[test]
    fn json_string_member_rejects_trailing_bytes() {
        let text = r#"{"event":"text"} {"event":"text"}"#;
        assert_eq!(json_string_member(text, "event"), None);
    }

    /// Duplicate top-level members are still rejected: the
    /// `if found.is_some()` guard in the key-match branch
    /// must survive the `expect_key` removal.
    #[test]
    fn json_string_member_rejects_duplicate_top_level_member() {
        let text = r#"{"event":"text","event":"finish"}"#;
        assert_eq!(json_string_member(text, "event"), None);
    }

    // ---- finish_reason_cancelled -------------------------------------

    /// The contract: a `finish` event with `reason: "cancelled"`
    /// is the only shape that proves cancel actually closed the
    /// stream. The good fixture
    /// (`crates/conformance/src/bin/fixture-good.rs:166-168`)
    /// emits exactly this body after `provider/cancel`, so the
    /// happy path must still pass.
    #[test]
    fn finish_reason_cancelled_accepts_cancelled_reason() {
        let body = br#"{"event":"finish","reason":"cancelled"}"#;
        assert!(finish_reason_cancelled(body));
    }

    /// The bug the finding names: a `finish` event whose body
    /// merely *contains* the word "cancelled" — but whose
    /// `reason` is something else — must not pass. Before the
    /// fix, the whole-body substring check accepted
    /// `{"event":"finish","reason":"stop","note":"uncancelled"}`
    /// because the body text contained the substring
    /// "cancelled" (inside "uncancelled"). After the fix, the
    /// runner compares the `reason` member exactly, so a
    /// `stop` reason with a `note` field that happens to
    /// mention "cancelled" is correctly rejected.
    #[test]
    fn finish_reason_cancelled_rejects_finish_with_other_reason() {
        let body = br#"{"event":"finish","reason":"stop","note":"uncancelled"}"#;
        assert!(!finish_reason_cancelled(body));
    }

    /// The second example the finding names: a `finish` event
    /// with `reason: "error"` whose `detail` field mentions
    /// "cancelled" must not pass. Before the fix, the
    /// whole-body substring check accepted this because the
    /// body text contained "cancelled" (inside the `detail`
    /// string). After the fix, the runner compares the
    /// `reason` member exactly.
    #[test]
    fn finish_reason_cancelled_rejects_finish_with_error_reason() {
        let body = br#"{"event":"finish","reason":"error","detail":"cancelled by server"}"#;
        assert!(!finish_reason_cancelled(body));
    }

    /// A `finish` event with no `reason` member at all must
    /// not pass. The wire format
    /// (`crates/providerhost/src/wire.rs:461`) always
    /// emits a `reason`, so a missing `reason` is a
    /// contract violation.
    #[test]
    fn finish_reason_cancelled_rejects_finish_without_reason() {
        let body = br#"{"event":"finish"}"#;
        assert!(!finish_reason_cancelled(body));
    }

    /// A non-`finish` event must not pass, even if its body
    /// contains the word "cancelled" somewhere. The runner
    /// already checks the event kind in the poll walk, so
    /// this is defense-in-depth: a `text` event whose payload
    /// happens to mention "cancelled" must not be treated as
    /// a cancel close.
    #[test]
    fn finish_reason_cancelled_rejects_non_finish_event() {
        let body = br#"{"event":"text","data":"cancelled"}"#;
        assert!(!finish_reason_cancelled(body));
    }

    /// A malformed body (not valid UTF-8) must not pass. The
    /// function returns `false` on `from_utf8` failure.
    #[test]
    fn finish_reason_cancelled_rejects_invalid_utf8() {
        let body: &[u8] = &[0xff, 0xfe, 0xfd];
        assert!(!finish_reason_cancelled(body));
    }

    /// A `finish` event with `reason: "stop"` (the normal
    /// terminal reason, not the cancel reason) must not pass.
    /// This is the case the runner sees on the last poll of
    /// a non-cancelled walk, so it's the most important
    /// negative case: the runner must not treat a normal
    /// stop as a cancel close.
    #[test]
    fn finish_reason_cancelled_rejects_finish_with_stop_reason() {
        let body = br#"{"event":"finish","reason":"stop"}"#;
        assert!(!finish_reason_cancelled(body));
    }
}
