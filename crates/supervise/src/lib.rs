//! Subprocess plugin supervision (EVE-16): explicit activation, phased
//! deadlines, bounded pipes, bounded restarts, and session ownership of
//! child lifetimes.
//!
//! This is **not a sandbox**: children inherit the host's environment,
//! working directory, file descriptors, and user id, plus any extra
//! pairs the owner set with [`Supervisor::with_child_env`]. Caps bound host
//! pipes, never child allocation; termination is best-effort kill. See
//! `docs/design/subprocess-supervision-v0.md`.

use corelib::ids::PluginId;
use pluginapi::{
    encode_frame, CallOutputBudget, Frame, FrameKind, HostHandshake, Payload, RpcError,
};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};

#[cfg(unix)]
use rustix::process::{kill_process_group, Pid, Signal};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

pub mod cancel;

/// Frames buffered per child before backpressure. A chatty child blocks
/// on its own full stdout pipe, never on host memory.
const PUMP_CHANNEL_BOUND: usize = 16;
/// Pump read chunk: small enough to stay incremental, large enough to
/// avoid syscall churn.
const PUMP_CHUNK_BYTES: usize = 8192;
/// Shutdown grace poll step (production-only pacing; no test timing
/// depends on it — cooperative children exit at once, stubborn ones
/// never do).
const GRACE_POLL_STEP: Duration = Duration::from_millis(1);
/// Window between the cooperative cancel notification and the kill of
/// a stopped call's child: long enough for the child to process the
/// frame and group-kill its own in-flight descendants, short enough
/// that a stop still settles promptly.
const CANCEL_NOTIFY_GRACE: Duration = Duration::from_millis(500);
/// Newest bytes of the captured stderr ring shown in `Display`: the
/// ring stays bounded by `SuperviseConfig::stderr_cap_bytes`, and the
/// rendered line stays bounded too.
const DISPLAY_STDERR_TAIL_BYTES: usize = 512;
/// Response-wait poll step: short enough that the caller can repaint
/// and read the keyboard between polls, long enough that a chatty
/// child does not spin the loop. The cadence Pi's loader ticks at,
/// and the cadence the provider's own read yields at.
const CALL_POLL_STEP: Duration = Duration::from_millis(80);
/// Fire-and-forget notification write deadline: long enough to
/// write a small event into a healthy pipe, short enough that a
/// child not draining stdin cannot park the caller.
const NOTIFY_DEADLINE: Duration = Duration::from_millis(250);

/// Supervision tuning. Zero durations are legal (tests use them so no
/// test ever sleeps); production defaults are conservative.
#[derive(Debug, Clone)]
pub struct SuperviseConfig {
    /// Deadline for the single handshake-response frame after spawn.
    pub handshake_deadline: Duration,
    /// Grace between stdin-close and kill during shutdown.
    pub shutdown_grace: Duration,
    /// Last-N-bytes kept from each child's stderr.
    pub stderr_cap_bytes: usize,
    /// Extra spawn attempts after the first failure.
    pub max_restarts: u32,
    /// Restart delay base: attempt `n` waits `min(base * 2^n, max)`.
    pub restart_base: Duration,
    /// Restart delay cap.
    pub restart_max: Duration,
}

impl Default for SuperviseConfig {
    fn default() -> Self {
        Self {
            handshake_deadline: Duration::from_secs(5),
            shutdown_grace: Duration::from_secs(1),
            stderr_cap_bytes: 64 * 1024,
            max_restarts: 3,
            restart_base: Duration::from_millis(50),
            restart_max: Duration::from_secs(1),
        }
    }
}

/// Pure restart-delay policy: attempt `n` waits `min(base * 2^n, max)`.
/// Saturating — never wraps, never sleeps, unit-tested directly.
#[derive(Debug, Clone, Copy)]
pub struct BackoffPolicy {
    base: Duration,
    max: Duration,
}

impl BackoffPolicy {
    pub fn new(base: Duration, max: Duration) -> Self {
        Self { base, max }
    }

    pub fn delay_for_attempt(&self, attempt: u32) -> Duration {
        // O(1): shift, saturate, then cap. Shifting by >= 32 would
        // overflow u32, so clamp the factor there directly.
        let factor: u32 = if attempt >= 32 {
            u32::MAX
        } else {
            1u32 << attempt
        };
        self.base
            .checked_mul(factor)
            .unwrap_or(Duration::MAX)
            .min(self.max)
    }
}

/// What a running call consults while it waits for its response.
///
/// The wait yields. A child that is slow — or stuck — must not hold
/// the caller for the whole deadline: the caller has a frame to
/// repaint and a keyboard to read. So the wait polls, and on every
/// poll it hands the turn back through this control.
pub trait CallControl {
    /// Called when the wait yields without an answer.
    ///
    /// The caller repaints and reads the keyboard here. It returns
    /// true when the caller wants the call stopped: a stop pressed
    /// while the child was quiet is a cancel, never the timeout it
    /// raced with.
    fn on_yield(&mut self) -> bool;
}

/// A control that never stops a call: the shape a caller that only
/// wants the blocking wait gets.
struct InertControl;

impl CallControl for InertControl {
    fn on_yield(&mut self) -> bool {
        false
    }
}

/// Terminal supervision failures. Every variant leads with the plugin
/// id; fatal paths also carry the bounded stderr tail for diagnosis.
/// `Clone` supports restart bookkeeping (last error is reported on
/// budget exhaustion).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SuperviseError {
    /// Program is not absolute: the host never searches `PATH`.
    AbsolutePathRequired { plugin: PluginId, program: String },
    /// `Command::spawn` itself failed; no child exists.
    SpawnFailed {
        plugin: PluginId,
        program: String,
        reason: String,
    },
    /// A child for this id is already registered; spawn is not a
    /// replacement (replacement would orphan the first lifetime).
    AlreadyRunning { plugin: PluginId },
    /// No child registered for this id.
    UnknownPlugin { plugin: PluginId },
    /// No handshake response within the deadline. Child killed, reaped,
    /// removed.
    HandshakeTimeout {
        plugin: PluginId,
        after: Duration,
        stderr: Vec<u8>,
    },
    /// The first frame failed validation. Child killed, reaped, removed.
    HandshakeRejected {
        plugin: PluginId,
        reason: String,
        stderr: Vec<u8>,
    },
    /// The child exited before completing the handshake. Reaped.
    ExitedDuringHandshake {
        plugin: PluginId,
        status: Option<i32>,
        stderr: Vec<u8>,
    },
    /// Malformed stdout after a healthy handshake. Child killed, reaped,
    /// removed.
    MalformedOutput {
        plugin: PluginId,
        reason: String,
        stderr: Vec<u8>,
    },
    /// No correlated response within the call deadline. Child killed,
    /// reaped, removed.
    CallTimeout {
        plugin: PluginId,
        id: String,
        after: Duration,
        stderr: Vec<u8>,
    },
    /// The caller stopped the call before it ended. Child killed,
    /// reaped, removed: the call's effects are unknown, exactly as
    /// they are for a timeout — the difference is who stopped it.
    CallCancelled {
        plugin: PluginId,
        id: String,
        stderr: Vec<u8>,
    },
    /// The child exited with a call outstanding. Reaped, removed.
    ExitedDuringCall {
        plugin: PluginId,
        id: String,
        status: Option<i32>,
        stderr: Vec<u8>,
    },
    /// Success bytes exceeded the per-call budget. Truncation would be a
    /// silent lie, so the child is killed, reaped, and removed.
    CallOutputLimit {
        plugin: PluginId,
        id: String,
        stderr: Vec<u8>,
    },
    /// A call-shaped frame failed local validation before any I/O; the
    /// child is untouched and stays registered.
    InvalidCall { plugin: PluginId, reason: String },
    /// Stdin broke mid-call on a child that still looks alive.
    CallIo {
        plugin: PluginId,
        id: String,
        reason: String,
    },
    /// `spawn_supervised` spent its restart budget. Carries the attempt
    /// count and the last failure.
    RestartBudgetExhausted {
        plugin: PluginId,
        attempts: u32,
        last: Box<SuperviseError>,
    },
}

impl SuperviseError {
    /// Lifecycle stage this failure stopped at: spawn/handshake, an
    /// in-flight call, or the restart budget. Hosts render the member
    /// (the plugin id) and this stage in their lifecycle diagnostics.
    pub fn stage(&self) -> SuperviseStage {
        match self {
            Self::AbsolutePathRequired { .. }
            | Self::SpawnFailed { .. }
            | Self::AlreadyRunning { .. }
            | Self::HandshakeTimeout { .. }
            | Self::HandshakeRejected { .. }
            | Self::ExitedDuringHandshake { .. } => SuperviseStage::Handshake,
            Self::UnknownPlugin { .. }
            | Self::MalformedOutput { .. }
            | Self::CallTimeout { .. }
            | Self::CallCancelled { .. }
            | Self::ExitedDuringCall { .. }
            | Self::CallOutputLimit { .. }
            | Self::InvalidCall { .. }
            | Self::CallIo { .. } => SuperviseStage::Call,
            Self::RestartBudgetExhausted { .. } => SuperviseStage::Restart,
        }
    }

