//! First-party git plugin (EVE-25): bounded read-only
//! `git/status`, `git/diff`, `git/log` over an argv-pinned git
//! binary. Only ever runs those three verbs with lock-free,
//! pager-free, prompt-free flags; approval-before-dispatch is the
//! boundary. See `docs/design/git-plugin-v0.md`.
//!
//! The crate also owns the **worktree** side of git
//! ([`worktree`]): one working tree per agent, so a hundred agents do
//! not fight over one `.git` and its `index.lock`. That side is a
//! library the CLI drives, not a plugin method: a session does not get
//! to make worktrees for itself.

use pluginapi::approval::{ParamField, ParamKind, ParamSchema, ToolDescriptor};
use pluginapi::registry::{Contribution, ContributionKind, PluginManifest};
use pluginapi::RpcError;
#[cfg(unix)]
use rustix::process::{kill_process_group, Pid, Signal};
use std::collections::BTreeMap;
use std::io::Read;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub mod worktree;

/// Methods served by this plugin.
pub const METHODS: [&str; 3] = ["git/status", "git/diff", "git/log"];
/// Max composed output bytes per call (under the 64 KiB call budget).
pub const MAX_OUTPUT_BYTES: usize = 32 * 1024;
/// Default `git/log` entry count.
pub const DEFAULT_LOG_LIMIT: i64 = 20;
/// Max `git/log` entry count.
pub const MAX_LOG_LIMIT: i64 = 100;
/// Default per-call deadline.
pub const DEFAULT_TIMEOUT_MS: u64 = 30_000;
/// Max per-call deadline.
pub const MAX_TIMEOUT_MS: u64 = 300_000;
/// Stderr bytes scanned for failure diagnostics.
pub const STDERR_HEAD_BYTES: usize = 1024;

/// How long the deadline path waits for the killed child's exit
/// before it gives up on the reap. It is a grace, not a second
/// deadline: SIGKILL cannot be caught, so the wait is normally
/// bounded by process death.
const REAP_GRACE: Duration = Duration::from_secs(5);

