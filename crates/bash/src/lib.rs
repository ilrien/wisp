//! First-party shell plugin (EVE-24): bounded `bash/run` over
//! `/bin/sh -c` with group-scoped timeout and output saturation.
//!
//! The command runs with the plugin's uid, env, and filesystem
//! access: approval-before-dispatch is the safety boundary,
//! containment is explicitly out of scope. See
//! `docs/design/shell-plugin-v0.md`.

use pluginapi::approval::{ParamField, ParamKind, ParamSchema, ToolDescriptor};
use pluginapi::registry::{Contribution, ContributionKind, PluginManifest};
use pluginapi::RpcError;
use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[cfg(unix)]
use rustix::process::{kill_process_group, Pid, Signal};
#[cfg(unix)]
use std::os::unix::process::CommandExt;

/// Shell binary: absolute path only, never resolved via `PATH`.
pub const SHELL: &str = "/bin/sh";
/// Cooperative-cancel event name: an `eve/cancel` notification
/// kills the in-flight call's process group and settles it (plus
/// any queued call) as cancelled. Same vocabulary as the core
/// `eve/cancel` journal event.
pub const CANCEL_EVENT: &str = "eve/cancel";
/// Method served by this plugin.
pub const METHODS: [&str; 1] = ["bash/run"];
/// Max command bytes accepted.
pub const MAX_COMMAND_BYTES: usize = 32 * 1024;
/// Max output bytes returned (under the 64 KiB call budget).
pub const MAX_OUTPUT_BYTES: usize = 49_152;
/// Default run deadline.
pub const DEFAULT_TIMEOUT_MS: u64 = 30_000;
/// Max run deadline.
pub const MAX_TIMEOUT_MS: u64 = 300_000;
/// Output bytes scanned for nonzero-exit errors.
pub const EXIT_HEAD_BYTES: usize = 1024;

/// How long the deadline path waits for the killed child's exit
/// before it gives up on the reap. It is a grace, not a second
/// deadline: SIGKILL cannot be caught, so the wait is normally
/// bounded by process death.
const REAP_GRACE: Duration = Duration::from_secs(5);

/// First non-blank output lines, sanitized to the frame layer's
/// token alphabet (printable ASCII, no `"`/`\`, at most 896
/// chars) so the correlated error reply always encodes.
fn head_line(out: &[u8]) -> String {
    let text = String::from_utf8_lossy(&out[..out.len().min(EXIT_HEAD_BYTES)]);
    let mut head = String::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if !head.is_empty() {
            head.push_str(" | ");
        }
        head.push_str(line);
        if head.len() >= 896 {
            break;
        }
    }
    if head.is_empty() {
        head.push_str("<empty>");
    }
    token_clean(&head, 896)
}

fn err(code: i32, message: impl Into<String>) -> RpcError {
    RpcError {
        code,
        message: message.into(),
    }
}

fn malformed(what: impl Into<String>) -> RpcError {
    err(-32602, format!("invalid-params: {}", what.into()))
}

fn outside_root() -> RpcError {
    err(
        -32011,
        "outside-root: workdir must be an absolute existing directory",
    )
}

fn io(error: std::io::Error) -> RpcError {
    err(
        -32015,
        format!("io: {}", token_clean(&error.to_string(), 200)),
    )
}

/// Maps arbitrary text into the frame layer's token alphabet
/// (printable ASCII, no `"`/`\`) so error replies always encode.
fn token_clean(text: &str, max_chars: usize) -> String {
    text.chars()
        .map(|c| match c {
            '"' => '\'',
            '\\' => '/',
            c if c.is_ascii_graphic() || c == ' ' => c,
            _ => ' ',
        })
        .take(max_chars)
        .collect()
}

/// Strict params: a JSON object with string or integer values only,
/// mirroring the `wisp-fs` strict subset (including `\b`/`\f`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Param {
    Str(String),
    Int(i64),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Params {
    fields: BTreeMap<String, Param>,
}

impl Params {
    fn get_str(&self, name: &str) -> Result<&str, RpcError> {
        match self.fields.get(name) {
            Some(Param::Str(value)) => Ok(value),
            Some(_) => Err(malformed(format!("{name} must be a string"))),
            None => Err(malformed(format!("missing {name}"))),
        }
    }

    fn opt_str(&self, name: &str) -> Result<Option<&str>, RpcError> {
        match self.fields.get(name) {
            None => Ok(None),
            Some(Param::Str(value)) => Ok(Some(value)),
            Some(_) => Err(malformed(format!("{name} must be a string"))),
        }
    }

    fn opt_int(&self, name: &str) -> Result<Option<i64>, RpcError> {
        match self.fields.get(name) {
            None => Ok(None),
            Some(Param::Int(value)) => Ok(Some(*value)),
            Some(_) => Err(malformed(format!("{name} must be an integer"))),
        }
    }
}