    /// Stable variant name for diagnostics and transport heads that
    /// must pin the exact failure kind without relying on prose.
    pub fn variant(&self) -> &'static str {
        match self {
            Self::AbsolutePathRequired { .. } => "AbsolutePathRequired",
            Self::SpawnFailed { .. } => "SpawnFailed",
            Self::AlreadyRunning { .. } => "AlreadyRunning",
            Self::UnknownPlugin { .. } => "UnknownPlugin",
            Self::HandshakeTimeout { .. } => "HandshakeTimeout",
            Self::HandshakeRejected { .. } => "HandshakeRejected",
            Self::ExitedDuringHandshake { .. } => "ExitedDuringHandshake",
            Self::MalformedOutput { .. } => "MalformedOutput",
            Self::CallTimeout { .. } => "CallTimeout",
            Self::CallCancelled { .. } => "CallCancelled",
            Self::ExitedDuringCall { .. } => "ExitedDuringCall",
            Self::CallOutputLimit { .. } => "CallOutputLimit",
            Self::InvalidCall { .. } => "InvalidCall",
            Self::CallIo { .. } => "CallIo",
            Self::RestartBudgetExhausted { .. } => "RestartBudgetExhausted",
        }
    }
}

/// The supervision phase a [`SuperviseError`] stopped at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SuperviseStage {
    /// Spawn or the protocol handshake before the child is registered.
    Handshake,
    /// One supervised call after a healthy handshake.
    Call,
    /// A [`Supervisor::spawn_supervised`] restart budget was spent.
    Restart,
}

impl SuperviseStage {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Handshake => "handshake",
            Self::Call => "call",
            Self::Restart => "restart",
        }
    }
}

impl core::fmt::Display for SuperviseStage {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Render at most the newest [`DISPLAY_STDERR_TAIL_BYTES`] bytes of the
/// captured stderr ring as one flattened line. The ring itself stays
/// bounded by [`SuperviseConfig::stderr_cap_bytes`]; this excerpt keeps
/// a rendered error line bounded too.
fn stderr_tail_suffix(stderr: &[u8]) -> String {
    if stderr.is_empty() {
        return String::new();
    }
    let start = stderr.len().saturating_sub(DISPLAY_STDERR_TAIL_BYTES);
    let tail = String::from_utf8_lossy(&stderr[start..]);
    let mut flattened = String::with_capacity(tail.len());
    for character in tail.chars() {
        if character.is_control() {
            if !flattened.ends_with(' ') {
                flattened.push(' ');
            }
        } else if character == ' ' && flattened.ends_with(' ') {
            continue;
        } else {
            flattened.push(character);
        }
    }
    let text = flattened.trim();
    if text.is_empty() {
        String::new()
    } else {
        format!(" (stderr tail: {text})")
    }
}

impl core::fmt::Display for SuperviseError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::AbsolutePathRequired { plugin, program } => {
                write!(f, "plugin {plugin}: program {program:?} is not absolute")
            }
            Self::SpawnFailed {
                plugin,
                program,
                reason,
            } => {
                write!(f, "plugin {plugin}: spawn {program:?} failed: {reason}")
            }
            Self::AlreadyRunning { plugin } => {
                write!(f, "plugin {plugin}: child already running")
            }
            Self::UnknownPlugin { plugin } => {
                write!(f, "plugin {plugin}: no supervised child")
            }
            Self::HandshakeTimeout {
                plugin,
                after,
                stderr,
            } => {
                write!(
                    f,
                    "plugin {plugin}: handshake timed out after {after:?}{}",
                    stderr_tail_suffix(stderr)
                )
            }
            Self::HandshakeRejected {
                plugin,
                reason,
                stderr,
            } => {
                write!(
                    f,
                    "plugin {plugin}: handshake rejected: {reason}{}",
                    stderr_tail_suffix(stderr)
                )
            }
            Self::ExitedDuringHandshake {
                plugin,
                status,
                stderr,
            } => {
                write!(
                    f,
                    "plugin {plugin}: exited during handshake: {}{}",
                    exit_text(*status),
                    stderr_tail_suffix(stderr)
                )
            }
            Self::MalformedOutput {
                plugin,
                reason,
                stderr,
            } => {
                write!(
                    f,
                    "plugin {plugin}: malformed output: {reason}{}",
                    stderr_tail_suffix(stderr)
                )
            }
            Self::CallTimeout {
                plugin,
                id,
                after,
                stderr,
            } => {
                write!(
                    f,
                    "plugin {plugin}: call {id:?} timed out after {after:?}{}",
                    stderr_tail_suffix(stderr)
                )
            }
            Self::CallCancelled { plugin, id, stderr } => {
                write!(
                    f,
                    "plugin {plugin}: call {id:?} was cancelled{}",
                    stderr_tail_suffix(stderr)
                )
            }
            Self::ExitedDuringCall {
                plugin,
                id,
                status,
                stderr,
            } => {
                write!(
                    f,
                    "plugin {plugin}: call {id:?} lost its child: {}{}",
                    exit_text(*status),
                    stderr_tail_suffix(stderr)
                )
            }
            Self::CallOutputLimit { plugin, id, stderr } => {
                write!(
                    f,
                    "plugin {plugin}: call {id:?} exceeded the output budget{}",
                    stderr_tail_suffix(stderr)
                )
            }
            Self::InvalidCall { plugin, reason } => {
                write!(f, "plugin {plugin}: invalid call: {reason}")
            }
            Self::CallIo { plugin, id, reason } => {
                write!(f, "plugin {plugin}: call {id:?} I/O failed: {reason}")
            }
            Self::RestartBudgetExhausted {
                plugin,
                attempts,
                last,
            } => {
                write!(
                    f,
                    "plugin {plugin}: restart budget exhausted after {attempts} attempts: {last}"
                )
            }
        }
    }
}
impl std::error::Error for SuperviseError {}

fn exit_text(status: Option<i32>) -> String {
    match status {
        Some(code) => format!("exit code {code}"),
        None => "terminated by signal".to_string(),
    }
}

/// Idempotent shutdown outcome. `reaped` is always true here: explicit
/// shutdown never leaves a zombie (only `Drop`'s best-effort kill can,
/// and only until host exit — prefer shutdown).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShutdownReport {
    pub plugin: PluginId,
    /// False when no child was registered: shutdown stays total.
    pub was_running: bool,
    /// True when the child exited during the grace window.
    pub graceful: bool,
    /// Exit code when known (`None` = signaled or never ran).
    pub status: Option<i32>,
    /// True when the supervisor had to kill.
    pub killed: bool,
    pub reaped: bool,
}

/// A plugin error response: an ordinary outcome, not a supervision
/// failure. The child stays registered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallFailure {
    pub code: i32,
    pub message: String,
}

/// Last-N-bytes stderr ring shared with the drain thread.
#[derive(Debug, Default)]
struct StderrTail {
    bytes: Vec<u8>,
    truncated: bool,
}

impl StderrTail {
    fn push(&mut self, chunk: &[u8], cap: usize) {
        self.bytes.extend_from_slice(chunk);
        if self.bytes.len() > cap {
            let excess = self.bytes.len() - cap;
            self.bytes.drain(..excess);
            self.truncated = true;
        }
    }

    fn snapshot(&self) -> Vec<u8> {
        self.bytes.clone()
    }
}

enum PumpMessage {
    Frame(Frame),
    /// A complete error frame that the framing rules refused, whose
    /// id and code are still readable: it settles that call as a
    /// failure and the connection survives. The frozen v0 token
    /// rule is unchanged — the response is delivered as a
    /// per-call failure, never as a valid frame.
    BadError {
        id: String,
        code: i32,
    },
    /// Decoder fault or read error: the connection is dead.
    Fault(String),
    /// Clean EOF with no partial line.
    Eof,
}

/// A registered child: pipes shared (`Arc`) so session-level
/// cancellation can signal and terminate without the supervisor lock,
/// plus the pump threads (which exit on the EOF that follows a kill).
#[derive(Debug)]
struct RunningChild {
    proc_: Arc<Mutex<Child>>,
    stdin: Option<Arc<Mutex<ChildStdin>>>,
    frames: mpsc::Receiver<PumpMessage>,
    stderr: Arc<Mutex<StderrTail>>,
    next_call: u64,
}

/// Locks through poison: a poisoned handle means a previous holder
/// panicked, and a kill, reap, or notify is still the right
/// best-effort action on the live OS resource underneath.
fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

/// Pre-distributed child control: a clone of the shared process and
/// stdin handles, handed out at admit time so cancellation can signal
/// (`try_notify`) and terminate (`terminate`) without ever blocking on
/// the supervisor lock — even while a worker thread sits inside a long
/// call on the same child.
#[derive(Debug, Clone)]
pub struct ChildControl {
    plugin: PluginId,
    proc_: Arc<Mutex<Child>>,
    stdin: Option<Arc<Mutex<ChildStdin>>>,
}

impl ChildControl {
    pub fn plugin(&self) -> &PluginId {
        &self.plugin
    }

    /// Best-effort cooperative signal: one `name` event frame carrying
    /// `body`, written only when the stdin lock is free. Returns false
    /// when there is no stdin, the writer is busy, or the frame/write
    /// fails — the caller escalates instead of waiting.
    ///
    /// The write itself is deadline-bounded (the same
    /// [`write_request`] discipline as the call path): a child that
    /// stops draining stdin fills the pipe, and a direct `write_all`
    /// would park this thread forever — contradicting the
    /// fire-and-forget contract callers (the hooks doc) rely on.
    pub fn try_notify(&self, name: &str, body: &[u8]) -> bool {
        let Some(stdin) = self.stdin.as_ref() else {
            return false;
        };
        // Fail fast when the writer is busy, like before: `write_
        // request_try` takes the lock on the writer thread with
        // `try_lock`, so busy reads as an immediate `false` with no
        // TOCTOU window between a separate busy check and the write
        // request (a check-then-drop guard let two notifies both
        // pass and contend on the same mutex).
        let frame = match Frame::new(
            FrameKind::Notification,
            Payload::Event {
                name: name.to_string(),
                body: body.to_vec(),
            },
        ) {
            Ok(frame) => frame,
            Err(_) => return false,
        };
        let line = match encode_frame(&frame) {
            Ok(line) => line,
            Err(_) => return false,
        };
        matches!(
            write_request_try(Some(stdin), line.into_bytes(), NOTIFY_DEADLINE),
            RequestWrite::Complete(Ok(()))
        )
    }