/// Joins both output pumps inside the call's remaining budget.
///
/// `git` is not a leaf process: it runs configured helpers
/// (`core.fsmonitor`, `diff.external`) that inherit its pipes. A helper
/// that outlives git keeps the pipe's write end open, so EOF never
/// arrives and an unbounded join holds the call open past its own
/// deadline — the plugin never returns and never reports its own
/// `-32021`. The child is already reaped when this runs, so the bytes
/// git wrote are in the pipe; what is missing is only the EOF that a
/// lingering helper withholds. The contract's promise is a bounded
/// wait, so a pump that is still blocked when the budget runs out is
/// the timeout: the caller is told the deadline was the cause instead
/// of being handed a result whose completeness cannot be shown.
///
/// Returns `None` when a pump is still blocked at the deadline.
fn join_pumps_bounded(
    out: std::thread::JoinHandle<Vec<u8>>,
    err_pump: std::thread::JoinHandle<Vec<u8>>,
    budget: Duration,
    cancelled: &mut dyn FnMut() -> bool,
) -> Option<(Vec<u8>, Vec<u8>)> {
    let deadline = std::time::Instant::now().checked_add(budget)?;
    while (!out.is_finished() || !err_pump.is_finished()) && std::time::Instant::now() < deadline {
        if cancelled() {
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    if !out.is_finished() || !err_pump.is_finished() {
        // Dropping the handles detaches the pumps: a helper still
        // holding the pipe keeps them reading until it lets go, and
        // the call is already returning its timeout.
        return None;
    }
    Some((
        out.join().expect("stdout pump"),
        err_pump.join().expect("stderr pump"),
    ))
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

fn not_found(what: impl Into<String>) -> RpcError {
    err(-32010, what.into())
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
/// mirroring the `wisp-fs`/`wisp-bash` strict subset.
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
    // `repo` became optional, so a required-string accessor with no
    // caller would be dead code; `opt_str` is the one the tools use.
    fn opt_str(&self, name: &str) -> Result<Option<&str>, RpcError> {
        match self.fields.get(name) {
            None => Ok(None),
            Some(Param::Str(value)) => Ok(Some(value)),
            Some(_) => Err(malformed(format!("{name} must be a string"))),
        }
    }

    fn opt_int(&self, name: &str, default: i64) -> Result<i64, RpcError> {
        match self.fields.get(name) {
            None => Ok(default),
            Some(Param::Int(value)) => Ok(*value),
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

/// Caps composed output at `MAX_OUTPUT_BYTES`, cutting back to the
/// last newline so the truncation marker starts on its own line.
/// The marker itself is budgeted inside the cap: truncating to
/// the cap and then appending would ship `cap + marker` bytes
/// under a documented per-call cap.
fn cap_output(mut out: Vec<u8>) -> Vec<u8> {
    if out.len() <= MAX_OUTPUT_BYTES {
        return out;
    }
    let marker = format!("\n[wisp-git: output truncated at {MAX_OUTPUT_BYTES} bytes]\n");
    out.truncate(MAX_OUTPUT_BYTES.saturating_sub(marker.len()));
    if let Some(line) = out.iter().rposition(|b| *b == b'\n') {
        out.truncate(line + 1);
    }
    out.extend_from_slice(marker.as_bytes());
    out
}

/// Starts `command` in `repo` with the directory held open across
/// spawn, returning the hold for the caller to keep alive through
/// `spawn`: canonicalize makes the checked and used paths the same
/// object, and on Linux the open fd pins that object's identity —
/// the child starts in `/proc/self/fd/N`, so a post-open path swap
/// cannot redirect it. `O_NOFOLLOW` plus the verify-back (the held
/// fd must resolve to the canonical path just checked) fails closed
/// when the path stops naming the checked directory at open time.
///
/// The hold deliberately carries no `CLOEXEC`: under the
/// process-group spawn path a `CLOEXEC` hold is closed before the
/// child's chdir resolves, failing the spawn with `ENOTDIR`. The
/// parent drops its copy after `spawn` returns; the child inherits
/// one read-only directory fd alongside a cwd that already pins the
/// same directory.
#[cfg(target_os = "linux")]
fn start_held(
    command: &mut std::process::Command,
    repo: &Path,
) -> Result<Option<std::fs::File>, RpcError> {
    use rustix::fs::{open, Mode, OFlags};
    let canonical = std::fs::canonicalize(repo).map_err(io)?;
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
        return Err(io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "repo changed between check and spawn",
        )));
    }
    command.current_dir(&proc);
    Ok(Some(std::fs::File::from(fd)))
}

/// Non-Linux fallback: no `/proc/self/fd` to hold through, so the
/// child starts in the canonical path and there is no hold to keep
/// (`None`). Checked and used stay the same object; the residual
/// swap window is documented, not closed.
#[cfg(not(target_os = "linux"))]
fn start_held(
    command: &mut std::process::Command,
    repo: &Path,
) -> Result<Option<std::fs::File>, RpcError> {
    let canonical = std::fs::canonicalize(repo).map_err(io)?;
    command.current_dir(&canonical);
    Ok(None)
}

/// Runs one git verb with lock-free/pager-free/prompt-free flags, a
/// bounded output take, and a caller deadline. Public so sibling
/// crates that shell to git (fleet's landing) share the one
/// deadline-and-cap implementation instead of growing their own.
///
/// `git` is not a leaf process: it runs configured helpers (`core.fsmonitor`
/// for status, `diff.external` and textconv for diff) that inherit these
/// pipes. The child therefore leads its own process group and the timeout
/// path signals the group, without taking the `Child` lock — the waiter
/// thread holds that lock across `wait()`, so a lock-based kill could not
/// run until the child exited, which is exactly what the deadline waits
/// for. The status wait and the pumps are then bounded rather than joined,
/// so no surviving helper can hold the call open.
pub fn run_git(
    git: &Path,
    repo: &Path,
    args: &[&str],
    timeout: Duration,
) -> Result<Vec<u8>, RpcError> {
    let (mut stdout, truncated) = run_git_bounded(git, repo, args, timeout, MAX_OUTPUT_BYTES)?;
    if truncated {
        if let Some(line) = stdout.iter().rposition(|byte| *byte == b'\n') {
            stdout.truncate(line + 1);
        }
        stdout.extend_from_slice(
            format!("\n[wisp-git: output truncated at {MAX_OUTPUT_BYTES} bytes]\n").as_bytes(),
        );
    }
    Ok(stdout)
}

/// Capture bounded raw output and indicate whether its tail was cut.
pub fn run_git_bounded(
    git: &Path,
    repo: &Path,
    args: &[&str],
    timeout: Duration,
    output_limit: usize,
) -> Result<(Vec<u8>, bool), RpcError> {
    run_git_bounded_with_cancel(git, repo, args, timeout, output_limit, &mut || false)
}

/// Capture bounded Git output while polling the caller's cancellation hook.
pub fn run_git_bounded_with_cancel(
    git: &Path,
    repo: &Path,
    args: &[&str],
    timeout: Duration,
    output_limit: usize,
    cancelled: &mut dyn FnMut() -> bool,
) -> Result<(Vec<u8>, bool), RpcError> {
    if cancelled() {
        return Err(err(-32022, "git cancelled"));
    }
    let started = std::time::Instant::now();
    let mut command = std::process::Command::new(git);
    // Held across spawn (see `start_held`): the binding outlives
    // `spawn` below, so the child enters the checked directory
    // itself, not a re-walked path.
    let _held = start_held(&mut command, repo)?;
    command
        .arg("--no-pager")
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0");
    #[cfg(unix)]
    command.process_group(0);
    let mut child = command.spawn().map_err(io)?;
    let pid = child.id();
    let stdout = child.stdout.take().expect("stdout piped");
    let stderr = child.stderr.take().expect("stderr piped");
    let child = Arc::new(Mutex::new(child));
    let out_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout
            .take((output_limit.saturating_add(1)) as u64)
            .read_to_end(&mut buf);
        buf
    });
    let err_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 8192];
        let mut stderr = stderr;
        // Drain the whole pipe, keeping only the head. Closing the
        // read end at the cap would SIGPIPE the child: git dies by
        // signal before it can write the diagnostic the head was
        // meant to preserve, and the plugin then reports
        // "git failed(signal)" instead of what git said. The stdout
        // pump has the same shape, and there the oversize case is
        // explicitly treated as a truncation.
        while let Ok(read) = stderr.read(&mut chunk) {
            if read == 0 {
                break;
            }
            let room = STDERR_HEAD_BYTES.saturating_sub(buf.len());
            if room > 0 {
                buf.extend_from_slice(&chunk[..room.min(read)]);
            }
        }
        buf
    });
    let waiter = Arc::clone(&child);
    let (status_tx, status_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let status = waiter.lock().expect("wait lock").wait();
        let _ = status_tx.send(status);
    });
    let mut stopped = false;
    let status = loop {
        stopped |= cancelled();
        let remaining = timeout.saturating_sub(started.elapsed());
        if stopped || remaining.is_zero() {
            break Err(std::sync::mpsc::RecvTimeoutError::Timeout);
        }
        match status_rx.recv_timeout(remaining.min(Duration::from_millis(20))) {
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            result => break result,
        }
    };
    match status {
        Ok(Ok(status)) => {
            // The output pumps are joined inside the call's remaining
            // budget. A repository-configured helper (`core.fsmonitor`,
            // `diff.external`) can outlive git and keep the pipe's
            // write end open, so EOF never arrives and an unbounded
            // join holds the call open past its deadline — the
            // contract's promise is a bounded wait, and the deadline
            // is the limit of what is promised. A pipe still open when
            // the budget runs out is therefore the timeout, never a
            // partial result.
            let remaining = timeout.saturating_sub(started.elapsed());
            let Some((stdout, stderr)) =
                join_pumps_bounded(out_handle, err_handle, remaining, cancelled)
            else {
                if cancelled() {
                    #[cfg(unix)]
                    if let Some(pid) = Pid::from_raw(pid as i32) {
                        let _ = kill_process_group(pid, Signal::KILL);
                    }
                    return Err(err(-32022, "git cancelled"));
                }
                return Err(err(-32021, "timeout: git output pipe still open"));
            };
            // Saturation wins: a capped pipe take SIGPIPEs large
            // outputs, so a signal-death with a full buffer is still
            // a truncated success, never a failure.
            if stdout.len() > output_limit {
                let mut capped = stdout;
                capped.truncate(output_limit);
                return Ok((capped, true));
            }
            if status.success() {
                return Ok((stdout, false));
            }
            let code = status.code().unwrap_or(-1);
            // Outside a repo the verbs disagree: `status`/`log`
            // exit 128 with "not a git repository", bare `diff`
            // exits 129 — or dies on SIGPIPE mid-usage-dump —
            // with "Not a git repository". Either means
            // not-a-repo, never a mutation failure.
            let stderr_text = String::from_utf8_lossy(&stderr).to_lowercase();
            if (code == 128 || code == 129 || code == -1) && stderr_text.contains("git repository")
            {
                // The repo path is caller-controlled and lands in a frame
                // message, which `Frame::validate` rejects on `"`, `\`, or
                // any byte outside 32..=126. Unfolded, a directory named
                // `qu"ote` made the plugin answer an uncorrelated
                // `-32603` instead of `-32010`, so the path is cleaned
                // like every other diagnostic here.
                return Err(not_found(format!(
                    "not-a-repo: {}",
                    token_clean(&repo.display().to_string(), 400)
                )));
            }
            let head = token_clean(&String::from_utf8_lossy(&stderr), 400);
            let code_text = status
                .code()
                .map(|c| c.to_string())
                .unwrap_or_else(|| "signal".to_string());
            Err(err(-32020, format!("git failed({code_text}): {head}")))
        }
        Ok(Err(error)) => Err(io(error)),
        Err(_) => {
            // Lock-free group kill: the waiter thread holds the `Child`
            // lock across `wait()`, so a lock-based kill would only run
            // once the child exited — after the deadline it is there to
            // enforce. The group signal already reaches the child (it
            // leads its own process group); the direct kill below is a
            // best-effort backup via try_lock, so a stuck waiter can
            // never re-block the deadline path.
            #[cfg(unix)]
            if let Some(pid) = Pid::from_raw(pid as i32) {
                let _ = kill_process_group(pid, Signal::KILL);
            }
            if let Ok(mut guarded) = child.try_lock() {
                let _ = guarded.kill();
            }
            // Bound the status wait, and detach the pumps instead of
            // joining them: a helper that outlived the group kill can still
            // hold these pipes open, and each pump reads a bounded number
            // of bytes and exits when its pipe closes.
            // A grace, not a second deadline: it used to be
            // `timeout.max(5s)`, which handed the caller its whole
            // timeout back after that timeout had already fired, so
            // a 300 second call could hold the host for about 600.
            let _ = status_rx.recv_timeout(REAP_GRACE);
            drop(out_handle);
            drop(err_handle);
            if stopped {
                Err(err(-32022, "git cancelled"))
            } else {
                Err(err(-32021, "timeout: git child killed"))
            }
        }
    }
}

