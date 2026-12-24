//! Stdio MCP transport: one absolute-binary subprocess, one
//! reader thread, one stderr-drain thread. The read loop answers
//! server→client requests inline (`ping` → `{}`, everything else
//! `-32601`) so provider/loop authority is never reachable.

use super::{
    head_line, refuse_line, McpError, MAX_MCP_LINE_BYTES, MAX_NOTICES_PER_OP, MAX_PENDING_FRAMES,
    MAX_STDERR_TAIL_BYTES,
};
use provider::{esc, parse_json, JVal};
#[cfg(unix)]
use rustix::process::{kill_process_group, Pid, Signal};
use std::io::{BufReader, Read, Write};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// One inbound event from the reader thread.
#[derive(Debug)]
enum Incoming {
    /// Response matching (or not) our id.
    Message {
        id_json: String,
        result: Option<JVal>,
        error: Option<(i64, String)>,
    },
    /// Server→client request needing an inline answer.
    Request { id_json: String, method: String },
    /// Server notification (counted, discarded).
    Notice,
    /// EOF / child gone.
    Eof(String),
    /// A line past the byte cap (transport poisoned).
    Overlong,
    /// A line that is not JSON-RPC (transport poisoned).
    BadJson(String),
}

/// Stdio connection: owns the child, its stdin, and both
/// background threads. Single-owner; the client holds it behind
/// `&mut`.
#[derive(Debug)]
pub struct StdioConn {
    server: String,
    child: Option<Child>,
    stdin: Option<Arc<Mutex<ChildStdin>>>,
    incoming: Receiver<Incoming>,
    stderr_tail: Arc<Mutex<Vec<u8>>>,
    dead: Option<String>,
    pid: u32,
}

/// Outcome of a deadline-bounded request write: done inside the
/// budget, failed fast (closed stdin, dead child), or still blocked
/// when the budget ran out (the server stopped draining stdin).
///
/// Kept beside its only consumer: `notify` stays best-effort and
/// unbounded (a tiny handshake line that never waits on a full
/// pipe), while every measured `call` goes through the bound.
enum BoundedWrite {
    Done,
    Failed(String),
    TimedOut,
}