    /// Kill followed by a blocking reap. Called after a kill decision,
    /// so the wait returns promptly; returns the exit code when known.
    pub fn terminate(&self) -> Option<i32> {
        RunningChild::kill_and_reap(&self.proc_)
    }
}

impl RunningChild {
    fn stderr_snapshot(&self) -> Vec<u8> {
        self.stderr
            .lock()
            .map(|tail| tail.snapshot())
            .unwrap_or_default()
    }

    /// Kills the child's whole process group, then reaps it.
    ///
    /// Every other subprocess boundary in the tree puts the child in its
    /// own group and kills the group (wisp-bash, mcps, skills); this
    /// crate did not, so a plugin that forked kept running with the user's
    /// uid, environment, and file descriptors after a call timeout, a
    /// shutdown, or a `Drop` — while `docs/design/wisp-architecture.md`
    /// claimed "supervised process groups with descendant-aware kill". The
    /// group is only signalled while the child is still running, so a
    /// reaped pid can never have its group id recycled into someone else's
    /// process.
    fn kill_and_reap_locked(child: &mut Child) -> Option<i32> {
        #[cfg(unix)]
        if child.try_wait().ok().flatten().is_none() {
            let pid = child.id();
            if let Some(pid) = Pid::from_raw(pid as i32) {
                let _ = kill_process_group(pid, Signal::KILL);
            }
        }
        let _ = child.kill();
        child.wait().ok().and_then(|status| status.code())
    }

    /// Collects the exit status where death is already evidenced (EOF
    /// or EPIPE on its pipes). A blocking reap: prompt, because the
    /// pipes are already closed. The kill fallback covers the
    /// dying-but-not-zombie window (fds close before the zombie
    /// transition) and hostile live children that closed their pipes;
    /// `None` then honestly means signaled or never ran.
    fn reap(proc_: &Arc<Mutex<Child>>) -> Option<i32> {
        // The guard drops at the end of this statement, before the
        // fallback below locks again (`std` mutexes are not
        // reentrant; a scrutinee-temporary guard would deadlock).
        let observed = lock(proc_).try_wait().ok().flatten().map(|s| s.code());
        match observed {
            Some(code) => code,
            None => {
                let mut child = lock(proc_);
                Self::kill_and_reap_locked(&mut child)
            }
        }
    }

    /// Best-effort kill followed by a blocking reap. Called after a
    /// kill decision, so the wait returns promptly.
    fn kill_and_reap(proc_: &Arc<Mutex<Child>>) -> Option<i32> {
        let mut child = lock(proc_);
        Self::kill_and_reap_locked(&mut child)
    }
}

/// Session owner of supervised plugin children, keyed by plugin id for
/// provenance. `Drop` kills any remainder best-effort; prefer explicit
/// [`Supervisor::shutdown_all`] so every child is reaped.
#[derive(Debug)]
pub struct Supervisor {
    config: SuperviseConfig,
    children: BTreeMap<PluginId, RunningChild>,
    /// Extra environment pairs layered onto every child this supervisor
    /// starts, on top of the inherited host environment. The host
    /// environment is the baseline, so a pair here overrides one name and
    /// leaves the rest untouched.
    child_env: Vec<(String, String)>,
}

impl Supervisor {
    pub fn new(config: SuperviseConfig) -> Self {
        Self {
            config,
            children: BTreeMap::new(),
            child_env: Vec::new(),
        }
    }