/// Unmerged porcelain pairs per `git status` short-format docs.
fn is_unmerged(x: u8, y: u8) -> bool {
    matches!(
        (x, y),
        (b'D', b'D')
            | (b'A', b'U')
            | (b'U', b'D')
            | (b'U', b'A')
            | (b'D', b'U')
            | (b'A', b'A')
            | (b'U', b'U')
    )
}

/// Reads the `[ahead N, behind M]` counts from a `--branch` header.
///
/// Splitting on `' '` separated the KEYWORD from its number: the
/// chunks were `ahead` and `1`, so `strip_prefix("ahead")` yielded an
/// empty string and `parse()` fell through to `unwrap_or(0)`. Every
/// count came back 0 — an agent asking `git/status` whether it was
/// behind upstream was always told it was level. The only test covered
/// the no-upstream case, where 0 is correct, so nothing caught it.
///
/// Separate the two parts explicitly, and treat a malformed count as 0
/// rather than folding it into the same value as "in sync" only where
/// the keyword itself is genuinely absent.
fn parse_ahead_behind(branch: &str) -> (u64, u64) {
    let mut ahead = 0;
    let mut behind = 0;
    for part in branch
        .split([',', '[', ']'])
        .map(str::trim)
        .filter(|part| !part.is_empty())
    {
        let mut fields = part.split_whitespace();
        let (Some(keyword), Some(count)) = (fields.next(), fields.next()) else {
            continue;
        };
        let Ok(count) = count.parse::<u64>() else {
            continue;
        };
        match keyword {
            "ahead" => ahead = count,
            "behind" => behind = count,
            _ => {}
        }
    }
    (ahead, behind)
}