impl StdioConn {
    /// Spawn `binary` (must be absolute) with `args`, piped stdio,
    /// as a Unix group leader so cleanup kills descendants too.
    pub fn spawn(server: &str, binary: &str, args: &[&str]) -> Result<Self, McpError> {
        if !Path::new(binary).is_absolute() {
            return Err(McpError::Transport(format!(
                "stdio {server}: plugin binary must be an absolute path, got {binary:?}"
            )));
        }
        let mut cmd = Command::new(binary);
        cmd.args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        {
            cmd.process_group(0);
        }
        let mut child = cmd.spawn().map_err(|error| {
            McpError::Transport(format!("stdio {server}: spawn {binary:?} failed: {error}"))
        })?;
        let pid = child.id();
        let stdin = child.stdin.take().ok_or_else(|| {
            McpError::Transport(format!("stdio {server}: child has no stdin pipe"))
        })?;
        let stdout = child.stdout.take().ok_or_else(|| {
            McpError::Transport(format!("stdio {server}: child has no stdout pipe"))
        })?;
        let stderr = child.stderr.take().ok_or_else(|| {
            McpError::Transport(format!("stdio {server}: child has no stderr pipe"))
        })?;
        let (sender, incoming) = mpsc::sync_channel(MAX_PENDING_FRAMES);
        std::thread::spawn(move || read_loop(stdout, sender));
        let stderr_tail: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
        let tail = Arc::clone(&stderr_tail);
        std::thread::spawn(move || {
            let mut chunk = [0u8; 8192];
            let mut pipe = stderr;
            loop {
                let read = match pipe.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => n,
                };
                let mut guard = tail.lock().expect("stderr tail lock");
                guard.extend_from_slice(&chunk[..read]);
                let overflow = guard.len().saturating_sub(MAX_STDERR_TAIL_BYTES);
                if overflow > 0 {
                    guard.drain(..overflow);
                }
            }
        });
        Ok(StdioConn {
            server: server.to_string(),
            child: Some(child),
            stdin: Some(Arc::new(Mutex::new(stdin))),
            incoming,
            stderr_tail,
            dead: None,
            pid,
        })
    }

    fn check_dead(&self, op: &str) -> Result<(), McpError> {
        match &self.dead {
            Some(reason) => Err(McpError::Transport(format!(
                "stdio {} {op}: transport already dead: {reason}",
                self.server
            ))),
            None => Ok(()),
        }
    }

    fn kill(&mut self, why: &str) {
        kill_group(self.pid);
        // Death is evidenced (caller saw EOF/timeout/EPIPE), so a
        // blocking reap honestly collects the status; the child is
        // SIGKILLed so the wait cannot hang.
        if let Some(mut child) = self.child.take() {
            let status = child.wait().map(|s| s.to_string()).unwrap_or_default();
            self.stdin.take();
            self.dead = Some(if status.is_empty() {
                why.to_string()
            } else {
                format!("{why} (child status: {status})")
            });
        } else if self.dead.is_none() {
            self.stdin.take();
            self.dead = Some(why.to_string());
        }
    }

    fn stderr_head(&self) -> String {
        let guard = self.stderr_tail.lock().expect("stderr tail lock");
        let text = String::from_utf8_lossy(&guard);
        let head = head_line(&text);
        if head.is_empty() {
            String::new()
        } else {
            format!(" stderr: {head}")
        }
    }

    /// Best-effort notification write; failures poison the transport
    /// (a half-dead child must not linger as "connected").
    pub fn notify(&mut self, line: &str) {
        if self.dead.is_some() {
            return;
        }
        if self.write_line(line).is_err() {
            let tail = self.stderr_head();
            self.kill(&format!("notification write failed{tail}"));
        }
    }

    fn write_line(&mut self, line: &str) -> Result<(), String> {
        let stdin = match &self.stdin {
            Some(stdin) => Arc::clone(stdin),
            None => return Err("stdin closed".to_string()),
        };
        let mut guard = stdin.lock().expect("stdin lock");
        guard
            .write_all(line.as_bytes())
            .map_err(|e| e.to_string())?;
        guard.write_all(b"\n").map_err(|e| e.to_string())?;
        guard.flush().map_err(|e| e.to_string())
    }

    /// Deadline-bounded `write_line`: a server that stops draining
    /// stdin would otherwise hang this thread past the operation
    /// deadline with no kill. Mirrors the supervisor's writer thread:
    /// the blocking write runs on a dedicated thread joined by
    /// timeout; the caller kills the child on timeout, which closes
    /// the pipe and lets the thread finish instead of lingering on a
    /// half-framed connection.
    fn write_line_deadline(&self, line: &str, deadline: Duration) -> BoundedWrite {
        let stdin = match &self.stdin {
            Some(stdin) => Arc::clone(stdin),
            None => return BoundedWrite::Failed("stdin closed".to_string()),
        };
        let bytes = format!("{line}\n").into_bytes();
        let (tx, rx) = mpsc::sync_channel(1);
        let spawned = std::thread::Builder::new()
            .name("wisp-mcp-request-writer".to_string())
            .spawn(move || {
                let result = {
                    let mut guard = stdin.lock().expect("mcp stdin lock");
                    guard
                        .write_all(&bytes)
                        .and_then(|()| guard.flush())
                        .map_err(|error| error.to_string())
                };
                let _ = tx.send(result);
            });
        if spawned.is_err() {
            return BoundedWrite::Failed("request writer thread could not start".to_string());
        }
        match rx.recv_timeout(deadline) {
            Ok(Ok(())) => BoundedWrite::Done,
            Ok(Err(error)) => BoundedWrite::Failed(error),
            Err(mpsc::RecvTimeoutError::Timeout) => BoundedWrite::TimedOut,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                BoundedWrite::Failed("request writer thread disconnected".to_string())
            }
        }
    }

    /// One request/response round trip. The request bytes go out at
    /// most once, and the write itself runs inside the deadline: a
    /// server that stops draining stdin times out (and is killed)
    /// instead of hanging this thread. Anything after the write
    /// starts settles failed with outcome unknown — never retried
    /// (no replay).
    pub fn call(
        &mut self,
        server: &str,
        id: u64,
        line: &str,
        deadline: Duration,
    ) -> Result<JVal, McpError> {
        self.check_dead("call")?;
        // The deadline covers the write and the wait together: the
        // clock starts before the first byte, so a slow drain eats
        // the same budget as a slow answer.
        let start = Instant::now();
        match self.write_line_deadline(line, deadline) {
            BoundedWrite::Done => {}
            BoundedWrite::Failed(error) => {
                let tail = self.stderr_head();
                self.kill(&format!("request write failed: {error}{tail}"));
                return Err(McpError::Transport(format!(
                    "stdio {server}: request write failed (child gone?)"
                )));
            }
            BoundedWrite::TimedOut => {
                let tail = self.stderr_head();
                self.kill(&format!("request write timed out{tail}"));
                return Err(McpError::Timeout(format!(
                    "stdio {server}: request write timed out after {}ms",
                    deadline.as_millis()
                )));
            }
        }
        let want = format!("{id}");
        loop {
            let remaining = deadline.saturating_sub(start.elapsed());
            if remaining.is_zero() {
                self.kill("operation deadline elapsed");
                return Err(McpError::Timeout(format!(
                    "stdio {server}: no response within {}ms",
                    deadline.as_millis()
                )));
            }
            match self.incoming.recv_timeout(remaining) {
                Ok(Incoming::Message {
                    id_json,
                    result,
                    error,
                }) => {
                    if id_json != want {
                        // Another id (a late duplicate or a stray):
                        // not ours, keep waiting inside our budget.
                        continue;
                    }
                    if let Some((code, message)) = error {
                        return Err(McpError::Server {
                            code,
                            message: head_line(&message),
                        });
                    }
                    return result.ok_or_else(|| {
                        McpError::Protocol(format!(
                            "stdio {server}: response {id} has neither result nor error"
                        ))
                    });
                }
                Ok(Incoming::Request { id_json, method }) => {
                    // Inline refusal: no host callback, no authority.
                    // Deadline-bounded exactly like the request write
                    // above: a peer that has stopped draining stdin
                    // would otherwise hang this thread on the
                    // unbounded `write_line` past the operation
                    // deadline with no kill. That peer is reachable
                    // precisely here — it already emitted
                    // `MAX_PENDING_FRAMES` frames (so the read loop
                    // stopped draining it) and then stopped reading
                    // stdin. Using `remaining` keeps the refusal on
                    // the same budget as the wait it interrupts.
                    match self.write_line_deadline(&refuse_line(&id_json, &method), remaining) {
                        BoundedWrite::Done => {}
                        BoundedWrite::Failed(error) => {
                            let tail = self.stderr_head();
                            self.kill(&format!("refusal write failed: {error}{tail}"));
                            return Err(McpError::Transport(format!(
                                "stdio {server}: refusal write failed (child gone?)"
                            )));
                        }
                        BoundedWrite::TimedOut => {
                            self.kill("refusal write deadline elapsed");
                            return Err(McpError::Timeout(format!(
                                "stdio {server}: refusal write did not drain within {}ms",
                                deadline.as_millis()
                            )));
                        }
                    }
                }
                Ok(Incoming::Notice) => {}
                Ok(Incoming::Eof(detail)) => {
                    self.kill(&format!("child EOF: {detail}"));
                    return Err(McpError::Transport(format!(
                        "stdio {server}: child exited mid-call ({detail})"
                    )));
                }
                Ok(Incoming::Overlong) => {
                    self.kill("inbound line past byte cap");
                    return Err(McpError::Protocol(format!(
                        "stdio {server}: inbound line past {MAX_MCP_LINE_BYTES} bytes"
                    )));
                }
                Ok(Incoming::BadJson(detail)) => {
                    self.kill("inbound line is not JSON-RPC");
                    return Err(McpError::Protocol(format!(
                        "stdio {server}: inbound line is not JSON-RPC: {detail}"
                    )));
                }
                Err(_) => {
                    self.kill("operation deadline elapsed");
                    return Err(McpError::Timeout(format!(
                        "stdio {server}: no response within {}ms",
                        deadline.as_millis()
                    )));
                }
            }
        }
    }

    /// Close stdin, SIGKILL the group, reap. Threads exit on EOF.
    pub fn shutdown(&mut self) {
        self.kill("client shutdown");
    }

    /// True unless the transport was poisoned (write failure,
    /// EOF, overlong line, timeout, or shutdown).
    pub fn alive(&self) -> bool {
        self.dead.is_none()
    }

    /// Why the transport died (empty while alive); surfaced in
    /// handshake diagnostics instead of a bare "it died".
    pub fn died_because(&self) -> String {
        match &self.dead {
            Some(reason) => format!(": {reason}"),
            None => String::new(),
        }
    }
}