struct Parser<'a> {
    text: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<u8> {
        self.text.get(self.pos).copied()
    }

    fn ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            self.pos += 1;
        }
    }

    fn expect(&mut self, byte: u8) -> Result<(), RpcError> {
        self.ws();
        if self.peek() == Some(byte) {
            self.pos += 1;
            Ok(())
        } else {
            Err(malformed("malformed params object"))
        }
    }

    fn hex4(&mut self) -> Result<u32, RpcError> {
        let mut value: u32 = 0;
        for _ in 0..4 {
            let digit = self.peek().ok_or_else(|| malformed("bad unicode escape"))?;
            self.pos += 1;
            value = value * 16
                + match digit {
                    b'0'..=b'9' => (digit - b'0') as u32,
                    b'a'..=b'f' => (digit - b'a' + 10) as u32,
                    b'A'..=b'F' => (digit - b'A' + 10) as u32,
                    _ => return Err(malformed("bad unicode escape")),
                };
        }
        Ok(value)
    }

    fn push_utf16(&self, out: &mut String, unit: u32) -> Result<(), RpcError> {
        if (0xD800..0xE000).contains(&unit) {
            return Err(malformed("bad unicode escape"));
        }
        char::from_u32(unit)
            .map(|c| out.push(c))
            .ok_or_else(|| malformed("bad unicode escape"))
    }

    fn string(&mut self) -> Result<String, RpcError> {
        self.expect(b'"')?;
        let mut out = String::new();
        loop {
            let byte = self
                .peek()
                .ok_or_else(|| malformed("unterminated string"))?;
            self.pos += 1;
            match byte {
                b'"' => return Ok(out),
                b'\\' => {
                    let escape = self.peek().ok_or_else(|| malformed("bad escape"))?;
                    self.pos += 1;
                    match escape {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000C}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let high = self.hex4()?;
                            if (0xD800..0xDC00).contains(&high) {
                                if self.peek() == Some(b'\\')
                                    && self.text.get(self.pos + 1) == Some(&b'u')
                                {
                                    self.pos += 2;
                                    let low = self.hex4()?;
                                    if (0xDC00..0xE000).contains(&low) {
                                        let scalar =
                                            0x10000 + ((high - 0xD800) << 10) + (low - 0xDC00);
                                        self.push_utf16(&mut out, scalar)?;
                                    } else {
                                        return Err(malformed("bad surrogate pair"));
                                    }
                                } else {
                                    return Err(malformed("lone surrogate"));
                                }
                            } else {
                                self.push_utf16(&mut out, high)?;
                            }
                        }
                        _ => return Err(malformed("bad escape")),
                    }
                }
                0x00..=0x1F => return Err(malformed("raw control in string")),
                _ => {
                    let rest = &self.text[self.pos - 1..];
                    let text =
                        std::str::from_utf8(rest).map_err(|_| malformed("params are not UTF-8"))?;
                    let c = text.chars().next().ok_or_else(|| malformed("params end"))?;
                    out.push(c);
                    self.pos += c.len_utf8() - 1;
                }
            }
        }
    }

    fn integer(&mut self) -> Result<i64, RpcError> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let digits = self.pos;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        if self.pos == digits {
            return Err(malformed("bad integer"));
        }
        std::str::from_utf8(&self.text[start..self.pos])
            .ok()
            .and_then(|text| text.parse::<i64>().ok())
            .ok_or_else(|| malformed("integer out of range"))
    }

    fn value(&mut self) -> Result<Param, RpcError> {
        self.ws();
        match self.peek() {
            Some(b'"') => Ok(Param::Str(self.string()?)),
            Some(b'-' | b'0'..=b'9') => Ok(Param::Int(self.integer()?)),
            _ => Err(malformed("values must be strings or integers")),
        }
    }
}

/// Parses strict call params into a field map.
pub fn parse_params(raw: &[u8]) -> Result<Params, RpcError> {
    if std::str::from_utf8(raw).is_err() {
        return Err(malformed("params are not UTF-8"));
    }
    let mut parser = Parser { text: raw, pos: 0 };
    parser.expect(b'{')?;
    let mut params = Params::default();
    parser.ws();
    if parser.peek() == Some(b'}') {
        parser.pos += 1;
        parser.ws();
        if parser.pos != parser.text.len() {
            return Err(malformed("trailing bytes after params"));
        }
        return Ok(params);
    }
    loop {
        parser.ws();
        if parser.peek() != Some(b'"') {
            return Err(malformed("keys must be strings"));
        }
        let key = parser.string()?;
        parser.expect(b':')?;
        let value = parser.value()?;
        if params.fields.insert(key, value).is_some() {
            return Err(malformed("duplicate key"));
        }
        parser.ws();
        match parser.peek() {
            Some(b',') => {
                parser.pos += 1;
            }
            Some(b'}') => {
                parser.pos += 1;
                break;
            }
            _ => return Err(malformed("malformed params object")),
        }
    }
    parser.ws();
    if parser.pos != parser.text.len() {
        return Err(malformed("trailing bytes after params"));
    }
    Ok(params)
}