/// Renders the header plus newline-delimited porcelain entries from
/// NUL-split `status --porcelain=v1 -z --branch` output. With `-z`,
/// rename entries arrive reversed (`to\0from`); they are restored
/// to porcelain's `from -> to` reading order.
fn render_status(raw: &[u8]) -> Vec<u8> {
    let mut chunks = raw.split(|b| *b == 0);
    let branch_line = chunks.next().unwrap_or_default();
    let branch_line = String::from_utf8_lossy(branch_line);
    let branch_line = branch_line.strip_prefix("## ").unwrap_or("");
    let (branch, upstream) = if let Some(rest) = branch_line.strip_prefix("No commits yet on ") {
        (
            rest.split(' ').next().unwrap_or("").to_string(),
            "none".to_string(),
        )
    } else if branch_line.starts_with("HEAD (no branch") {
        ("detached".to_string(), "none".to_string())
    } else {
        match branch_line.split_once("...") {
            Some((name, rest)) => {
                let upstream = rest.split([' ', '[']).next().unwrap_or("");
                let upstream = if upstream.is_empty() {
                    "none"
                } else {
                    upstream
                };
                (name.to_string(), upstream.to_string())
            }
            None => (
                branch_line.split(' ').next().unwrap_or("").to_string(),
                "none".to_string(),
            ),
        }
    };
    let (ahead, behind) = parse_ahead_behind(branch_line);
    let mut entries: Vec<Vec<u8>> = Vec::new();
    let mut conflicts = 0u64;
    // A pending rename target waiting for its `from` chunk.
    let mut rename_to: Option<Vec<u8>> = None;
    for chunk in chunks {
        if chunk.is_empty() {
            continue;
        }
        if let Some(to) = rename_to.take() {
            let mut line = Vec::with_capacity(chunk.len() + to.len() + 8);
            line.extend_from_slice(&to[..2]);
            line.extend_from_slice(b" ");
            line.extend_from_slice(chunk);
            line.extend_from_slice(b" -> ");
            line.extend_from_slice(&to[3..]);
            entries.push(line);
            continue;
        }
        if chunk.len() < 4 {
            continue;
        }
        let (x, y) = (chunk[0], chunk[1]);
        if is_unmerged(x, y) {
            conflicts += 1;
        }
        if x == b'R' || x == b'C' {
            rename_to = Some(chunk.to_vec());
            continue;
        }
        entries.push(chunk.to_vec());
    }
    let mut out = format!(
        "branch={branch} upstream={upstream} ahead={ahead} behind={behind} conflicts={conflicts}\n"
    )
    .into_bytes();
    for entry in entries {
        out.extend_from_slice(&entry);
        out.push(b'\n');
    }
    out
}