    /// Sets one extra environment pair for every child this supervisor
    /// starts, replacing any pair already set under the same name.
    ///
    /// A host that must tell a child something about the fan-out it came
    /// from -- the nesting depth, so the child's own fan-outs see the
    /// bound -- sets it here once, before the spawn. Doing it by writing
    /// the parent's own environment would be process-global mutation that
    /// outlives the call and races with nothing in particular; doing it by
    /// argv would put a state value in the argument vector, where the
    /// worker has to opt in to reading it.
    pub fn with_child_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        let key = key.into();
        let value = value.into();
        self.child_env.retain(|(existing, _)| *existing != key);
        self.child_env.push((key, value));
        self
    }

    pub fn config(&self) -> &SuperviseConfig {
        &self.config
    }

    /// True while a child is registered for this id.
    pub fn is_running(&self, plugin: &PluginId) -> bool {
        self.children.contains_key(plugin)
    }

    /// Registered child count (bounded metadata for tests/diagnostics).
    pub fn len(&self) -> usize {
        self.children.len()
    }

    pub fn is_empty(&self) -> bool {
        self.children.is_empty()
    }

    /// Bounded stderr tail plus whether the head was truncated. Errors
    /// only for unknown ids.
    pub fn stderr_tail(&self, plugin: &PluginId) -> Result<(Vec<u8>, bool), SuperviseError> {
        let Some(running) = self.children.get(plugin) else {
            return Err(SuperviseError::UnknownPlugin {
                plugin: plugin.clone(),
            });
        };
        let (bytes, truncated) = running
            .stderr
            .lock()
            .map(|tail| (tail.snapshot(), tail.truncated))
            .unwrap_or_default();
        Ok((bytes, truncated))
    }

    /// Spawns `program` with `args` and completes the handshake within
    /// the configured deadline. Any failure kills, reaps, and registers
    /// nothing.
    pub fn spawn(
        &mut self,
        plugin: PluginId,
        program: &Path,
        args: &[String],
    ) -> Result<(), SuperviseError> {
        if !program.is_absolute() {
            return Err(SuperviseError::AbsolutePathRequired {
                plugin,
                program: program.display().to_string(),
            });
        }
        if self.children.contains_key(&plugin) {
            return Err(SuperviseError::AlreadyRunning {
                plugin: plugin.clone(),
            });
        }
        let mut running = start_child(
            &plugin,
            program,
            args,
            &self.child_env,
            self.config.stderr_cap_bytes,
        )?;
        let outcome = handshake(&plugin, &mut running, &self.config.handshake_deadline);
        match outcome {
            Ok(()) => {
                self.children.insert(plugin, running);
                Ok(())
            }
            Err(error) => {
                let _ = RunningChild::kill_and_reap(&running.proc_);
                Err(error)
            }
        }
    }

    /// [`Supervisor::spawn`] with bounded restarts across spawn and
    /// handshake failures. Delays follow the pure [`BackoffPolicy`];
    /// exhaustion reports the attempt count and the last error.
    pub fn spawn_supervised(
        &mut self,
        plugin: PluginId,
        program: &Path,
        args: &[String],
    ) -> Result<(), SuperviseError> {
        // Shape refusals are deterministic: retrying cannot help.
        if !program.is_absolute() {
            return Err(SuperviseError::AbsolutePathRequired {
                plugin,
                program: program.display().to_string(),
            });
        }
        if self.children.contains_key(&plugin) {
            return Err(SuperviseError::AlreadyRunning {
                plugin: plugin.clone(),
            });
        }
        let backoff = BackoffPolicy::new(self.config.restart_base, self.config.restart_max);
        let mut attempts = 0;
        loop {
            attempts += 1;
            match self.spawn(plugin.clone(), program, args) {
                Ok(()) => return Ok(()),
                Err(error) => {
                    // A concurrently registered child cannot happen here
                    // (single-threaded owner), but refusing to retry a
                    // refusal keeps the loop honest if that changes.
                    if matches!(
                        error,
                        SuperviseError::AlreadyRunning { .. }
                            | SuperviseError::AbsolutePathRequired { .. }
                    ) {
                        return Err(error);
                    }
                    if attempts > self.config.max_restarts {
                        return Err(SuperviseError::RestartBudgetExhausted {
                            plugin: plugin.clone(),
                            attempts,
                            last: Box::new(error),
                        });
                    }
                    std::thread::sleep(backoff.delay_for_attempt(attempts - 1));
                }
            }
        }
    }

    /// One sequential call: writes the request, then waits up to
    /// `deadline` for the correlated response. Advisory events are
    /// ignored; anything fatal kills, reaps, and unregisters the child.
    /// A plugin error response returns `Ok(Err(CallFailure))` and the
    /// child stays registered.
    ///
    /// The wait does not yield: a caller that only wants the answer
    /// gets the answer and nothing else. Use
    /// [`Supervisor::call_with_control`] when the caller has a frame
    /// to repaint while the call runs.
    pub fn call(
        &mut self,
        plugin: &PluginId,
        method: &str,
        params: &[u8],
        deadline: Duration,
    ) -> Result<Result<Vec<u8>, CallFailure>, SuperviseError> {
        self.call_with_control(plugin, method, params, deadline, &mut InertControl)
    }

    /// One sequential call whose response wait yields.
    ///
    /// The same call, with the wait handing the turn back: the call's
    /// deadline and the caller's stop stay in the wait's own loop, so
    /// a poll that finds nothing is neither a timeout nor a failure.
    /// `control` is asked on every poll; a true answer stops the call
    /// before it ends and reports [`SuperviseError::CallCancelled`].
    pub fn call_with_control(
        &mut self,
        plugin: &PluginId,
        method: &str,
        params: &[u8],
        deadline: Duration,
        control: &mut dyn CallControl,
    ) -> Result<Result<Vec<u8>, CallFailure>, SuperviseError> {
        let Some(running) = self.children.get_mut(plugin) else {
            return Err(SuperviseError::UnknownPlugin {
                plugin: plugin.clone(),
            });
        };
        running.next_call += 1;
        let id = format!("c-{}", running.next_call);
        let line = call_line(plugin, method, params, &id)?;
        let started = Instant::now();
        // A pipe write can block after the child stops draining stdin.
        // Run it behind the same deadline as response waiting so a
        // misbehaving child cannot defeat the call bound. On timeout the
        // child is killed below, which closes the pipe and releases the
        // writer thread.
        let write_result = write_request(running.stdin.as_ref(), line.into_bytes(), deadline);
        match write_result {
            RequestWrite::TimedOut => {
                let stderr = running.stderr_snapshot();
                let _ = self.remove_and_reap(plugin);
                return Err(SuperviseError::CallTimeout {
                    plugin: plugin.clone(),
                    id,
                    after: deadline,
                    stderr,
                });
            }
            RequestWrite::Complete(Err(error))
                if error.kind() == std::io::ErrorKind::BrokenPipe =>
            {
                let status = RunningChild::reap(&running.proc_);
                let stderr = running.stderr_snapshot();
                self.reap_removed(plugin);
                return Err(SuperviseError::ExitedDuringCall {
                    plugin: plugin.clone(),
                    id,
                    status,
                    stderr,
                });
            }
            RequestWrite::Complete(Err(error)) => {
                // A partial frame poisons correlation. Retire the
                // connection even for non-EPIPE errors; never reuse a
                // stdin stream after an indeterminate write.
                let _ = self.remove_and_reap(plugin);
                return Err(SuperviseError::CallIo {
                    plugin: plugin.clone(),
                    id,
                    reason: error.to_string(),
                });
            }
            RequestWrite::Complete(Ok(())) => {}
        }
        let remaining = deadline
            .checked_sub(started.elapsed())
            .unwrap_or(Duration::ZERO);
        if remaining.is_zero() {
            let stderr = running.stderr_snapshot();
            let _ = self.remove_and_reap(plugin);
            return Err(SuperviseError::CallTimeout {
                plugin: plugin.clone(),
                id,
                after: deadline,
                stderr,
            });
        }
        match await_response(running, &id, remaining, deadline, control) {
            CallEvent::Correlated(outcome) => self.settle_call(plugin, id, outcome),
            CallEvent::PluginFailure(failure) => Ok(Err(failure)),
            CallEvent::Fatal(error) => {
                let fatal = self.attach_stderr_and_remove(plugin, error);
                Err(fatal)
            }
        }
    }

    /// Idempotent shutdown: closes stdin, waits out the grace window,
    /// then kills and reaps. Unknown ids report `was_running: false`.
    pub fn shutdown_plugin(&mut self, plugin: &PluginId) -> ShutdownReport {
        let Some(mut running) = self.children.remove(plugin) else {
            return ShutdownReport {
                plugin: plugin.clone(),
                was_running: false,
                graceful: false,
                status: None,
                killed: false,
                reaped: false,
            };
        };
        // Closing stdin is the graceful signal (fixture `exit-on-eof`
        // proves the path); the pumps see EOF after the child goes.
        // Outstanding control clones delay EOF until they drop, but the
        // grace window still bounds shutdown via kill.
        running.stdin.take();
        let waited = wait_grace(&running.proc_, self.config.shutdown_grace);
        let (graceful, status, killed) = match waited {
            Some(status) => (true, status.code(), false),
            None => (false, RunningChild::kill_and_reap(&running.proc_), true),
        };
        ShutdownReport {
            plugin: plugin.clone(),
            was_running: true,
            graceful,
            status,
            killed,
            reaped: true,
        }
    }

    /// Tears down the whole session, one idempotent report per child.
    pub fn shutdown_all(&mut self) -> Vec<ShutdownReport> {
        let ids: Vec<PluginId> = self.children.keys().cloned().collect();
        ids.iter().map(|id| self.shutdown_plugin(id)).collect()
    }

    /// Settles a correlated response: plugin errors are outcomes, output
    /// over budget kills the child.
    fn settle_call(
        &mut self,
        plugin: &PluginId,
        id: String,
        outcome: Result<Vec<u8>, RpcError>,
    ) -> Result<Result<Vec<u8>, CallFailure>, SuperviseError> {
        match outcome {
            Err(error) => Ok(Err(CallFailure {
                code: error.code,
                message: error.message,
            })),
            Ok(bytes) => {
                if CallOutputBudget::default().charge(bytes.len()).is_err() {
                    let stderr = self.dead_stderr(plugin);
                    let _ = self.remove_and_reap(plugin);
                    return Err(SuperviseError::CallOutputLimit {
                        plugin: plugin.clone(),
                        id,
                        stderr,
                    });
                }
                Ok(Ok(bytes))
            }
        }
    }

    /// Snapshot stderr while the entry still exists.
    fn dead_stderr(&self, plugin: &PluginId) -> Vec<u8> {
        self.children
            .get(plugin)
            .map(|running| running.stderr_snapshot())
            .unwrap_or_default()
    }

    /// Pre-distributed control for session-level cancellation: clones
    /// of the shared handles, usable without the supervisor lock.
    pub fn control_for(&self, plugin: &PluginId) -> Option<ChildControl> {
        self.children.get(plugin).map(|running| ChildControl {
            plugin: plugin.clone(),
            proc_: Arc::clone(&running.proc_),
            stdin: running.stdin.clone(),
        })
    }

    /// Reaps exited-but-unreaped entries without signaling anything:
    /// live children are never touched, so cancellation can tidy
    /// cooperative exits after the drain without disturbing workers.
    /// Returns the number of entries reaped.
    pub fn sweep_exited(&mut self) -> usize {
        let dead: Vec<PluginId> = self
            .children
            .iter()
            .filter_map(|(id, running)| match lock(&running.proc_).try_wait() {
                Ok(Some(_)) => Some(id.clone()),
                _ => None,
            })
            .collect();
        let mut reaped = 0;
        for id in dead {
            self.reap_removed(&id);
            reaped += 1;
        }
        reaped
    }

    /// Kills, reaps, and removes a live entry; returns the exit code.
    fn remove_and_reap(&mut self, plugin: &PluginId) -> Option<i32> {
        self.children
            .remove(plugin)
            .map(|running| RunningChild::kill_and_reap(&running.proc_))
            .unwrap_or(None)
    }

    /// Reaps and removes an entry whose child already exited (no kill).
    fn reap_removed(&mut self, plugin: &PluginId) {
        if let Some(removed) = self.children.remove(plugin) {
            let _ = lock(&removed.proc_).wait();
        }
    }

    /// Best-effort cooperative cancel before a fatal stop kills the
    /// child: plugins group-kill their own in-flight descendants on
    /// `eve/cancel`, which a bare group kill of the child would orphan.
    fn notify_cancel(&self, plugin: &PluginId, id: &str) -> bool {
        let Some(running) = self.children.get(plugin) else {
            return false;
        };
        let control = ChildControl {
            plugin: plugin.clone(),
            proc_: Arc::clone(&running.proc_),
            stdin: running.stdin.clone(),
        };
        control.try_notify(cancel::CANCEL_EVENT, id.as_bytes())
    }

    /// Completes a fatal call event: snapshots the bounded stderr tail
    /// first, then kills, reaps, and removes the entry.
    fn attach_stderr_and_remove(&mut self, plugin: &PluginId, error: FatalCall) -> SuperviseError {
        let stderr = self.dead_stderr(plugin);
        match error {
            FatalCall::Timeout { id, after } => {
                let _ = self.remove_and_reap(plugin);
                SuperviseError::CallTimeout {
                    plugin: plugin.clone(),
                    id,
                    after,
                    stderr,
                }
            }
            FatalCall::Malformed { reason } => {
                let _ = self.remove_and_reap(plugin);
                SuperviseError::MalformedOutput {
                    plugin: plugin.clone(),
                    reason,
                    stderr,
                }
            }
            FatalCall::Exited { id, status } => {
                self.reap_removed(plugin);
                SuperviseError::ExitedDuringCall {
                    plugin: plugin.clone(),
                    id,
                    status,
                    stderr,
                }
            }
            FatalCall::Cancelled { id } => {
                // A stop wins before the kill: the plugin's in-flight
                // call group-kills its own descendants on the
                // cooperative cancel, and killing the child alone
                // would orphan them (they sit in their own groups).
                let proc = self
                    .children
                    .get(plugin)
                    .map(|running| Arc::clone(&running.proc_));
                let notified = self.notify_cancel(plugin, &id);
                if notified {
                    if let Some(proc) = &proc {
                        let _ = wait_grace(proc, CANCEL_NOTIFY_GRACE);
                    }
                }
                let _ = self.remove_and_reap(plugin);
                SuperviseError::CallCancelled {
                    plugin: plugin.clone(),
                    id,
                    stderr,
                }
            }
        }
    }
}