/// Shared cancel state for one in-flight call. `cancel()` sets the
/// flag first, then kills the stored pgid; `set_pid()` stores then
/// re-checks, so a cancel landing between spawn and store still
/// kills. Cancel wins every tie (saturation, timeout, exit).
#[derive(Debug, Default)]
pub struct CancelState {
    pid: Mutex<Option<u32>>,
    cancelled: std::sync::atomic::AtomicBool,
    /// Set by the spawned `child.wait()` thread once the OS has
    /// reaped the child. After that, the stored pid is free to be
    /// recycled to a different process, so any group signal must not
    /// fire — a recycled pid's group id is not ours. `Arc` so the
    /// spawned wait thread and the output pumps can both reach it
    /// without a second lock.
    reaped: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// The `Child`, shared so a signal site can run the pre-reap
    /// `try_wait()` check that `supervise/src/lib.rs:411-419`
    /// uses, then signal while the pid is still ours. A post-reap
    /// flag alone is weaker: the flag is set *after* `wait()`
    /// returns, which is the moment the pid becomes recyclable, so
    /// a load-then-signal could interleave in that window. The
    /// `Child` behind the mutex is what makes the check pre-reap.
    child: std::sync::Arc<std::sync::Mutex<Option<std::process::Child>>>,
}

impl CancelState {
    /// Fresh uncancelled state for one call.
    pub fn new() -> Self {
        Self::default()
    }

    /// A flag the cancel path can read without a fresh mutex.
    fn reaped(&self) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
        self.reaped.clone()
    }

    /// The shared `Child`, for the waiter thread to install and for
    /// the signal sites to reach through [`Self::kill_if_live`].
    fn child(&self) -> std::sync::Arc<std::sync::Mutex<Option<std::process::Child>>> {
        self.child.clone()
    }

    /// Whether the spawned `child.wait()` thread has reaped the child.
    /// Public for the recycled-pid regression test in `tests/sh.rs`,
    /// and useful to callers that want to know if a group signal could
    /// hit a recycled pid.
    pub fn is_reaped(&self) -> bool {
        self.reaped.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Marks the child as reaped. The spawned `child.wait()` thread
    /// uses this through the `Arc` handle from [`Self::reaped`];
    /// other callers should not need it.
    pub fn mark_reaped(&self) {
        self.reaped.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Installs an already-reaped `Child` plus its pid, for the
    /// discriminating recycled-pid regression test in `tests/sh.rs`.
    ///
    /// This is the state a raced waiter leaves behind: `wait()` has
    /// returned (so the OS may already have recycled the pid), but
    /// the `Child` handle is still installed because the caller
    /// kept it. The test needs to construct that state without
    /// racing a real `spawn_reporting`, which is why this setter
    /// exists rather than the test reaching into private fields.
    ///
    /// `#[doc(hidden)]` test-support, as with the two helpers above:
    /// a production caller that already reaped a child has no signal
    /// to make, and an unreaped one goes through `set_pid` plus the
    /// shared handle `spawn_reporting` installs.
    #[doc(hidden)]
    pub fn install_reaped_child(&self, child: std::process::Child, pid: u32) {
        *lock_child(&self.child) = Some(child);
        *self.pid.lock().expect("pid lock") = Some(pid);
        self.mark_reaped();
    }

    /// Installs a still-running `Child` plus its pid, for the
    /// discriminating recycled-pid regression test in `tests/sh.rs`.
    /// `#[doc(hidden)]` companion to [`Self::install_reaped_child`]:
    /// cell two of the regression matrix proves the gate is not
    /// vacuous by checking that a live child *is* signalled.
    #[doc(hidden)]
    pub fn install_live_child(&self, child: std::process::Child, pid: u32) {
        *lock_child(&self.child) = Some(child);
        *self.pid.lock().expect("pid lock") = Some(pid);
    }

    /// Records the spawned pgid; kills immediately when a cancel
    /// already landed. The signal goes through [`Self::kill_if_live`],
    /// so a cancel that lands before the `Child` is installed still
    /// falls back to the reaped flag.
    pub fn set_pid(&self, pid: u32) {
        let kill = {
            let mut guard = self.pid.lock().expect("pid lock");
            *guard = Some(pid);
            self.cancelled.load(std::sync::atomic::Ordering::SeqCst)
        };
        if kill {
            self.kill_if_live();
        }
    }

    /// Signals the child's process group only while the pid is still
    /// ours. This is the single gate every signal site goes through.
    ///
    /// The check is pre-reap, exactly the rule
    /// `supervise/src/lib.rs:411-419` states and enforces:
    /// `try_wait()` on a `Child` the waiter has not yet reaped means
    /// the OS still holds the pid, so `kill_process_group` cannot hit
    /// whatever recycled it. A plain `reaped` flag would be weaker,
    /// because the flag is set *after* `wait()` returns — the moment
    /// the pid becomes recyclable — so a load-then-signal could
    /// interleave inside that window. When no `Child` is installed
    /// yet (cancel raced `set_pid`) the reaped flag is the only
    /// available check, and a false signal there is bounded by the
    /// pid not yet being killable.
    ///
    /// After the signal the child is killed so it cannot linger, and
    /// the waiter thread's `wait()` returns promptly.
    /// Supervisor-requested cancel, and the settle from the deadline
    /// and saturation paths: flag first, then the guarded group-kill.
    ///
    /// The gate is pre-reap — `try_wait()` on the shared `Child`,
    /// under its mutex — so a pid the waiter has already reaped is
    /// never signalled. `supervise/src/lib.rs:411-419` enforces
    /// the same rule for the same reason.
    ///
    /// Holding the mutex across the check *and* the signal is what
    /// closes the recycled-pid window: the waiter never holds this
    /// mutex across a blocking `wait()` (it polls `try_wait`
    /// instead), so the lock is only ever held for the length of a
    /// `waitpid(WNOHANG)` and a `killpg`. A signal that arrives
    /// between the child's exit and the waiter's next poll finds
    /// `try_wait()` already reporting the exit, so it returns
    /// without signalling.
    pub fn kill_if_live(&self) {
        if self.reaped.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let mut guard = lock_child(&self.child);
        match guard.as_mut() {
            Some(child) => {
                if child.try_wait().ok().flatten().is_some() {
                    // Already exited: the OS is free to recycle the
                    // pid, so the group id may no longer be ours.
                    return;
                }
                let pid = child.id();
                kill_group(pid);
                let _ = child.kill();
            }
            // The `Child` is absent only before `set_pid` installs
            // it (cancel raced spawn) or after the waiter took it
            // for a final reap, where `reaped` is already true and
            // the fast path above has returned.
            None => {
                let pid = *self.pid.lock().expect("pid lock");
                if let Some(pid) = pid {
                    kill_group(pid);
                }
            }
        }
    }

    /// Supervisor-requested cancel: flag first, then the guarded
    /// group-kill.
    pub fn cancel(&self) {
        self.cancelled
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.kill_if_live();
    }

    /// Whether a cancel landed.
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(std::sync::atomic::Ordering::SeqCst)
    }
}