fn check_repo(params: &Params) -> Result<std::path::PathBuf, RpcError> {
    // `repo` is optional and defaults to the working directory.
    //
    // A model asking "what is the git status" has no way to name the
    // repository: it is never told the absolute path, and it was not
    // told that `.` was an acceptable spelling either — so it asked the
    // operator "which repository should I check?" and made no call at
    // all. The project the plugin was launched in is the only sensible
    // default, and it is the same directory a relative path resolves
    // against.
    let repo = match params.opt_str("repo")? {
        Some(text) if !text.trim().is_empty() => text.to_string(),
        _ => ".".to_string(),
    };
    let repo = repo.as_str();
    // A model is never told the absolute repository path, so the
    // spelling it can actually produce is the relative one: `.`, `.`
    // for the project it is editing, or a subdirectory. Refusing that
    // left every `git/*` call unusable from a real session — the model
    // asked for `git/status` on `"."` and got `-32602 repo must be
    // absolute` back, three times, and then correctly reported that the
    // tools did not work. A relative path resolves against the process
    // working directory, which is the project directory the host
    // launched this plugin in.
    //
    // Nothing is widened by accepting it: this plugin has no root
    // confinement, so an absolute path outside the project was already
    // accepted here. Both forms end at the same canonicalize below.
    let path = Path::new(repo);
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().map_err(io)?.join(path)
    };
    let path = path.as_path();
    if !path.is_dir() {
        return Err(not_found(format!(
            "repo missing: {}",
            token_clean(repo, 400)
        )));
    }
    // Canonicalize at check time so the validated path and the
    // spawned-into path are the same object; the spawn site holds
    // it across the remaining window.
    std::fs::canonicalize(path).map_err(io)
}