impl Drop for Supervisor {
    /// Best-effort kill of any remainder. This reaps only children that
    /// are already dead — prefer [`Supervisor::shutdown_all`] so every
    /// child is reaped and no zombie waits on init.
    fn drop(&mut self) {
        while let Some((_, running)) = self.children.pop_first() {
            let mut proc_ = lock(&running.proc_);
            // Kill the GROUP and then BLOCK for the reap. `try_wait`
            // immediately after `SIGKILL` normally returns `Ok(None)`
            // — the child has not been reparented yet — so the old
            // code left one zombie per supervised plugin for the life
            // of the host process. Any owner that panics, returns
            // early, or `?`s while holding a Supervisor drops it here,
            // so this is the common path, not the rare one.
            RunningChild::kill_and_reap_locked(&mut proc_);
        }
    }
}

/// Waits out the grace window for a clean exit, locking per poll so
/// concurrent termination never waits out the grace. Returns the
/// status when the child exited in time, `None` on timeout.
fn wait_grace(proc_: &Arc<Mutex<Child>>, grace: Duration) -> Option<ExitStatus> {
    let started = Instant::now();
    loop {
        match lock(proc_).try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) => {}
            Err(_) => return None,
        }
        if started.elapsed() >= grace {
            return lock(proc_).try_wait().unwrap_or_default();
        }
        std::thread::sleep(GRACE_POLL_STEP);
    }
}

/// Spawns the child with piped stdio and starts the pump threads. The
/// caller owns handshake validation and failure cleanup.
fn start_child(
    plugin: &PluginId,
    program: &Path,
    args: &[String],
    env: &[(String, String)],
    stderr_cap: usize,
) -> Result<RunningChild, SuperviseError> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in env {
        command.env(key, value);
    }
    #[cfg(unix)]
    {
        // Own process group: the kill paths signal the group, so anything
        // the plugin forks dies with it.
        command.process_group(0);
    }
    let mut child = command
        .spawn()
        .map_err(|error| SuperviseError::SpawnFailed {
            plugin: plugin.clone(),
            program: program.display().to_string(),
            reason: error.to_string(),
        })?;
    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let (frames_tx, frames_rx) = mpsc::sync_channel(PUMP_CHANNEL_BOUND);
    if let Some(stdout) = stdout {
        std::thread::Builder::new()
            .name(format!("wisp-pump-{plugin}"))
            .spawn(move || pump_stdout(stdout, frames_tx))
            .map_err(|error| {
                RunningChild::kill_and_reap_locked(&mut child);
                SuperviseError::SpawnFailed {
                    plugin: plugin.clone(),
                    program: program.display().to_string(),
                    reason: format!("pump thread: {error}"),
                }
            })?;
    } else {
        // Same cleanup as every other failure in this function: kill
        // the process GROUP and reap. `child.kill()` alone left a
        // plugin that had already forked running with the user's uid
        // and inherited fds, while `spawn` returned a clean
        // `SpawnFailed` — the one failure arm that leaked descendants.
        RunningChild::kill_and_reap_locked(&mut child);
        return Err(SuperviseError::SpawnFailed {
            plugin: plugin.clone(),
            program: program.display().to_string(),
            reason: "stdout pipe missing".to_string(),
        });
    }
    let tail = Arc::new(Mutex::new(StderrTail::default()));
    if let Some(stderr) = stderr {
        let tail_clone = Arc::clone(&tail);
        std::thread::Builder::new()
            .name(format!("wisp-drain-{plugin}"))
            .spawn(move || drain_stderr(stderr, tail_clone, stderr_cap))
            .map_err(|error| {
                RunningChild::kill_and_reap_locked(&mut child);
                SuperviseError::SpawnFailed {
                    plugin: plugin.clone(),
                    program: program.display().to_string(),
                    reason: format!("drain thread: {error}"),
                }
            })?;
    }
    Ok(RunningChild {
        proc_: Arc::new(Mutex::new(child)),
        stdin: stdin.map(|stdin| Arc::new(Mutex::new(stdin))),
        frames: frames_rx,
        stderr: tail,
        next_call: 0,
    })
}

/// Reads stdout bytes, assembling one LF-terminated line at a time
/// and decoding each with the production framing rules. One framing
/// fault (not the `BadError` recovery below) ends this connection:
/// the thread reports it once and exits.
fn pump_stdout(mut stdout: ChildStdout, frames: mpsc::SyncSender<PumpMessage>) {
    use pluginapi::MAX_FRAME_BYTES;
    let cap = MAX_FRAME_BYTES as usize;
    let mut chunk = vec![0u8; PUMP_CHUNK_BYTES];
    // Raw bytes of the current incomplete line (without the
    // terminating LF), capped one byte below the wire cap so a
    // cap-sized line plus its LF stays inside the same budget the
    // production decoder allows.
    let mut line: Vec<u8> = Vec::new();
    loop {
        match stdout.read(&mut chunk) {
            Ok(0) => {
                if line.is_empty() {
                    // Clean EOF with no partial line.
                    let _ = frames.send(PumpMessage::Eof);
                } else {
                    // EOF mid-line is a truncated frame.
                    let _ = frames.send(PumpMessage::Fault(format!(
                        "truncated output: {:?}",
                        pluginapi::FrameError::Malformed
                    )));
                }
                return;
            }
            Ok(read) => {
                for &byte in &chunk[..read] {
                    if byte == b'\n' {
                        line.push(byte);
                        if pump_handle_line(&line, &frames).is_err() {
                            return;
                        }
                        line.clear();
                        continue;
                    }
                    if line.len() >= cap - 1 {
                        let _ = frames.send(PumpMessage::Fault(format!(
                            "framing: {:?}",
                            pluginapi::FrameError::Oversize(cap)
                        )));
                        return;
                    }
                    line.push(byte);
                }
            }
            Err(error) => {
                let _ = frames.send(PumpMessage::Fault(format!("stdout read: {error}")));
                return;
            }
        }
    }
}

/// Decodes one complete line; a decodable frame goes out as-is and a
/// complete-but-invalid error frame is recovered into a `BadError`
/// (the connection survives); anything else is the framing fault
/// that ends the connection, reported exactly as the production
/// decoder reports it.
fn pump_handle_line(line: &[u8], frames: &mpsc::SyncSender<PumpMessage>) -> Result<(), ()> {
    match pluginapi::decode_frame(line) {
        Ok(frame) => {
            if frames.send(PumpMessage::Frame(frame)).is_err() {
                return Err(());
            }
            Ok(())
        }
        Err(error) => {
            if let Some((id, code)) = recover_error_frame(line) {
                return if frames.send(PumpMessage::BadError { id, code }).is_err() {
                    Err(())
                } else {
                    Ok(())
                };
            }
            let _ = frames.send(PumpMessage::Fault(format!("framing: {error:?}")));
            Err(())
        }
    }
}

/// Extracts `(id, code)` from a complete error frame the framing
/// rules refused: only the canonical produced shape is recovered —
/// `{"error":{"code":<int>,...},"id":"<id>",...}` with plain,
/// token-valid id bytes — so the recovery never guesses at an
/// arbitrary line. Anything else (not UTF-8, not the canonical
/// prefix, an id carrying the framing layer's own escape sets) is
/// not an error frame at all and keeps the fatal behavior.
fn recover_error_frame(line: &[u8]) -> Option<(String, i32)> {
    // The whole line, byte-exact: the encoder emits
    // `{"error":{"code":<int>,"message":"<m>"},"id":"<s>",
    // "jsonrpc":"2.0"}` + LF, so any line deviating from that
    // skeleton at any position stops being an error frame this
    // host could have sent and keeps the fatal behavior.
    let mut rest = line;
    rest = rest.strip_prefix(b"{\"error\":{\"code\":")?;
    // Integer code, ASCII, tight left edge.
    let mut i = 0;
    if rest.first() == Some(&b'-') {
        i = 1;
    }
    let digits_start = i;
    while rest.get(i).is_some_and(|byte| byte.is_ascii_digit()) {
        i += 1;
    }
    if i == digits_start {
        return None;
    }
    let code: i32 = core::str::from_utf8(&rest[..i]).ok()?.parse().ok()?;
    rest = rest[i..].strip_prefix(b",\"message\":\"")?;
    // JSON string member: escapes consume their whole sequence,
    // an unescaped quote ends the string, raw controls are never
    // canonical.
    // The whole line must be valid UTF-8 before any of it is
    // structural: inside a message, any byte at or above 0x20 is
    // string content (multibyte chars included), and only raw
    // controls, an unescaped quote, or a bad escape stop the scan.
    let line = core::str::from_utf8(line).ok()?;
    let _ = line;
    let mut i = 0;
    while i < rest.len() {
        match rest[i] {
            b'"' => break,
            b'\\' => match rest.get(i + 1) {
                Some(b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't') => {
                    i += 2;
                }
                Some(b'u')
                    if rest
                        .get(i + 2..i + 6)
                        .is_some_and(|hex| hex.iter().all(|byte| byte.is_ascii_hexdigit())) =>
                {
                    i += 6;
                }
                _ => return None,
            },
            0x20.. => i += 1,
            _ => return None,
        }
    }
    if i >= rest.len() {
        return None;
    }
    rest = rest[i..].strip_prefix(b"\"},\"id\":\"")?;
    // Top-level id, closed by the next quote, then the fixed
    // trailer, then the LF and nothing else.
    if rest.is_empty() {
        return None;
    }
    let id_end = rest.iter().position(|byte| *byte == b'"')?;
    let id = &rest[..id_end];
    let token = !id.is_empty()
        && id.len() <= 128
        && id
            .iter()
            .all(|byte| (32..=126).contains(byte) && *byte != b'"' && *byte != b'\\');
    if !token {
        return None;
    }
    if rest[id_end..] == *b"\",\"jsonrpc\":\"2.0\"}\n" {
        Some((String::from_utf8(id.to_vec()).ok()?, code))
    } else {
        None
    }
}