fn cancelled() -> RpcError {
    err(-32022, "cancelled: supervisor requested cancel")
}

#[derive(Debug)]
struct Shared {
    out: Vec<u8>,
    stderr_open: bool,
    saturated: bool,
}

/// The type the signal sites and the waiter thread share.
type SharedChild = std::sync::Arc<std::sync::Mutex<Option<std::process::Child>>>;
/// Locks the shared `Child`, recovering from poisoning so a panic
/// in one thread cannot strand the child handle.
fn lock_child(child: &SharedChild) -> std::sync::MutexGuard<'_, Option<std::process::Child>> {
    match child.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Signals the child's process group only while the pid is still
/// ours, and reports whether a signal was attempted.
///
/// The check is the pre-reap `try_wait()` rule
/// `supervise/src/lib.rs:411-419` states and enforces: a `Child`
/// the waiter has not yet reaped means the OS still holds the pid, so
/// `kill_process_group` cannot hit whatever process recycles it. The
/// `try_wait` and the signal happen under the same lock, and the
/// child is killed underneath it, so the pid cannot be recycled
/// between the check and the signal.
///
/// A post-reap flag alone is weaker, and the difference is not
/// pedantic: the flag is set *after* `wait()` returns, which is the
/// moment the OS is free to recycle the pid, so a load-then-signal
/// can interleave inside exactly the window this closes. This is why
/// the `Child` is shared rather than a flag the waiter sets.
#[cfg(unix)]
fn kill_group_if_live(child: &SharedChild) -> bool {
    let mut guard = lock_child(child);
    let Some(child) = guard.as_mut() else {
        // Installed only by `spawn_reporting`; a signal before that
        // is the pid-only path the caller owns.
        return false;
    };
    if child.try_wait().ok().flatten().is_some() {
        // Already exited: the OS is free to recycle the pid.
        return true;
    }
    let pid = child.id();
    kill_group(pid);
    let _ = child.kill();
    true
}

#[cfg(not(unix))]
fn kill_group_if_live(child: &SharedChild) -> bool {
    // No group to signal; still report so the caller treats the
    // child as handled rather than falling through to the pid path.
    drop(lock_child(child));
    true
}