fn check_timeout(params: &Params) -> Result<Duration, RpcError> {
    match params.opt_int("timeout_ms", DEFAULT_TIMEOUT_MS as i64)? {
        ms if (1..=MAX_TIMEOUT_MS as i64).contains(&ms) => Ok(Duration::from_millis(ms as u64)),
        _ => Err(malformed("timeout_ms out of range 1..=300000")),
    }
}

fn op_status(git: &Path, params: &Params) -> Result<Vec<u8>, RpcError> {
    let repo = check_repo(params)?;
    let timeout = check_timeout(params)?;
    let output = run_git(
        git,
        &repo,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--branch",
        ],
        timeout,
    )?;
    Ok(cap_output(render_status(&output)))
}

fn op_diff(git: &Path, params: &Params) -> Result<Vec<u8>, RpcError> {
    let repo = check_repo(params)?;
    let timeout = check_timeout(params)?;
    let staged = params.opt_int("staged", 0)?;
    if staged != 0 && staged != 1 {
        return Err(malformed("staged must be 0 or 1"));
    }
    let path = match params.opt_str("path")? {
        None => None,
        Some(path) if !path.is_empty() && path.len() <= 4096 => Some(path),
        _ => {
            return Err(malformed(
                "path must be a non-empty string under 4096 bytes",
            ))
        }
    };
    // `--no-ext-diff` is not enough: it disables external DIFF drivers,
    // while `diff.<name>.textconv` is a separate mechanism that runs a
    // program to convert a blob to text. Both are configured from the
    // REPOSITORY under inspection — `.gitattributes` names a driver and
    // `.git/config` gives it a command — so a hostile checkout made
    // `git/diff` execute arbitrary code with the user's authority.
    // Reproduced: a `.gitattributes` of `*.bin diff=pwn` plus a
    // `diff.pwn.textconv` shell one-liner created a file outside the
    // repository on a plain `git/diff` call.
    let mut args = vec!["diff", "--no-color", "--no-ext-diff", "--no-textconv"];
    if staged == 1 {
        args.push("--cached");
    }
    if path.is_some() {
        args.push("--");
    }
    if let Some(path) = path {
        args.push(path);
    }
    let output = run_git(git, &repo, &args, timeout)?;
    Ok(cap_output(output))
}