/// Drains stderr into the shared last-N-bytes ring. Never blocks the
/// child beyond a full OS pipe's natural backpressure (the ring always
/// consumes).
fn drain_stderr(mut stderr: std::process::ChildStderr, tail: Arc<Mutex<StderrTail>>, cap: usize) {
    let mut chunk = vec![0u8; PUMP_CHUNK_BYTES];
    loop {
        match stderr.read(&mut chunk) {
            Ok(0) => return,
            Ok(read) => {
                if let Ok(mut guard) = tail.lock() {
                    guard.push(&chunk[..read], cap);
                }
            }
            Err(_) => return,
        }
    }
}

/// Writes the handshake request and reads exactly one frame back within
/// `deadline`. The caller kills and reaps on any error.
fn handshake(
    plugin: &PluginId,
    running: &mut RunningChild,
    deadline: &Duration,
) -> Result<(), SuperviseError> {
    let (mut state, request) =
        HostHandshake::begin("h1").map_err(|error| SuperviseError::HandshakeRejected {
            plugin: plugin.clone(),
            reason: error.to_string(),
            stderr: running.stderr_snapshot(),
        })?;
    let line = encode_frame(&request).map_err(|error| SuperviseError::HandshakeRejected {
        plugin: plugin.clone(),
        reason: error.to_string(),
        stderr: running.stderr_snapshot(),
    })?;
    let write_result = if let Some(stdin) = running.stdin.as_ref() {
        let mut stdin = lock(stdin);
        stdin
            .write_all(line.as_bytes())
            .and_then(|()| stdin.flush())
    } else {
        Ok(())
    };
    write_result.map_err(|error| {
        // BrokenPipe evidences death: reap blocking for the
        // true status. Any other write failure poisons a
        // connection we cannot talk to.
        if error.kind() == std::io::ErrorKind::BrokenPipe {
            SuperviseError::ExitedDuringHandshake {
                plugin: plugin.clone(),
                status: RunningChild::reap(&running.proc_),
                stderr: running.stderr_snapshot(),
            }
        } else {
            SuperviseError::HandshakeRejected {
                plugin: plugin.clone(),
                reason: format!("handshake write: {error}"),
                stderr: running.stderr_snapshot(),
            }
        }
    })?;
    // Exactly one frame is expected (any frame settles the handshake
    // immediately), so a single bounded receive replaces a loop.
    let started = Instant::now();
    let remaining = deadline
        .checked_sub(started.elapsed())
        .unwrap_or(Duration::ZERO);
    if remaining.is_zero() {
        return Err(SuperviseError::HandshakeTimeout {
            plugin: plugin.clone(),
            after: *deadline,
            stderr: running.stderr_snapshot(),
        });
    }
    match running.frames.recv_timeout(remaining) {
        Ok(PumpMessage::Frame(frame)) => {
            state
                .accept(&frame)
                .map_err(|error| SuperviseError::HandshakeRejected {
                    plugin: plugin.clone(),
                    reason: error.to_string(),
                    stderr: running.stderr_snapshot(),
                })
        }
        Ok(PumpMessage::Fault(reason)) => {
            // A live child that wrote garbage still gets killed by
            // the caller; report the framing fault either way.
            Err(SuperviseError::HandshakeRejected {
                plugin: plugin.clone(),
                reason,
                stderr: running.stderr_snapshot(),
            })
        }
        Ok(PumpMessage::BadError { code, .. }) => {
            // An invalid error frame before the handshake settles no
            // call: there is no call to fail, so the plugin's
            // handshake is simply rejected, as with any other
            // pre-ready deviation.
            Err(SuperviseError::HandshakeRejected {
                plugin: plugin.clone(),
                reason: format!("non-conforming error frame during handshake (code {code})"),
                stderr: running.stderr_snapshot(),
            })
        }
        Ok(PumpMessage::Eof) => Err(SuperviseError::ExitedDuringHandshake {
            plugin: plugin.clone(),
            status: RunningChild::reap(&running.proc_),
            stderr: running.stderr_snapshot(),
        }),
        Err(mpsc::RecvTimeoutError::Timeout) => Err(SuperviseError::HandshakeTimeout {
            plugin: plugin.clone(),
            after: *deadline,
            stderr: running.stderr_snapshot(),
        }),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(SuperviseError::ExitedDuringHandshake {
            plugin: plugin.clone(),
            status: RunningChild::reap(&running.proc_),
            stderr: running.stderr_snapshot(),
        }),
    }
}

/// Builds and validates one request line before any I/O: a malformed
/// call never touches the child, which stays registered.
fn call_line(
    plugin: &PluginId,
    method: &str,
    params: &[u8],
    id: &str,
) -> Result<String, SuperviseError> {
    let frame = Frame::new(
        FrameKind::Request,
        Payload::Call {
            method: method.to_string(),
            id: id.to_string(),
            params: params.to_vec(),
        },
    )
    .map_err(|error| SuperviseError::InvalidCall {
        plugin: plugin.clone(),
        reason: error.to_string(),
    })?;
    encode_frame(&frame).map_err(|error| SuperviseError::InvalidCall {
        plugin: plugin.clone(),
        reason: error.to_string(),
    })
}

/// One pump outcome for a call wait. Borrow-free so the supervisor can
/// mutate (kill, reap, remove) while settling.
enum RequestWrite {
    Complete(std::io::Result<()>),
    TimedOut,
}

enum CallEvent {
    Correlated(Result<Vec<u8>, RpcError>),
    PluginFailure(CallFailure),
    Fatal(FatalCall),
}

/// Fatal call outcomes; the supervisor attaches the stderr snapshot and
/// removes the entry uniformly via `attach_stderr_and_remove`.
///
/// `Cancelled` is the caller's own stop: the child is killed and reaped
/// like any other terminal call, so the call's effects are unknown.
enum FatalCall {
    Timeout { id: String, after: Duration },
    Malformed { reason: String },
    Exited { id: String, status: Option<i32> },
    Cancelled { id: String },
}

/// Performs a bounded pipe write. A dedicated thread keeps the
/// supervisor's deadline enforceable even when the OS pipe is full;
/// killing the child on timeout closes the pipe and lets the thread
/// finish without retaining a reusable, partially framed connection.
fn write_request(
    stdin: Option<&Arc<Mutex<ChildStdin>>>,
    bytes: Vec<u8>,
    deadline: Duration,
) -> RequestWrite {
    write_request_with_lock(stdin, bytes, deadline, false)
}

/// Like [`write_request`], but fails fast instead of queueing: the
/// writer thread takes the stdin lock with `try_lock` and reports
/// `Err` when anything owns it at that instant. `try_notify`
/// relies on this: a bounded wait behind the call path's own write
/// would contradict its fire-and-forget contract, and a check-then-
/// drop dance can only race (two notifies both pass, then contend
/// on the same lock).
fn write_request_try(
    stdin: Option<&Arc<Mutex<ChildStdin>>>,
    bytes: Vec<u8>,
    deadline: Duration,
) -> RequestWrite {
    write_request_with_lock(stdin, bytes, deadline, true)
}

fn write_request_with_lock(
    stdin: Option<&Arc<Mutex<ChildStdin>>>,
    bytes: Vec<u8>,
    deadline: Duration,
    try_only: bool,
) -> RequestWrite {
    let Some(stdin) = stdin else {
        return RequestWrite::Complete(Ok(()));
    };
    let stdin = Arc::clone(stdin);
    let (tx, rx) = mpsc::sync_channel(1);
    let spawned = thread::Builder::new()
        .name("wisp-request-writer".to_string())
        .spawn(move || {
            let result = (|| {
                let mut guard = if try_only {
                    match stdin.try_lock() {
                        Ok(guard) => guard,
                        Err(_) => {
                            return Err(std::io::Error::other("stdin lock is busy"));
                        }
                    }
                } else {
                    lock(&stdin)
                };
                guard.write_all(&bytes).and_then(|()| guard.flush())
            })();
            let _ = tx.send(result);
        });
    if spawned.is_err() {
        return RequestWrite::Complete(Err(std::io::Error::other(
            "request writer thread could not start",
        )));
    }
    match rx.recv_timeout(deadline) {
        Ok(result) => RequestWrite::Complete(result),
        Err(mpsc::RecvTimeoutError::Timeout) => RequestWrite::TimedOut,
        Err(mpsc::RecvTimeoutError::Disconnected) => RequestWrite::Complete(Err(
            std::io::Error::other("request writer thread disconnected"),
        )),
    }
}