/// Counters of group signals attempted, one per process group, for the
/// discriminating regression test in `tests/sh.rs`. It counts
/// *attempts*, not deliveries: `kill_process_group`'s return is
/// deliberately discarded, so a probe on the child cannot distinguish a
/// signal that was sent from one that found nothing. A test counter is
/// what makes the gate's behaviour observable.
///
/// The count is per group rather than one running total because the
/// test binary runs its cases in parallel: a sibling case that cancels
/// or times out a call signals *its own* group, and a single total
/// cannot tell that apart from the signal the fixture is asserting
/// about. With one total the fixture was a coin toss — it passed or
/// failed on whether a sibling happened to signal in the same window.
#[doc(hidden)]
pub static GROUP_SIGNALS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<u32, usize>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

/// Reads the group-signal counter for one process group. The counter
/// is test-only bookkeeping that no production path reads, so exposing
/// it costs nothing; it is marked `#[doc(hidden)]` accordingly.
#[doc(hidden)]
pub fn group_signals(group: u32) -> usize {
    GROUP_SIGNALS
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .get(&group)
        .copied()
        .unwrap_or(0)
}

/// Records one attempted group signal for `group`.
fn count_group_signal(group: u32) {
    let mut counts = GROUP_SIGNALS
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let count = counts.entry(group).or_insert(0);
    *count += 1;
}

/// Sends `SIGKILL` to the whole process group. ESRCH (already gone)
/// is fine; the return is informational only.
#[cfg(unix)]
fn kill_group(pid: u32) {
    count_group_signal(pid);
    if let Some(pid) = Pid::from_raw(pid as i32) {
        let _ = kill_process_group(pid, Signal::KILL);
    }
}

#[cfg(not(unix))]
fn kill_group(pid: u32) {
    count_group_signal(pid);
}

fn pump(
    mut pipe: impl Read + Send + 'static,
    shared: Arc<Mutex<Shared>>,
    child: SharedChild,
    stderr: bool,
) {
    let mut chunk = [0u8; 8192];
    loop {
        let read = pipe.read(&mut chunk);
        let Ok(read) = read else { break };
        if read == 0 {
            break;
        }
        let mut guard = shared.lock().expect("pump lock");
        if guard.saturated {
            continue;
        }
        if stderr && !guard.stderr_open {
            guard.stderr_open = true;
            // Stream-order-agnostic marker: the two pumps share one
            // mutex but no synchronisation, so the relative order
            // of the first stdout byte and the first stderr byte is
            // OS-scheduler-dependent. The seam exists to mark where
            // the merged output switches from stdout to stderr
            // bytes; "follows" was a false claim when stderr races
            // ahead of stdout on first read, so the label says
            // "[stderr stream]" instead.
            guard.out.extend_from_slice(b"\n[stderr stream]\n");
        }
        let room = MAX_OUTPUT_BYTES.saturating_sub(guard.out.len());
        guard.out.extend_from_slice(&chunk[..read.min(room)]);
        if read > room || guard.out.len() >= MAX_OUTPUT_BYTES {
            guard.saturated = true;
            drop(guard);
            // Saturation kill, gated the same way every other
            // signal site is: `kill_group_if_live` runs the pre-reap
            // `try_wait` check under the child lock. The pump holds a
            // `u32` copy of nothing — it shares the `Child`, so a pid
            // the waiter has already reaped cannot be signalled by
            // the pump either. The DECIDED entry's note that the
            // saturation child is "by definition still producing
            // output" describes the read, not the kill; between the
            // read and the kill the child can exit, be reaped and be
            // recycled, which is exactly the window this closes.
            kill_group_if_live(&child);
        }
    }
}

/// One command's outcome, including whether the output cap killed it.
///
/// The plugin wire contract deliberately reports a saturated call as a
/// success with a truncated body plus a marker
/// (`docs/design/shell-plugin-v0.md`), because the group kill is the
/// documented settle. That is the right call for a chatty command, and the
/// wrong one for a host that must know a command ran to completion:
/// `install` recorded `approved`+`ran` for a plugin build that was
/// SIGKILLed at the cap, so `enable` unblocked a plugin with no binary.
/// Hosts in that position ask for the report instead of the bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandReport {
    /// Capped stdout (with merged stderr) plus the truncation marker when
    /// `saturated` is set.
    pub output: Vec<u8>,
    /// The command's process group was killed at `MAX_OUTPUT_BYTES`, so it
    /// did not run to completion. The bytes are evidence, not a result.
    pub saturated: bool,
}

/// Runs one validated `bash/run` call to completion, timeout,
/// saturation, or supervisor cancel. Cancel wins ties: once the
/// flag trips, the result is cancelled whatever else finished.
/// Saturation wins the remaining ties.
pub fn run_command(
    command: &str,
    timeout: Duration,
    workdir: Option<&Path>,
    cancel: &CancelState,
) -> Result<Vec<u8>, RpcError> {
    let mut cmd = std::process::Command::new(SHELL);
    cmd.arg("-c").arg(command);
    spawn_reporting(&mut cmd, timeout, workdir, cancel).map(|report| report.output)
}