fn op_log(git: &Path, params: &Params) -> Result<Vec<u8>, RpcError> {
    let repo = check_repo(params)?;
    let timeout = check_timeout(params)?;
    let limit = params.opt_int("limit", DEFAULT_LOG_LIMIT)?;
    if !(1..=MAX_LOG_LIMIT).contains(&limit) {
        return Err(malformed("limit out of range 1..=100"));
    }
    let count = limit.to_string();
    let output = run_git(
        git,
        &repo,
        &["log", "--format=%H %s", "-n", &count],
        timeout,
    )?;
    Ok(cap_output(output))
}

/// Dispatches one call's params against `git`.
pub fn dispatch(git: &Path, method: &str, params: &[u8]) -> Result<Vec<u8>, RpcError> {
    let params = parse_params(params)?;
    match method {
        "git/status" => op_status(git, &params),
        "git/diff" => op_diff(git, &params),
        "git/log" => op_log(git, &params),
        _ => Err(RpcError::unknown_method()),
    }
}

/// Registry manifest for host-side staging: the plugin id plus its
/// three tool contributions.
pub fn manifest() -> PluginManifest {
    PluginManifest {
        id: corelib::ids::PluginId::new("eve-git").expect("static id"),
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

/// Approval catalog descriptors for host-side policy wiring.
pub fn descriptors() -> Vec<ToolDescriptor> {
    fn field(name: &str, kind: ParamKind) -> ParamField {
        ParamField {
            name: name.to_string(),
            kind,
        }
    }
    vec![
        ToolDescriptor {
            name: "git/status".to_string(),
            description: "read-only working tree status with conflict count; the project working directory when repo is omitted; an absolute repo path outside the project is accepted".to_string(),
            params: ParamSchema {
                required: vec![],
                optional: vec![field("repo", ParamKind::String), field("timeout_ms", ParamKind::Integer)],
            },
            shaping: Default::default(),
        },
        ToolDescriptor {
            name: "git/diff".to_string(),
            description: "read-only unified diff of unstaged or staged changes; the project working directory when repo is omitted; an absolute repo path outside the project is accepted".to_string(),
            params: ParamSchema {
                required: vec![],
                optional: vec![
                    field("repo", ParamKind::String),
                    field("staged", ParamKind::Integer),
                    field("path", ParamKind::String),
                    field("timeout_ms", ParamKind::Integer),
                ],
            },
            shaping: Default::default(),
        },
        ToolDescriptor {
            name: "git/log".to_string(),
            description: "read-only recent commit list; the project working directory when repo is omitted; an absolute repo path outside the project is accepted".to_string(),
            params: ParamSchema {
                required: vec![],
                optional: vec![
                    field("repo", ParamKind::String),
                    field("limit", ParamKind::Integer),
                    field("timeout_ms", ParamKind::Integer),
                ],
            },
            shaping: Default::default(),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::parse_ahead_behind;

    /// The `--branch` counts reach the caller.
    ///
    /// The parser split on `' '` as well as the separators, so `ahead`
    /// and its number became separate chunks and every count parsed to
    /// 0. An agent using `git/status` to decide whether it was behind
    /// upstream was always told it was level. The one existing test
    /// covered the no-upstream case, where 0 is the right answer.
    #[test]
    fn a_branch_header_reports_its_ahead_and_behind_counts() {
        assert_eq!(
            parse_ahead_behind("[ahead 1, behind 2]"),
            (1, 2),
            "both counts survive the parse"
        );
        assert_eq!(parse_ahead_behind("[ahead 7]"), (7, 0));
        assert_eq!(parse_ahead_behind("[behind 3]"), (0, 3));
        assert_eq!(
            parse_ahead_behind("[ahead 10, behind 20]"),
            (10, 20),
            "multi-digit counts are not truncated"
        );
        // The genuinely absent case still reads as level.
        assert_eq!(parse_ahead_behind("main"), (0, 0));
        assert_eq!(parse_ahead_behind(""), (0, 0));
    }
}