/// Drains pump messages until the correlated response arrives or the
/// wait fails. Advisory events are ignored; a response for any other
/// id, an unexpected kind, a decoder fault on a live child, EOF, a
/// dropped pump, or the deadline itself are all fatal to the
/// connection. A fault on an already-exited child reports the exit.
///
/// The wait yields. It polls in short slices rather than parking on
/// the whole deadline, so the caller keeps the turn: it repaints and
/// reads the keyboard between slices, and a stop pressed there ends
/// the call before the call ends.
fn await_response(
    running: &mut RunningChild,
    id: &str,
    deadline: Duration,
    reported_deadline: Duration,
    control: &mut dyn CallControl,
) -> CallEvent {
    let started = Instant::now();
    loop {
        let elapsed = started.elapsed();
        if elapsed >= deadline {
            return CallEvent::Fatal(FatalCall::Timeout {
                id: id.to_string(),
                after: reported_deadline,
            });
        }
        // The slice is the shorter of the poll step and the time the
        // deadline still allows: the wait never sleeps past the
        // deadline it was given.
        let slice = CALL_POLL_STEP.min(deadline - elapsed);
        match running.frames.recv_timeout(slice) {
            Ok(PumpMessage::Frame(frame)) => match frame.payload {
                Payload::Result { id: reply, outcome } if reply == id => match outcome {
                    Ok(bytes) => return CallEvent::Correlated(Ok(bytes)),
                    Err(error) => {
                        return CallEvent::PluginFailure(CallFailure {
                            code: error.code,
                            message: error.message,
                        });
                    }
                },
                Payload::Result { id: reply, .. } => {
                    return CallEvent::Fatal(FatalCall::Malformed {
                        reason: format!("uncorrelated response {reply:?} for call {id:?}"),
                    });
                }
                // Advisory events never carry call output.
                Payload::Event { .. } => continue,
                Payload::Handshake { .. } => {
                    return CallEvent::Fatal(FatalCall::Malformed {
                        reason: format!("handshake frame during call {id:?}"),
                    });
                }
                Payload::Call { .. } => {
                    return CallEvent::Fatal(FatalCall::Malformed {
                        reason: format!("call frame during call {id:?}"),
                    });
                }
            },
            Ok(PumpMessage::BadError { id: reply, code }) => {
                // The plugin's error frame broke the frozen token
                // rule and is not a valid frame; settle the call as
                // a per-call failure and leave the connection live
                // behind it (the decision behind this variant).
                if reply == id {
                    return CallEvent::PluginFailure(CallFailure {
                        code,
                        message: "invalid error frame".to_string(),
                    });
                }
                return CallEvent::Fatal(FatalCall::Malformed {
                    reason: format!("uncorrelated error frame for call {id:?} (id {reply:?})"),
                });
            }
            Ok(PumpMessage::Fault(reason)) => {
                // A fault on an already-exited child reports the exit
                // (reaped blocking: EOF-adjacent death may still be
                // transitioning). A fault on a live child poisons the
                // connection; the caller's kill follows.
                // Guard drops before the reap below locks again.
                let already_exited = lock(&running.proc_).try_wait().ok().flatten().is_some();
                match already_exited {
                    true => {
                        let status = RunningChild::reap(&running.proc_);
                        return CallEvent::Fatal(FatalCall::Exited {
                            id: id.to_string(),
                            status,
                        });
                    }
                    false => {
                        return CallEvent::Fatal(FatalCall::Malformed { reason });
                    }
                }
            }
            Ok(PumpMessage::Eof) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                // EOF evidences death: reap blocking for the true
                // status instead of racing the zombie transition.
                let status = RunningChild::reap(&running.proc_);
                return CallEvent::Fatal(FatalCall::Exited {
                    id: id.to_string(),
                    status,
                });
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // Nothing arrived within the slice. Three things are
                // true at once: the call may still be running, the
                // operator may have pressed stop, and the surface
                // needs to redraw. Hand the turn back and let the
                // caller's answer settle it — a stop wins over the
                // deadline, because an operator who pressed stop
                // gets a cancel and not the timeout it raced with.
                if control.on_yield() {
                    return CallEvent::Fatal(FatalCall::Cancelled { id: id.to_string() });
                }
                if started.elapsed() >= deadline {
                    return CallEvent::Fatal(FatalCall::Timeout {
                        id: id.to_string(),
                        after: reported_deadline,
                    });
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recover_extracts_only_the_canonical_error_shape() {
        // The recoverable shape: a complete line whose fields read
        // out through the canonical positions. Lines arrive with
        // their terminating LF, as the pump delivers them.
        let line =
            br#"{"error":{"code":-32000,"message":"bad \n value"},"id":"abc-1","jsonrpc":"2.0"}"#;
        let mut with_lf = line.to_vec();
        with_lf.push(b'\n');
        assert_eq!(
            recover_error_frame(&with_lf),
            Some(("abc-1".to_string(), -32000))
        );
        // A message with a quote decodes to a quote character, the
        // same invalid class through the other member of the pair.
        let line = br#"{"error":{"code":7,"message":"say \"hi\""},"id":"q","jsonrpc":"2.0"}"#;
        let mut with_lf = line.to_vec();
        with_lf.push(b'\n');
        assert_eq!(recover_error_frame(&with_lf), Some(("q".to_string(), 7)));
        // A message with raw UTF-8 multibyte content recovers
        // like the escaped-control case: non-ASCII bytes in an
        // otherwise canonical string are content, not a gateway
        // violation, so the frame stays whole.
        let line =
            "{\"error\":{\"code\":1,\"message\":\"café\"},\"id\":\"x\",\"jsonrpc\":\"2.0\"}\n"
                .as_bytes();
        assert_eq!(recover_error_frame(line), Some(("x".to_string(), 1)));
        // Same for a raw DEL byte.
        let line =
            "{\"error\":{\"code\":1,\"message\":\"a\u{7f}b\"},\"id\":\"x\",\"jsonrpc\":\"2.0\"}\n"
                .as_bytes();
        assert_eq!(recover_error_frame(line), Some(("x".to_string(), 1)));
        // But invalid UTF-8 inside the string is not a message at
        // all: no canonical writer emits it, so it stays fatal.
        let line = b"{\"error\":{\"code\":1,\"message\":\"bad \xff byte\"},\"id\":\"x\",\"jsonrpc\":\"2.0\"}\n";
        assert_eq!(recover_error_frame(line), None);
        // And a raw control inside the string likewise stays fatal.
        let line =
            "{\"error\":{\"code\":1,\"message\":\"ab\"},\"id\":\"x\",\"jsonrpc\":\"2.0\"}\n"
                .as_bytes();
        assert_eq!(recover_error_frame(line), None);
        // Trailing garbage after the suffix is not canonical: the
        // line must end exactly at the jsonrpc terminator.
        let line = br#"{"error":{"code":42,"message":"x"},"id":"abc-1","jsonrpc":"2.0"}GARBAGE"#;
        let mut with_lf = line.to_vec();
        with_lf.push(b'\n');
        assert_eq!(recover_error_frame(&with_lf), None);
        // An unclosed frame (missing the jsonrpc/} tail) likewise
        // stays fatal, however complete its head looks.
        let line = br#"{"error":{"code":42,"message":"x"},"id":"abc-1""#;
        let mut with_lf = line.to_vec();
        with_lf.push(b'\n');
        assert_eq!(recover_error_frame(&with_lf), None);
        // An id nested inside the error object is not the top-level
        // id: recovery never takes it, and the message-first shape
        // the encoder produces cannot be forged by one "id" appearing
        // earlier.
        let line =
            br#"{"error":{"code":1,"id":"fake","message":"x"},"id":"abc-1","jsonrpc":"2.0"}"#;
        let mut with_lf = line.to_vec();
        with_lf.push(b'\n');
        assert_eq!(recover_error_frame(&with_lf), None);
        // Not an error frame at all: a result frame is decodable and
        // never reaches recovery — but if the decode would have
        // failed on, say, framing, the shape checks below keep it
        // fatal, id intact or not.
        assert_eq!(
            recover_error_frame(
                b"{\"jsonrpc\":\"2.0\",\"id\":\"abc-1\",\"result\":{\"data\":\"\"}}\n"
            ),
            None
        );
        assert_eq!(recover_error_frame(b"not json at all\n"), None);
        // Member order differs from the canonical shape: a
        // hand-written writer's error frame stays fatal.
        assert_eq!(
            recover_error_frame(
                b"{\"id\":\"abc-1\",\"error\":{\"code\":1,\"message\":\"x\"},\"jsonrpc\":\"2.0\"}\n"
            ),
            None
        );
        // An id carrying the framing layer's escape set is not
        // recovered: recovery never guesses at decoded characters.
        assert_eq!(
            recover_error_frame(
                br#"{"error":{"code":1,"message":"x"},"id":"a\"b","jsonrpc":"2.0"}"#
            ),
            None
        );
        // An unparseable code stays fatal.
        assert_eq!(
            recover_error_frame(
                br#"{"error":{"code":"1","message":"x"},"id":"abc-1","jsonrpc":"2.0"}"#
            ),
            None
        );
    }

    #[test]
    fn backoff_doubles_and_caps() {
        let policy = BackoffPolicy::new(Duration::from_millis(50), Duration::from_millis(120));
        assert_eq!(policy.delay_for_attempt(0), Duration::from_millis(50));
        assert_eq!(policy.delay_for_attempt(1), Duration::from_millis(100));
        // 200 would exceed the cap.
        assert_eq!(policy.delay_for_attempt(2), Duration::from_millis(120));
        assert_eq!(policy.delay_for_attempt(30), Duration::from_millis(120));
    }

    #[test]
    fn backoff_zero_base_stays_zero() {
        let policy = BackoffPolicy::new(Duration::ZERO, Duration::from_secs(1));
        assert_eq!(policy.delay_for_attempt(0), Duration::ZERO);
        assert_eq!(policy.delay_for_attempt(5), Duration::ZERO);
    }

    /// The cap is applied *last*, so it wins at attempt 0 whenever
    /// `restart_max` is below `base`.
    ///
    /// The doc states the policy as "`base * 2^attempt` capped at
    /// `restart_max`", which reads as though attempt 0 always waits
    /// `base`. It does not. With `base = 1s, restart_max = 100ms`,
    /// every attempt waits 100 ms — the first retry is already capped.
    /// An inverted config is exactly what a misconfigured
    /// `SuperviseConfig` produces, so the arithmetic someone would do
    /// by hand from the doc does not match the code.
    ///
    /// Also pinned: the overflow edges. `Duration::checked_mul`
    /// saturating to `Duration::MAX` before the cap, and the
    /// `attempt >= 32` clamp that avoids shifting a `u32` past its
    /// width. Both still end at the cap.
    /// `stderr_tail` is a snapshot of a ring a drain thread fills
    /// asynchronously, so the doc tells callers to poll it for the
    /// complete tail. Polling is only sound if two properties hold,
    /// and neither was asserted:
    ///
    /// - the snapshot's **length never shrinks**, so a poller waiting
    ///   for N bytes cannot be overtaken by the value moving away;
    /// - the **truncation flag is sticky**, so a poller that catches an
    ///   in-between snapshot does not miss the fact that bytes were
    ///   dropped and then read `truncated: false` afterwards.
    ///
    /// Both follow from `push` only ever extending and draining from
    /// the front, and both are what a caller writing a poll loop
    /// depends on. Pure and deterministic - no child, no deadline.
    #[test]
    fn the_stderr_ring_only_grows_and_its_truncation_flag_is_sticky() {
        const CAP: usize = 64;
        let counting = |n: usize| -> Vec<u8> { (0..n).map(|i| (i % 251) as u8).collect() };

        // Growth is monotonic: every snapshot is at least as long as
        // the one before it, however many chunks land.
        let mut ring = StderrTail::default();
        let mut lengths = vec![ring.bytes.len()];
        for n in [1usize, 7, 20, 63, 64] {
            ring.push(&counting(n), CAP);
            lengths.push(ring.bytes.len());
            assert!(
                ring.bytes.len() <= CAP,
                "the ring never exceeds its cap: {} > {CAP}",
                ring.bytes.len()
            );
        }
        assert!(
            lengths.windows(2).all(|w| w[1] >= w[0]),
            "lengths must never shrink: {lengths:?}"
        );
        assert_eq!(ring.bytes.len(), CAP, "it reached exactly the cap");

        // Over the cap it holds steady rather than shrinking, and the
        // flag latches on.
        ring.push(&counting(10), CAP);
        assert_eq!(ring.bytes.len(), CAP, "still exactly the cap");
        assert!(ring.truncated, "crossing the cap sets the flag");
        let capped_at = ring.bytes.clone();
        // Later chunks that would fit entirely change nothing about the
        // flag, and the length still does not move.
        for _ in 0..5 {
            ring.push(&counting(3), CAP);
            assert_eq!(ring.bytes.len(), CAP, "length is pinned at the cap");
            assert!(ring.truncated, "the flag is sticky, never cleared");
        }
        // A push that cannot overflow must not clear the flag either.
        // Without this, recomputing `truncated` on every push would go
        // unnoticed here, because each chunk above re-overflows the cap
        // and would set the flag true again anyway.
        ring.push(&[], CAP);
        assert!(
            ring.truncated,
            "an empty push neither overflows nor clears the flag"
        );

        // The newest bytes are what is retained, so the content did
        // move even though the length did not.
        assert_ne!(ring.bytes, capped_at, "content still advances");
        assert_eq!(
            ring.bytes.last(),
            counting(3).last(),
            "and it is the newest bytes that survive"
        );

        // A ring that never crossed the cap reports no truncation.
        let mut clean = StderrTail::default();
        for n in [1usize, 5, 10] {
            clean.push(&counting(n), CAP);
        }
        assert_eq!(clean.bytes.len(), 16, "3+5+8 bytes accumulated");
        assert!(
            !clean.truncated,
            "a ring under its cap never claims truncation"
        );
    }

    #[test]
    fn the_backoff_cap_beats_the_base_even_at_attempt_zero() {
        // Inverted: the cap is below the base.
        let inverted = BackoffPolicy::new(Duration::from_secs(1), Duration::from_millis(100));
        for attempt in [0, 1, 2, 5] {
            assert_eq!(
                inverted.delay_for_attempt(attempt),
                Duration::from_millis(100),
                "with max below base every attempt is already capped, including {attempt}"
            );
        }

        // Equal: flat.
        let flat = BackoffPolicy::new(Duration::from_millis(100), Duration::from_millis(100));
        for attempt in [0, 1, 5] {
            assert_eq!(
                flat.delay_for_attempt(attempt),
                Duration::from_millis(100),
                "with max equal to base the delay never grows ({attempt})"
            );
        }

        // Overflow on the multiply still lands on the cap, not a wrap.
        let saturating = BackoffPolicy::new(Duration::MAX, Duration::from_secs(1));
        for attempt in [0, 1, 5, 31, 32] {
            assert_eq!(
                saturating.delay_for_attempt(attempt),
                Duration::from_secs(1),
                "a saturating multiply is capped like any other ({attempt})"
            );
        }

        // The attempt>=32 clamp: attempts around the shift boundary
        // are capped rather than wrapping or panicking.
        let shifted = BackoffPolicy::new(Duration::from_secs(1), Duration::from_secs(3600));
        for attempt in [30, 31, 32, 33, u32::MAX] {
            assert_eq!(
                shifted.delay_for_attempt(attempt),
                Duration::from_secs(3600),
                "the shift boundary is capped, not wrapped ({attempt})"
            );
        }

        // And the documented shape still holds when max is above base:
        // the cap is only reached once doubling passes it.
        let normal = BackoffPolicy::new(Duration::from_millis(50), Duration::from_millis(120));
        assert_eq!(
            normal.delay_for_attempt(0),
            Duration::from_millis(50),
            "attempt 0 is base"
        );
        assert_eq!(
            normal.delay_for_attempt(1),
            Duration::from_millis(100),
            "attempt 1 doubles"
        );
        assert_eq!(
            normal.delay_for_attempt(2),
            Duration::from_millis(120),
            "attempt 2 is capped"
        );
    }

    #[test]
    fn backoff_never_wraps_on_huge_attempts() {
        let policy = BackoffPolicy::new(Duration::from_secs(1), Duration::from_secs(3600));
        assert_eq!(
            policy.delay_for_attempt(u32::MAX),
            Duration::from_secs(3600)
        );
    }

    #[test]
    fn errors_lead_with_plugin_id() {
        let id = PluginId::new("p-x").unwrap();
        let error = SuperviseError::CallTimeout {
            plugin: id,
            id: "c-1".to_string(),
            after: Duration::from_millis(1),
            stderr: Vec::new(),
        };
        assert!(error.to_string().starts_with("plugin p-x:"));
        assert_eq!(error.stage(), SuperviseStage::Call);
        assert_eq!(error.variant(), "CallTimeout");
    }

    #[test]
    fn stderr_tail_display_is_bounded_flattened_and_last_n() {
        let id = PluginId::new("p-tail").unwrap();
        let quiet = SuperviseError::ExitedDuringHandshake {
            plugin: id.clone(),
            status: Some(9),
            stderr: Vec::new(),
        };
        assert_eq!(
            quiet.to_string(),
            "plugin p-tail: exited during handshake: exit code 9"
        );
        assert_eq!(quiet.stage(), SuperviseStage::Handshake);

        let noisy = SuperviseError::ExitedDuringHandshake {
            plugin: id.clone(),
            status: Some(9),
            stderr: b"first line\r\nsecond\tline\x1b[0m\n".to_vec(),
        };
        let rendered = noisy.to_string();
        assert!(
            rendered.contains("(stderr tail: first line second line [0m)"),
            "control bytes flatten to spaces: {rendered}"
        );
        assert!(!rendered.contains('\n'), "one line: {rendered}");

        let mut flood = vec![b'x'; 4096];
        flood.extend_from_slice(b"NEWEST");
        let long = SuperviseError::CallTimeout {
            plugin: id,
            id: "c-1".to_string(),
            after: Duration::from_millis(5),
            stderr: flood,
        };
        let rendered = long.to_string();
        assert!(
            rendered.ends_with("NEWEST)"),
            "keeps the newest bytes: {rendered}"
        );
        assert!(
            rendered.len() < 512 + 128,
            "rendered excerpt stays bounded: {} bytes",
            rendered.len()
        );
        assert_eq!(long.variant(), "CallTimeout");
    }

    #[test]
    fn restart_budget_names_the_restart_stage_and_member() {
        let id = PluginId::new("p-flap").unwrap();
        let error = SuperviseError::RestartBudgetExhausted {
            plugin: id.clone(),
            attempts: 3,
            last: Box::new(SuperviseError::ExitedDuringHandshake {
                plugin: id,
                status: Some(3),
                stderr: b"flap\n".to_vec(),
            }),
        };
        assert_eq!(error.stage(), SuperviseStage::Restart);
        assert_eq!(error.variant(), "RestartBudgetExhausted");
        let rendered = error.to_string();
        assert!(rendered.starts_with("plugin p-flap:"), "{rendered}");
        assert!(
            rendered.contains("restart budget exhausted after 3 attempts"),
            "{rendered}"
        );
        assert!(rendered.contains("(stderr tail: flap)"), "{rendered}");
    }
}