impl Drop for StdioConn {
    fn drop(&mut self) {
        self.kill("client dropped");
    }
}

/// Sends `SIGKILL` to the whole process group (the audited
/// wisp-bash pattern). Non-unix: no-op, `Child::kill` in `kill()`
/// is unavailable post-`take`, so document the gap instead —
/// no: keep it simple and honest: unix group kill here, and the
/// `Child` handle reap covers the leader everywhere.
#[cfg(unix)]
fn kill_group(pid: u32) {
    if let Some(pid) = Pid::from_raw(pid as i32) {
        let _ = kill_process_group(pid, Signal::KILL);
    }
}

#[cfg(not(unix))]
fn kill_group(_pid: u32) {}

/// Reader thread: byte-bounded lines (byte-at-a-time so a
/// newline-less flood cannot grow the buffer past the cap),
/// classified into responses, server requests, and notices.
fn read_loop(stdout: impl Read + Send + 'static, sender: SyncSender<Incoming>) {
    let mut reader = BufReader::new(stdout);
    let mut line: Vec<u8> = Vec::new();
    let mut byte = [0u8; 1];
    let mut notices = 0u64;
    loop {
        line.clear();
        let mut overlong = false;
        loop {
            let read = match reader.read(&mut byte) {
                Ok(0) => break,
                Ok(_) => true,
                Err(_) => break,
            };
            if !read {
                break;
            }
            if byte[0] == b'\n' {
                break;
            }
            if line.len() >= MAX_MCP_LINE_BYTES {
                overlong = true;
                // Drain to end of line so framing resyncs, then poison.
                loop {
                    match reader.read(&mut byte) {
                        Ok(0) => break,
                        Ok(_) => {}
                        Err(_) => break,
                    }
                    if byte[0] == b'\n' {
                        break;
                    }
                }
                break;
            }
            line.push(byte[0]);
        }
        if overlong {
            let _ = sender.send(Incoming::Overlong);
            return;
        }
        let text = match String::from_utf8(line.clone()) {
            Ok(text) => text,
            Err(_) => {
                if line.is_empty() {
                    let _ = sender.send(Incoming::Eof("stdout closed".to_string()));
                    return;
                }
                let _ = sender.send(Incoming::BadJson("not UTF-8".to_string()));
                return;
            }
        };
        let trimmed = text.trim();
        if trimmed.is_empty() {
            if line.is_empty() {
                // Zero bytes before newline/EOF means EOF.
                let _ = sender.send(Incoming::Eof("stdout closed".to_string()));
                return;
            }
            continue;
        }
        let value = match parse_json(trimmed.as_bytes()) {
            Ok(value) => value,
            Err(error) => {
                let _ = sender.send(Incoming::BadJson(head_line(&error.to_string())));
                return;
            }
        };
        if value.get("method").and_then(JVal::as_str).is_some() {
            // A method member means request or notification.
            match value.get("id") {
                Some(JVal::Null) | None => {
                    // Notification: count, discard (bounded queueing).
                    notices += 1;
                    if notices <= MAX_NOTICES_PER_OP as u64 {
                        let _ = sender.send(Incoming::Notice);
                    }
                }
                Some(id) => {
                    let id_json = match id {
                        JVal::Str(s) => esc(s),
                        JVal::Int(n) => n.to_string(),
                        _ => {
                            let _ = sender.send(Incoming::BadJson(
                                "request id is not a string/integer".to_string(),
                            ));
                            return;
                        }
                    };
                    let method = value
                        .get("method")
                        .and_then(JVal::as_str)
                        .unwrap_or("")
                        .to_string();
                    let _ = sender.send(Incoming::Request { id_json, method });
                }
            }
            continue;
        }
        // Otherwise it must be a response with a usable id.
        let id_json = match value.get("id") {
            Some(JVal::Str(s)) => esc(s),
            Some(JVal::Int(n)) => n.to_string(),
            _ => {
                let _ = sender.send(Incoming::BadJson("response has no usable id".to_string()));
                return;
            }
        };
        let result = value.get("result").cloned();
        let error = value.get("error").map(|e| {
            let code = match e.get("code") {
                Some(JVal::Int(n)) => *n,
                _ => -32603,
            };
            let message = e
                .get("message")
                .and_then(JVal::as_str)
                .unwrap_or("unknown error")
                .to_string();
            (code, message)
        });
        let _ = sender.send(Incoming::Message {
            id_json,
            result,
            error,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spawn_refuses_relative_binary() {
        let error = StdioConn::spawn("s", "relative/bin", &[]).unwrap_err();
        assert!(matches!(error, McpError::Transport(_)), "{error}");
    }

    /// The notice flood gate is connection-total: past
    /// MAX_NOTICES_PER_OP lifetime notices the reader drops them
    /// instead of queueing, while responses keep flowing.
    #[test]
    fn notice_gate_binds_per_connection_not_per_operation() {
        let mut feed = Vec::new();
        for _ in 0..(MAX_NOTICES_PER_OP + 1) {
            feed.extend_from_slice(b"{\"jsonrpc\":\"2.0\",\"method\":\"ping\"}\n");
        }
        let (sender, receiver) = std::sync::mpsc::sync_channel(4096);
        read_loop(std::io::Cursor::new(feed), sender);
        let mut notices = 0u64;
        while let Ok(item) = receiver.try_recv() {
            if matches!(item, Incoming::Notice) {
                notices += 1;
            }
        }
        assert_eq!(
            notices as usize, MAX_NOTICES_PER_OP,
            "exactly the cap is forwarded, the rest dropped"
        );
    }
}