/// `run_command` that also reports whether saturation killed the command.
/// Same spawn, deadline, cancel, and settle rules.
pub fn run_command_reporting(
    command: &str,
    timeout: Duration,
    workdir: Option<&Path>,
    cancel: &CancelState,
) -> Result<CommandReport, RpcError> {
    let mut cmd = std::process::Command::new(SHELL);
    cmd.arg("-c").arg(command);
    spawn_reporting(&mut cmd, timeout, workdir, cancel)
}

/// Runs one argv-exact command under the same deadline, cancel,
/// saturation, and process-group rules as `run_command_reporting`,
/// with no shell in the path.
///
/// A host that already holds an argv — a `tar` binary plus its flags, a
/// compiler plus its flags — has no shell syntax to honor. Handing those
/// operands to `/bin/sh -c` re-parses every one of them: a path containing
/// a space is split, a `;` starts a new command, and an operator-supplied
/// bundle path becomes an injection surface. Quoting each operand back
/// (`exec '...' '...'`) is a second copy of the shell's lexer that is right
/// for the common operand and wrong for one that itself contains a quote.
/// argv delivery is exact for every operand, which is what
/// `Command::new(program).args(args)` already did.
///
/// `install`'s `run_tar` and cargo-plugin build moved from that argv
/// spawn to a concatenated `exec ...` string in `e5db42a1`, which restored
/// the shell's splitting for paths that worked before the change.
pub fn run_argv_reporting(
    program: &Path,
    args: &[&str],
    timeout: Duration,
    workdir: Option<&Path>,
    cancel: &CancelState,
) -> Result<CommandReport, RpcError> {
    let mut cmd = std::process::Command::new(program);
    cmd.args(args);
    spawn_reporting(&mut cmd, timeout, workdir, cancel)
}

/// Starts `cmd` in `dir` with the directory held open across spawn,
/// returning the hold for the caller to keep alive through `spawn`.
///
/// Validation (`dispatch_with`) and spawn are two separate path
/// lookups: a swap of the path between them — directory replaced,
/// symlink planted — would land the child somewhere the check never
/// saw. Canonicalizing first makes the checked and used paths the
/// same object, and on Linux the open fd pins that object's identity:
/// the child starts in `/proc/self/fd/N`, which follows the held fd
/// rather than re-walking the path, so a post-open swap cannot
/// redirect it. `O_NOFOLLOW` plus the verify-back (the held fd must
/// resolve to the canonical path just checked) fails closed when the
/// path stops naming the checked directory at open time.
///
/// The hold deliberately carries no `CLOEXEC`: under the
/// process-group spawn path a `CLOEXEC` hold is closed before the
/// child's chdir resolves, failing the spawn with `ENOTDIR`. The
/// parent drops its copy after `spawn` returns; the child inherits
/// one read-only directory fd alongside a cwd that already pins the
/// same directory.
#[cfg(target_os = "linux")]
fn start_held(
    cmd: &mut std::process::Command,
    dir: &Path,
) -> Result<Option<std::fs::File>, RpcError> {
    use rustix::fs::{open, Mode, OFlags};
    let canonical = std::fs::canonicalize(dir).map_err(io)?;
    let fd = open(
        &canonical,
        OFlags::DIRECTORY | OFlags::NOFOLLOW,
        Mode::empty(),
    )
    .map_err(std::io::Error::from)
    .map_err(io)?;
    use std::os::unix::io::AsRawFd;
    let proc = format!("/proc/self/fd/{}", fd.as_raw_fd());
    if std::fs::canonicalize(&proc).map_err(io)? != canonical {
        return Err(outside_root());
    }
    cmd.current_dir(&proc);
    Ok(Some(std::fs::File::from(fd)))
}

/// Non-Linux fallback: no `/proc/self/fd` to hold through, so the
/// child starts in the canonical path and there is no hold to keep
/// (`None`). Checked and used stay the same object; the residual
/// swap window is documented, not closed.
#[cfg(not(target_os = "linux"))]
fn start_held(
    cmd: &mut std::process::Command,
    dir: &Path,
) -> Result<Option<std::fs::File>, RpcError> {
    let canonical = std::fs::canonicalize(dir).map_err(io)?;
    cmd.current_dir(&canonical);
    Ok(None)
}

/// The shared spawn for both entry points: pipe setup, deadline, cancel,
/// output cap, and settle. Keeping the bounds in one place is what stops
/// the shell path and the argv path from drifting apart — an argv runner
/// must be exactly as bounded as the shell one, not a bare
/// `Command::output()` that blocks forever.
/// Joins one output pump with a bounded grace.
///
/// A command that backgrounds a detached descendant inheriting
/// the pipe write ends (e.g. `sleep 9999 &`) keeps those ends
/// open after the child exits, so EOF never arrives and an
/// unbounded join hangs the tool call forever — wedging the
/// plugin, since `reaped` is already set and even `cancel()`
/// cannot unstick it. The child is reaped by the time this runs,
/// so the output collected up to the grace is the call's output;
/// a pump still blocked on a descendant's pipe is detached, not
/// joined.
fn join_pump_bounded(handle: std::thread::JoinHandle<()>) {
    let started = std::time::Instant::now();
    while !handle.is_finished() && started.elapsed() < std::time::Duration::from_millis(100) {
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    if handle.is_finished() {
        let _ = handle.join();
    }
}

fn spawn_reporting(
    cmd: &mut std::process::Command,
    timeout: Duration,
    workdir: Option<&Path>,
    cancel: &CancelState,
) -> Result<CommandReport, RpcError> {
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    // Held across spawn (see `start_held`): the binding outlives
    // `spawn` below, so the child enters the checked directory
    // itself, not a re-walked path.
    let _held = match workdir {
        Some(dir) => start_held(cmd, dir)?,
        None => None,
    };
    #[cfg(unix)]
    {
        // The child becomes its own process group without an
        // application-level unsafe block.
        cmd.process_group(0);
    }
    // Cancel and fatal exit use this same lock. A child can start
    // running before spawn returns, so keep the lock through spawn
    // and publication. An earlier cancel prevents the spawn.
    let child_arc = cancel.child();
    let (pid, stdout, stderr) = {
        let mut guard = lock_child(&child_arc);
        if cancel.is_cancelled() {
            return Err(cancelled());
        }
        let mut child = cmd.spawn().map_err(io)?;
        let pid = child.id();
        let stdout = child.stdout.take().expect("stdout piped");
        let stderr = child.stderr.take().expect("stderr piped");
        *guard = Some(child);
        (pid, stdout, stderr)
    };
    cancel.set_pid(pid);
    let shared = Arc::new(Mutex::new(Shared {
        out: Vec::new(),
        stderr_open: false,
        saturated: false,
    }));
    let out_pump = {
        let shared = Arc::clone(&shared);
        let child = Arc::clone(&child_arc);
        std::thread::spawn(move || pump(stdout, shared, child, false))
    };
    let err_pump = {
        let shared = Arc::clone(&shared);
        let child = Arc::clone(&child_arc);
        std::thread::spawn(move || pump(stderr, shared, child, true))
    };
    let (status_tx, status_rx) = std::sync::mpsc::channel();
    let waiter_child = Arc::clone(&child_arc);
    let reaped_flag = cancel.reaped();
    std::thread::spawn(move || {
        // Poll `try_wait` instead of blocking in `wait()`.
        // `supervise/src/lib.rs:879-892` waits the same way, and
        // for the same reason this crate must: a blocking `wait()`
        // here would hold the child mutex for the child's entire
        // lifetime, and every signal site needs that mutex to run
        // its own pre-reap `try_wait()` before signalling. The
        // cancel and deadline paths would then block behind the
        // waiter until the child exited on its own, which is exactly
        // what they exist to prevent.
        //
        // The poll interval sets how long a reaped child's pid can
        // remain inside `Child` before `reaped` is set — see
        // [`CancelState::kill_if_live`] for why the gate closes that
        // window regardless.
        const REAP_POLL: Duration = Duration::from_millis(5);
        let status = loop {
            let polled = {
                let mut guard = lock_child(&waiter_child);
                guard.as_mut().map_or(Ok(None), |child| child.try_wait())
            };
            if let Ok(Some(status)) = polled {
                break status;
            }
            std::thread::sleep(REAP_POLL);
        };
        reaped_flag.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = status_tx.send(Ok(status));
    });
    match status_rx.recv_timeout(timeout) {
        Ok(Ok(status)) => {
            join_pump_bounded(out_pump);
            join_pump_bounded(err_pump);
            let guard = shared.lock().expect("result lock");
            if cancel.is_cancelled() {
                return Err(cancelled());
            }
            if guard.saturated {
                let mut capped = guard.out.clone();
                capped.extend_from_slice(
                    format!("\n[wisp-bash: output truncated at {MAX_OUTPUT_BYTES} bytes]\n")
                        .as_bytes(),
                );
                return Ok(CommandReport {
                    output: capped,
                    saturated: true,
                });
            }
            if status.success() {
                return Ok(CommandReport {
                    output: guard.out.clone(),
                    saturated: false,
                });
            }
            let code = status.code().unwrap_or(-1);
            Err(err(
                -32020,
                format!("exit-status({code}): {}", head_line(&guard.out)),
            ))
        }
        Ok(Err(error)) => {
            join_pump_bounded(out_pump);
            join_pump_bounded(err_pump);
            Err(io(error))
        }
        Err(_) => {
            // recv_timeout fired. The gate is pre-reap: the `Child`
            // is still installed (the waiter holds it through the
            // shared mutex), so `kill_if_live` runs `try_wait` under
            // that lock and only signals a pid the OS still holds.
            // The flag-first fast path matters because the waiter
            // may already have reaped and simply not yet returned
            // from `wait()`.
            cancel.kill_if_live();
            // SIGKILL cannot be caught: the waiter thread's send is
            // now prompt, so this recv is bounded by process death,
            // not by the original deadline. A small fixed grace caps
            // the impossible case where the kill never lands
            // (non-unix no-op kill); then the pumps stay with the
            // orphaned child and this call fails instead of hanging.
            //
            // The grace is a grace, not a second deadline. It used to
            // be `timeout.max(5s)`, which handed the caller its whole
            // timeout back after that timeout had already fired: a
            // 300 second call could hold the host for about 600.
            let reaped = status_rx.recv_timeout(REAP_GRACE);
            if reaped.is_err() {
                return Err(err(-32015, "io: reap failed after kill"));
            }
            join_pump_bounded(out_pump);
            join_pump_bounded(err_pump);
            let guard = shared.lock().expect("timeout lock");
            if cancel.is_cancelled() {
                return Err(cancelled());
            }
            if guard.saturated {
                let mut capped = guard.out.clone();
                capped.extend_from_slice(
                    format!("\n[wisp-bash: output truncated at {MAX_OUTPUT_BYTES} bytes]\n")
                        .as_bytes(),
                );
                return Ok(CommandReport {
                    output: capped,
                    saturated: true,
                });
            }
            Err(err(-32021, "timeout: process group killed"))
        }
    }
}

/// Dispatches one call's params with a caller-owned cancel state
/// (the main loop shares it to settle supervisor cancels).
pub fn dispatch_with(
    method: &str,
    params: &[u8],
    cancel: &CancelState,
) -> Result<Vec<u8>, RpcError> {
    if method != "bash/run" {
        return Err(RpcError::unknown_method());
    }
    let params = parse_params(params)?;
    let command = params.get_str("command")?;
    if command.is_empty() {
        return Err(malformed("command must be non-empty"));
    }
    if command.len() > MAX_COMMAND_BYTES {
        return Err(err(
            -32013,
            format!("too-large: command over {MAX_COMMAND_BYTES}"),
        ));
    }
    let timeout_ms = match params.opt_int("timeout_ms")? {
        None => DEFAULT_TIMEOUT_MS,
        Some(ms) if (1..=MAX_TIMEOUT_MS as i64).contains(&ms) => ms as u64,
        Some(_) => return Err(malformed("timeout_ms out of range 1..=300000")),
    };
    let workdir = match params.opt_str("workdir")? {
        None => None,
        Some(dir) => {
            let path = Path::new(dir);
            if !path.is_absolute() || !path.is_dir() {
                return Err(outside_root());
            }
            // Canonicalize at check time so the validated path and
            // the spawned-into path are the same object; the spawn
            // site holds it across the remaining window.
            Some(std::fs::canonicalize(path).map_err(io)?)
        }
    };
    run_command(
        command,
        Duration::from_millis(timeout_ms),
        workdir.as_deref(),
        cancel,
    )
}

/// Dispatches one call's params with a fresh, never-cancelled
/// state (direct calls outside the supervised main loop).
pub fn dispatch(method: &str, params: &[u8]) -> Result<Vec<u8>, RpcError> {
    dispatch_with(method, params, &CancelState::new())
}

/// Registry manifest for host-side staging.
pub fn manifest() -> PluginManifest {
    PluginManifest {
        id: corelib::ids::PluginId::new("eve-bash").expect("static id"),
        contributions: METHODS
            .iter()
            .map(|name| Contribution {
                models: Vec::new(),
                kind: ContributionKind::Tool,
                name: name.to_string(),
            })
            .collect(),
    }
}

/// Approval catalog descriptor for host-side policy wiring.
pub fn descriptors() -> Vec<ToolDescriptor> {
    vec![ToolDescriptor {
        name: "bash/run".to_string(),
        description: "run a shell command with bounded output and timeout".to_string(),
        params: ParamSchema {
            required: vec![ParamField {
                name: "command".to_string(),
                kind: ParamKind::String,
            }],
            optional: vec![
                ParamField {
                    name: "timeout_ms".to_string(),
                    kind: ParamKind::Integer,
                },
                ParamField {
                    name: "workdir".to_string(),
                    kind: ParamKind::String,
                },
            ],
        },
        shaping: Default::default(),
    }]
}
