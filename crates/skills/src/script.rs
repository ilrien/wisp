//! Declarative script plugins (direction plan, Unit 3).
//!
//! A skill tool with a `run:` frontmatter field names an executable
//! script inside its own skill directory. [`run_skill_tool`] executes
//! it: params JSON on stdin, result bytes on stdout, diagnostics on
//! stderr, bounded time and output. No build step, no registry import,
//! no new manifest shape — the same `SkillTool` the catalog already
//! projects, now with an executor.
//!
//! Contract (normative; also `docs/design/skills-scripts-v0.md`):
//!
//! - `run` is a relative normal path (`a/b.sh`, never absolute or
//!   `..`) resolving under the skill directory. Symlinks are refused.
//! - The script runs with its working directory set to the skill
//!   directory and an inherited environment (operators: process env,
//!   including secrets, is visible to scripts by construction).
//! - Params arrive as UTF-8 JSON on stdin; stdout (up to
//!   [`MAX_SCRIPT_OUTPUT_BYTES`]) is the result. Exit 0 succeeds;
//!   any other exit fails with the stderr excerpt attached.
//! - The child is killed past `timeout` (capped by
//!   [`MAX_SCRIPT_TIMEOUT_SECS`]). Descendants that outlive the child
//!   holding its pipes open cannot block the caller past a short
//!   reap grace; the result is then marked [`ScriptResult::truncated`].

use super::{relative_is_normal, Skill, SkillError};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Largest params document accepted on stdin.
pub const MAX_SCRIPT_INPUT_BYTES: usize = 1 << 20;
/// Largest script stdout accepted (matches the v0 frame cap).
pub const MAX_SCRIPT_OUTPUT_BYTES: usize = 1 << 20;
/// Largest stderr excerpt kept for diagnostics.
pub const MAX_SCRIPT_STDERR_BYTES: usize = 4096;
/// Longest caller deadline accepted, in seconds.
pub const MAX_SCRIPT_TIMEOUT_SECS: u64 = 600;
/// Caller deadline when none is given, in seconds.
pub const DEFAULT_SCRIPT_TIMEOUT_SECS: u64 = 30;
/// Grace to drain pipes after the child is gone before giving up and
/// marking the result truncated (orphaned descendants holding pipes).
const REAP_GRACE: Duration = Duration::from_secs(5);
/// Poll interval while waiting for the child.
const WAIT_POLL: Duration = Duration::from_millis(5);
/// Largest `run:` reference in bytes.
pub const MAX_RUN_REF_BYTES: usize = 128;

/// Successful script execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptResult {
    /// Raw stdout bytes (up to [`MAX_SCRIPT_OUTPUT_BYTES`]).
    pub output: Vec<u8>,
    /// UTF-8-lossy stderr excerpt (up to [`MAX_SCRIPT_STDERR_BYTES`]).
    pub stderr: String,
    /// Process exit code (0 by construction here).
    pub exit_code: i32,
    /// True when pipe readers were abandoned (descendants outlived
    /// the child holding its pipes); `output`/`stderr` are partial.
    pub truncated: bool,
}

/// Validates a `run:` frontmatter value: non-empty, short, relative,
/// all-normal components. Existence and file kind are checked against
/// the skill directory at parse time, executability at run time.
pub fn validate_run_ref(path: &Path, run: &str) -> Result<PathBuf, SkillError> {
    let run = run.trim();
    if run.is_empty() || run.len() > MAX_RUN_REF_BYTES {
        return Err(SkillError::InvalidTool {
            path: path.to_path_buf(),
            reason: format!("`run` must be 1..={MAX_RUN_REF_BYTES} bytes"),
        });
    }
    // Backslash is a separator on Windows and a valid filename byte
    // on Unix; refusing it keeps refs portable and unambiguous.
    if run.contains('\\') {
        return Err(SkillError::InvalidTool {
            path: path.to_path_buf(),
            reason: format!("`run` {run:?} must not contain backslashes"),
        });
    }
    let relative = PathBuf::from(run);
    if !relative_is_normal(&relative) {
        return Err(SkillError::InvalidTool {
            path: path.to_path_buf(),
            reason: format!("`run` {run:?} must be a relative normal path"),
        });
    }
    Ok(relative)
}

/// Checks every declared `run` target exists as a non-symlink regular
/// file under the skill directory. Called by the skill parser after
/// collecting tools, so missing scripts are malformed skills, not
/// runtime surprises.
pub fn validate_run_targets(
    skill_dir: &Path,
    tools: &[super::SkillTool],
) -> Result<(), SkillError> {
    for tool in tools {
        let Some(run) = tool.run.as_ref() else {
            continue;
        };
        let target = skill_dir.join(run);
        match std::fs::symlink_metadata(&target) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(SkillError::Symlink { path: target });
            }
            Ok(metadata) if metadata.is_file() => {}
            Ok(_) => {
                return Err(SkillError::InvalidTool {
                    path: tool.source.clone(),
                    reason: format!("`run` target {} is not a file", target.display()),
                });
            }
            Err(_) => {
                return Err(SkillError::InvalidTool {
                    path: tool.source.clone(),
                    reason: format!("`run` target {} does not exist", target.display()),
                });
            }
        }
        // The final component is not the whole path. A symlinked
        // intermediate directory (`sub -> /etc` with `run: sub/foo`)
        // is followed by `symlink_metadata`, so the target resolves
        // outside the skill directory and is executed from there. The
        // resolved target has to be under the resolved skill
        // directory.
        let root = std::fs::canonicalize(skill_dir).map_err(|error| SkillError::InvalidTool {
            path: tool.source.clone(),
            reason: format!("skill directory cannot be resolved: {error}"),
        })?;
        let resolved = std::fs::canonicalize(&target).map_err(|error| SkillError::InvalidTool {
            path: tool.source.clone(),
            reason: format!(
                "`run` target {} cannot be resolved: {error}",
                target.display()
            ),
        })?;
        if !resolved.starts_with(&root) {
            return Err(SkillError::InvalidTool {
                path: tool.source.clone(),
                reason: format!(
                    "`run` target {} resolves outside the skill directory",
                    target.display()
                ),
            });
        }
    }
    Ok(())
}

/// Executes one declared tool. Params go to stdin as JSON; stdout is
/// the result. Exit 0 succeeds, anything else fails, the deadline
/// kills.
pub fn run_skill_tool(
    skill: &Skill,
    tool_name: &str,
    params_json: &str,
    timeout: Duration,
) -> Result<ScriptResult, SkillError> {
    if timeout.is_zero() || timeout > Duration::from_secs(MAX_SCRIPT_TIMEOUT_SECS) {
        return Err(SkillError::InvalidTool {
            path: skill.source.clone(),
            reason: format!("timeout must be 1..={MAX_SCRIPT_TIMEOUT_SECS}s"),
        });
    }
    if params_json.len() > MAX_SCRIPT_INPUT_BYTES {
        return Err(SkillError::TooLarge {
            path: skill.source.clone(),
            limit: MAX_SCRIPT_INPUT_BYTES,
        });
    }
    let tool = skill
        .tools
        .iter()
        .find(|tool| tool.name == tool_name)
        .ok_or_else(|| SkillError::InvalidTool {
            path: skill.source.clone(),
            reason: format!("unknown tool {tool_name:?}"),
        })?;
    let Some(run) = tool.run.as_ref() else {
        return Err(SkillError::InvalidTool {
            path: tool.source.clone(),
            reason: format!("tool {tool_name:?} declares no `run` script"),
        });
    };
    // Absolute paths throughout: `Command` may resolve a relative
    // program against the child's working directory (posix_spawn
    // semantics) instead of ours, so relative skill roots would
    // otherwise mis-resolve the script.
    let skill_dir = std::fs::canonicalize(&skill.source).map_err(|error| SkillError::Io {
        path: skill.source.clone(),
        detail: error.to_string(),
    })?;
    let script = skill_dir.join(run);
    // Re-check kind at run time: the directory may have changed since
    // discovery (TOCTOU is inherent here; this narrows the window and
    // turns swaps into errors instead of silent mis-execution).
    match std::fs::symlink_metadata(&script) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err(SkillError::Symlink { path: script });
        }
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => {
            return Err(SkillError::InvalidTool {
                path: tool.source.clone(),
                reason: format!("`run` target {} is not a file", script.display()),
            });
        }
        Err(error) => {
            return Err(SkillError::Io {
                path: script,
                detail: error.to_string(),
            });
        }
    }
    // Re-apply the PARSE-TIME containment check, which is the one
    // that actually catches an escape. The check above inspects only
    // the final component, so it cannot see an intermediate symlink:
    // `run: sub/foo` with `sub -> /etc` planted after discovery passes
    // `symlink_metadata(script).is_file()` and the outside script
    // executes with the inherited environment. Re-canonicalizing here
    // and requiring the resolved target to stay under the resolved
    // skill directory is the same test `validate_run_targets` makes at
    // parse time, so a swap between discovery and execution is caught
    // instead of narrowing the window only.
    {
        let root = std::fs::canonicalize(&skill_dir).map_err(|error| SkillError::Io {
            path: skill_dir.clone(),
            detail: error.to_string(),
        })?;
        let resolved = std::fs::canonicalize(&script).map_err(|error| SkillError::Io {
            path: script.clone(),
            detail: error.to_string(),
        })?;
        if !resolved.starts_with(&root) {
            return Err(SkillError::InvalidTool {
                path: tool.source.clone(),
                reason: format!(
                    "`run` target {} resolves outside the skill directory",
                    script.display()
                ),
            });
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let executable = std::fs::metadata(&script)
            .map(|metadata| metadata.permissions().mode() & 0o111 != 0)
            .unwrap_or(false);
        if !executable {
            return Err(SkillError::NotExecutable { path: script });
        }
    }
    let mut command = Command::new(&script);
    command
        .current_dir(&skill_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command.spawn().map_err(|error| SkillError::Io {
        path: script.clone(),
        detail: error.to_string(),
    })?;
    // The operation clock starts HERE, not at the wait: the stdin
    // write is part of the call, so a script that drains stdin just
    // under the deadline and then hangs gets the remaining budget,
    // not a second full one. The caller's timeout is one deadline
    // for the whole operation.
    let started = Instant::now();
    // Params in, then close stdin for a clean EOF. A broken pipe
    // means the child already exited; the wait below reports it.
    //
    // The write is bounded by a dedicated thread + the operation
    // deadline, so a child that never drains stdin cannot hang the
    // host thread past the caller's timeout. Killing the child on
    // timeout closes the pipe and lets the writer thread finish
    // instead of lingering on a half-framed connection. A truncated
    // params document is a protocol desync, so a partial write
    // surfaces as an `Io` error -- not the `let _` the previous
    // code discarded. Mirrors the bounded-write shape used by
    // `mcps::write_line_deadline` and `supervise::write_request`:
    // a dedicated thread is the only way to make a blocking pipe
    // write honor a deadline, and killing the child on timeout is
    // what releases the thread.
    if let Some(stdin) = child.stdin.take() {
        write_stdin_deadline(
            stdin,
            params_json.as_bytes(),
            timeout,
            &mut child,
            script.clone(),
        )?;
    }
    let (sender, receiver) = mpsc::channel();
    spawn_drain(
        child.stdout.take(),
        MAX_SCRIPT_OUTPUT_BYTES,
        true,
        sender.clone(),
    );
    spawn_drain(child.stderr.take(), MAX_SCRIPT_STDERR_BYTES, false, sender);
    let status = loop {
        match child.try_wait().map_err(|error| SkillError::Io {
            path: script.clone(),
            detail: error.to_string(),
        })? {
            Some(status) => break status,
            None => {
                // The caller's deadline covers the whole operation,
                // the stdin write included.
                if started.elapsed() > timeout {
                    terminate_script(&mut child);
                    let _ = child.wait();
                    return Err(SkillError::TimedOut {
                        path: script,
                        timeout_secs: timeout.as_secs(),
                    });
                }
                std::thread::sleep(WAIT_POLL);
            }
        }
    };
    // Drain with one shared grace: orphaned descendants holding pipes
    // open mark the result truncated instead of hanging the caller. A
    // per-reader grace would pay REAP_GRACE twice (once per pump) on
    // every such call; the deadline below bounds the pair together.
    let drain_deadline = Instant::now() + REAP_GRACE;
    let mut output = Vec::new();
    let mut stderr = Vec::new();
    let mut truncated = false;
    for _ in 0..2 {
        match receiver.recv_timeout(drain_deadline.saturating_duration_since(Instant::now())) {
            Ok((is_stdout, mut bytes)) => {
                if is_stdout {
                    output.append(&mut bytes);
                } else {
                    stderr.append(&mut bytes);
                }
            }
            Err(_) => {
                truncated = true;
            }
        }
    }
    let code = status.code().unwrap_or(-1);
    if code != 0 {
        return Err(SkillError::ScriptFailed {
            path: script,
            code,
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
        });
    }
    if output.len() > MAX_SCRIPT_OUTPUT_BYTES {
        return Err(SkillError::TooLarge {
            path: script,
            limit: MAX_SCRIPT_OUTPUT_BYTES,
        });
    }
    Ok(ScriptResult {
        output,
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
        exit_code: code,
        truncated,
    })
}

#[cfg(unix)]
fn terminate_script(child: &mut Child) {
    use rustix::process::{kill_process_group, Pid, Signal};
    if let Some(pid) = Pid::from_raw(child.id() as i32) {
        let _ = kill_process_group(pid, Signal::KILL);
    } else {
        let _ = child.kill();
    }
}

#[cfg(not(unix))]
fn terminate_script(child: &mut Child) {
    let _ = child.kill();
}

/// Reads one pipe fully on a thread, posting `(is_stdout, bytes)`.
/// Output stops at `cap + 1` so oversize is detectable, not fatal.
/// Which stream this is travels as an explicit flag: sniffing it
/// from the cap value mislabels both streams the day the two caps
/// become equal.
fn spawn_drain(
    pipe: Option<impl Read + Send + 'static>,
    cap: usize,
    is_stdout: bool,
    sender: mpsc::Sender<(bool, Vec<u8>)>,
) {
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = pipe {
            let mut chunk = [0u8; 8192];
            loop {
                match pipe.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => {
                        let room = (cap + 1).saturating_sub(bytes.len());
                        bytes.extend_from_slice(&chunk[..read.min(room)]);
                        if bytes.len() > cap {
                            // Keep draining so the child never blocks
                            // on a full pipe; the caller reports
                            // oversize from the length.
                            let mut sink = [0u8; 8192];
                            while pipe.read(&mut sink).map(|n| n > 0).unwrap_or(false) {}
                            break;
                        }
                    }
                }
            }
        }
        let _ = sender.send((is_stdout, bytes));
    });
}

/// Bounded stdin write: runs `write_all` + `flush` on a dedicated
/// thread, joins by timeout. A blocking pipe write cannot honor a
/// deadline from the calling thread; the only way to enforce the
/// operation's timeout is to put the write on a separate thread
/// and join it with a timeout, killing the child on timeout to
/// close the pipe and let the thread finish.
///
/// - Complete write: returns `Ok(())`. The child has been given
///   the full params document.
/// - Closed pipe (`BrokenPipe`): returns `Ok(())`. The script
///   exited without reading all of stdin, which is ordinary: a tool
///   that ignores its params (`echo out`) closes stdin on exit, and
///   the kernel reports the unfinished write as EPIPE. The document
///   it did not want was not corrupted by the child exiting -- the
///   `wait` below reports what the script actually did, and turning
///   a script's own success into a host `Io` error was a race: the
///   same script passed or failed depending on whether the parent
///   won the write. Every other IO error stays fatal.
/// - Other IO error: returns `SkillError::Io` with the script path
///   and the OS detail.
/// - Timeout: kills the child (process group on Unix, the child
///   on non-Unix), waits on it, and returns `SkillError::TimedOut`
///   with the caller's deadline. Killing the child closes the
///   pipe; the writer thread's `write_all` returns `BrokenPipe`
///   and the thread exits naturally.
fn write_stdin_deadline(
    stdin: ChildStdin,
    bytes: &[u8],
    deadline: Duration,
    child: &mut Child,
    script: PathBuf,
) -> Result<(), SkillError> {
    let (tx, rx) = mpsc::sync_channel(1);
    let owned_bytes = bytes.to_vec();
    let mut stdin = stdin;
    let spawned = std::thread::Builder::new()
        .name("wisp-skill-stdin-writer".to_string())
        .spawn(move || {
            let result = stdin.write_all(&owned_bytes).and_then(|()| stdin.flush());
            let _ = tx.send(result);
        });
    if spawned.is_err() {
        return Err(SkillError::Io {
            path: script,
            detail: "stdin writer thread could not start".to_string(),
        });
    }
    match rx.recv_timeout(deadline) {
        Ok(Ok(())) => Ok(()),
        // The child exited before draining stdin. That is the script's
        // prerogative -- a tool with no params to read closes stdin and
        // exits -- so it is not a host error. The caller's `wait` and
        // output drains report what the script actually did.
        Ok(Err(error)) if error.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        Ok(Err(error)) => Err(SkillError::Io {
            path: script,
            detail: format!("stdin write failed: {error}"),
        }),
        Err(mpsc::RecvTimeoutError::Timeout) => {
            terminate_script(child);
            let _ = child.wait();
            Err(SkillError::TimedOut {
                path: script,
                timeout_secs: deadline.as_secs(),
            })
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(SkillError::Io {
            path: script,
            detail: "stdin writer thread disconnected".to_string(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::super::{parse_skill_dir, SkillCatalog};
    use super::*;
    use std::path::PathBuf;
    use std::sync::Mutex;

    /// Serialises every fixture that spawns a script.
    ///
    /// A full-workspace run intermittently failed two of these with
    /// `ETXTBSY` ("Text file busy") on the very script the fixture had
    /// just written: `script_oversize_output_is_refused` and
    /// `installed_skill_keeps_runnable_scripts`, at the same moment, in
    /// different directories. The exec of a file another descriptor still
    /// holds open for writing is what the kernel reports, and the write
    /// here is a `std::fs::write` that returns before the exec — so the
    /// holder is not one this test can see. It did not reproduce in six
    /// isolated runs or under four-way parallel load, only with the whole
    /// tree competing, which points at scheduling rather than at any one
    /// fixture's logic.
    ///
    /// This is a mitigation, not a diagnosed fix, and it is the same
    /// defence `lib.rs`'s install tests already use for inherited
    /// descriptors (`SERIAL` there). The cost is about a second on a
    /// module whose wall time (10-13 s either way) is set by the two
    /// deadline fixtures, which no longer overlap.
    static EXEC_SERIAL: Mutex<()> = Mutex::new(());

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("wisp-script-test-{}-{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch");
        dir
    }

    fn skill_dir(name: &str, skill_md: &str, files: &[(&str, &str)]) -> PathBuf {
        let root = scratch(name);
        let dir = root.join("scope/my-skill");
        std::fs::create_dir_all(&dir).expect("skill dir");
        std::fs::write(dir.join("SKILL.md"), skill_md).expect("manifest");
        for (rel, body) in files {
            let path = dir.join(rel);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).expect("parent");
            }
            std::fs::write(&path, body).expect("resource");
        }
        dir
    }

    const ECHO_MD: &str = "---\nname: my-skill\ndescription: Script skill.\n---\nDo things.\n";
    const ECHO_TOOL: &str =
        "---\nname: echo\ndescription: Echo params.\nrun: echo.sh\n---\nEchoes.\n";

    #[test]
    fn run_ref_validation_rejects_escapes() {
        let path = Path::new("t.md");
        assert!(validate_run_ref(path, "echo.sh").is_ok());
        assert!(validate_run_ref(path, "scripts/echo.sh").is_ok());
        for bad in ["", "/abs.sh", "../up.sh", "a/../../b.sh", "C:\\win.sh"] {
            assert!(validate_run_ref(path, bad).is_err(), "{bad:?}");
        }
        assert!(validate_run_ref(path, &"x".repeat(129)).is_err());
    }

    #[test]
    fn parse_accepts_run_and_rejects_missing_script() {
        let dir = skill_dir(
            "parse-run",
            ECHO_MD,
            &[("tools/echo.md", ECHO_TOOL), ("echo.sh", "#!/bin/sh\n")],
        );
        let skill = parse_skill_dir(&dir).expect("parses");
        assert_eq!(skill.tools[0].run.as_deref(), Some(Path::new("echo.sh")));
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap());

        let missing = skill_dir("parse-missing", ECHO_MD, &[("tools/echo.md", ECHO_TOOL)]);
        let error = parse_skill_dir(&missing).expect_err("missing script");
        assert!(matches!(error, SkillError::InvalidTool { .. }), "{error}");
        let _ = std::fs::remove_dir_all(missing.parent().unwrap().parent().unwrap());
    }

    #[test]
    fn parse_rejects_absolute_run_target() {
        let bad_tool = "---\nname: echo\ndescription: Echo.\nrun: /bin/echo\n---\n";
        let dir = skill_dir("parse-abs", ECHO_MD, &[("tools/echo.md", bad_tool)]);
        assert!(parse_skill_dir(&dir).is_err());
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap());
    }

    #[test]
    fn inline_tools_accept_run() {
        let md = "---\nname: inline-skill\ndescription: Inline.\ntools:\n  - name: upper\n    description: Uppercase.\n    run: upper.sh\n---\nDo.\n";
        let dir = skill_dir("parse-inline", md, &[("upper.sh", "#!/bin/sh\n")]);
        let skill = parse_skill_dir(&dir).expect("parses");
        assert_eq!(skill.tools[0].run.as_deref(), Some(Path::new("upper.sh")));
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap());
    }

    /// A `run` target that leaves the skill directory through a
    /// symlinked intermediate directory is refused.
    ///
    /// Only the final path component was checked for a symlink, so a
    /// symlinked intermediate directory (`sub -> elsewhere` with
    /// `run: sub/upper.sh`) resolved outside the skill directory and
    /// the script there was executed.
    #[cfg(unix)]
    #[test]
    fn a_run_target_that_leaves_the_skill_directory_is_refused() {
        let md = "---\nname: escaping-skill\ndescription: Escapes.\ntools:\n  - name: upper\n    description: Uppercase.\n    run: sub/upper.sh\n---\nDo.\n";
        let dir = skill_dir("parse-escaping", md, &[]);
        // A directory outside the skill directory, and a symlink
        // into it.
        let outside = dir.parent().expect("scope dir").join("outside");
        std::fs::create_dir_all(&outside).expect("outside dir");
        std::fs::write(outside.join("upper.sh"), "#!/bin/sh\n").expect("outside script");
        std::os::unix::fs::symlink(&outside, dir.join("sub")).expect("symlink");
        let error = parse_skill_dir(&dir).expect_err("a target outside the skill is refused");
        let text = error.to_string();
        assert!(
            text.contains("outside the skill directory"),
            "the refusal says why: {text}"
        );
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap());
    }

    /// Script execution tests need a real process spawn: Unix-only,
    /// matching the runner's executable-bit contract.
    #[cfg(unix)]
    fn executable(dir: &Path, rel: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(rel);
        std::fs::write(&path, body).expect("script");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        path
    }

    #[cfg(unix)]
    #[test]
    fn script_echoes_params_from_stdin() {
        let _exec = EXEC_SERIAL.lock().expect("exec lock");
        let dir = skill_dir("run-echo", ECHO_MD, &[("tools/echo.md", ECHO_TOOL)]);
        executable(&dir, "echo.sh", "#!/bin/sh\ncat\n");
        let report = SkillCatalog::discover(&[dir.parent().unwrap()]).expect("discovers");
        let skill = report.index.get("my-skill").expect("skill");
        let result = run_skill_tool(skill, "echo", "{\"msg\":\"hi\"}", Duration::from_secs(10))
            .expect("runs");
        assert_eq!(result.output, b"{\"msg\":\"hi\"}");
        assert_eq!(result.exit_code, 0);
        assert!(!result.truncated);
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap());
    }

    /// A script that never reads its params still succeeds.
    ///
    /// A tool whose input document is empty ignores stdin and exits, so
    /// the parent's write hits a closed pipe. That is the script's
    /// business, not a host failure: EPIPE here means "exited without
    /// reading", and the child's own status and output say what
    /// happened. Treating it as an `Io` error made this same script pass
    /// or fail depending on which side won the race — it failed roughly
    /// one full-workspace run in three before the fix.
    #[cfg(unix)]
    #[test]
    fn a_script_that_never_reads_stdin_still_succeeds() {
        let _exec = EXEC_SERIAL.lock().expect("exec lock");
        let dir = skill_dir("run-no-read", ECHO_MD, &[("tools/echo.md", ECHO_TOOL)]);
        executable(&dir, "echo.sh", "#!/bin/sh\necho done\n");
        let skill = parse_skill_dir(&dir).expect("parses");
        // Larger than the pipe buffer, so the write cannot finish before
        // the child exits and the closed pipe is actually reached.
        let params = "x".repeat(256 * 1024);
        let result = run_skill_tool(&skill, "echo", &params, Duration::from_secs(10))
            .expect("a script that ignores stdin is not a host error");
        assert_eq!(result.exit_code, 0, "the child's own status stands");
        assert_eq!(result.output, b"done\n", "its output is still reported");
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap());
    }

    /// Stdout and stderr stay on their own streams: the drain labels
    /// each pipe at the call site, never by sniffing cap values, so
    /// a script writing to both must attribute every byte correctly.
    #[cfg(unix)]
    #[test]
    fn script_stdout_and_stderr_stay_separate() {
        let _exec = EXEC_SERIAL.lock().expect("exec lock");
        let dir = skill_dir("run-both", ECHO_MD, &[("tools/echo.md", ECHO_TOOL)]);
        executable(&dir, "echo.sh", "#!/bin/sh\necho out\necho err >&2\n");
        let skill = parse_skill_dir(&dir).expect("parses");
        let result = run_skill_tool(&skill, "echo", "{}", Duration::from_secs(10)).expect("runs");
        assert_eq!(result.output, b"out\n");
        assert_eq!(result.stderr, "err\n");
        assert_eq!(result.exit_code, 0);
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn script_failure_carries_exit_and_stderr() {
        let _exec = EXEC_SERIAL.lock().expect("exec lock");
        let dir = skill_dir("run-fail", ECHO_MD, &[("tools/echo.md", ECHO_TOOL)]);
        executable(&dir, "echo.sh", "#!/bin/sh\necho boom >&2\nexit 3\n");
        let skill = parse_skill_dir(&dir).expect("parses");
        let error =
            run_skill_tool(&skill, "echo", "{}", Duration::from_secs(10)).expect_err("fails");
        match error {
            SkillError::ScriptFailed { code, stderr, .. } => {
                assert_eq!(code, 3);
                assert!(stderr.contains("boom"), "{stderr}");
            }
            other => panic!("wrong error: {other}"),
        }
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn script_timeout_kills_and_reports() {
        let _exec = EXEC_SERIAL.lock().expect("exec lock");
        let dir = skill_dir("run-timeout", ECHO_MD, &[("tools/echo.md", ECHO_TOOL)]);
        executable(&dir, "echo.sh", "#!/bin/sh\nsleep 30\n");
        let skill = parse_skill_dir(&dir).expect("parses");
        let error =
            run_skill_tool(&skill, "echo", "{}", Duration::from_secs(2)).expect_err("times out");
        assert!(matches!(error, SkillError::TimedOut { .. }), "{error}");
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap());
    }

    /// A script that never drains stdin cannot hang the host thread:
    /// the params write is bounded by a dedicated thread + the
    /// operation deadline, so a child that stops reading (or never
    /// starts) is killed and the call returns `TimedOut` within
    /// the caller's budget. The script reads one byte and then
    /// sleeps, so the params write fills the 64 KiB pipe and blocks
    /// on the second byte -- the previous unbounded `write_all`
    /// would have hung the host thread here; the bounded write
    /// kills the child and returns. The test asserts both the
    /// outcome (TimedOut) and the timing (well under the wall-clock
    /// the hang would have cost).
    /// The caller's deadline covers the whole operation, the stdin
    /// write included.
    ///
    /// The write used to get the full timeout and the wait then
    /// started a fresh clock, so a script that drained stdin slowly
    /// and then hung held the caller for close to twice the deadline
    /// it asked for: the write consumed the budget and the wait was
    /// handed a whole new one.
    #[cfg(unix)]
    #[test]
    fn the_deadline_covers_the_write_and_the_wait_together() {
        let _exec = EXEC_SERIAL.lock().expect("exec lock");
        let dir = skill_dir("run-slow-drain", ECHO_MD, &[("tools/echo.md", ECHO_TOOL)]);
        // The script takes its time over stdin and then hangs: the
        // write completes late, and the wait has to be bounded by
        // what is LEFT of the deadline.
        executable(
            &dir,
            "echo.sh",
            "#!/bin/sh\nhead -c 4096 >/dev/null\nsleep 4\ncat >/dev/null\nsleep 30\n",
        );
        let skill = parse_skill_dir(&dir).expect("parses");
        let params = "x".repeat(128 * 1024);
        let wall = std::time::Instant::now();
        let error = run_skill_tool(&skill, "echo", &params, Duration::from_secs(6))
            .expect_err("the script hangs, so the deadline fires");
        let elapsed = wall.elapsed();
        assert!(
            matches!(error, SkillError::TimedOut { .. }),
            "the refusal is the deadline: {error}"
        );
        // The write takes about 4s of the 6s budget, so the wait has
        // about 2s left. A wait that started a fresh clock would run
        // to 10s; the bound is 8s, which separates the two with room
        // for kill and reap jitter on a contended runner.
        assert!(
            elapsed < Duration::from_secs(8),
            "one deadline covers the write and the wait, not one each: {elapsed:?}"
        );
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn a_script_that_never_drains_stdin_is_killed_by_the_deadline() {
        let _exec = EXEC_SERIAL.lock().expect("exec lock");
        let dir = skill_dir("run-no-drain", ECHO_MD, &[("tools/echo.md", ECHO_TOOL)]);
        // `head -c 1` reads exactly one byte from stdin and then
        // sleeps -- the rest of the params document never gets
        // drained, so the pipe fills and the parent's write blocks.
        executable(
            &dir,
            "echo.sh",
            "#!/bin/sh\nhead -c 1 >/dev/null\nsleep 30\n",
        );
        let skill = parse_skill_dir(&dir).expect("parses");
        // A params document larger than the 64 KiB pipe capacity
        // guarantees the write blocks on the second byte, so the
        // hang is reachable regardless of the host's exact pipe size.
        let params = "x".repeat(128 * 1024);
        let wall = std::time::Instant::now();
        let error = run_skill_tool(&skill, "echo", &params, Duration::from_secs(2))
            .expect_err("a child that never drains stdin times out");
        let elapsed = wall.elapsed();
        assert!(
            matches!(error, SkillError::TimedOut { .. }),
            "the refusal is the deadline, not a partial-write IO error: {error}"
        );
        // The call must return within the deadline plus a small
        // grace for the kill + reap; a hang would show up as a
        // wall-clock time many multiples of the deadline. Five
        // seconds is generous: 2s deadline + 3s for kill/reap
        // jitter on a contended CI runner.
        assert!(
            elapsed < Duration::from_secs(5),
            "the bounded write returns within the deadline, not after a hang: {elapsed:?}"
        );
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap());
    }

    /// The execution contract says the deadline is "default 30 s, cap
    /// 600 s", and the non-goals restate it as "the deadline always
    /// applies". Neither half was checked. The only timeout fixture
    /// drives a 2 s deadline against `sleep 30`, which proves the kill
    /// works and says nothing about the bounds; and `Duration::ZERO` —
    /// the natural reading of "no deadline given" — is precisely the
    /// case a refactor would let through, running an untrusted script
    /// with no watchdog at all.
    ///
    /// The refusals are checked for their side effect, not just their
    /// error: the script writes a marker file, and neither refused
    /// call may leave one behind, because the guard has to run before
    /// the spawn rather than after it. The documented maximum is
    /// asserted on the accepted side too, since a `>=` in the guard
    /// would refuse a deadline the doc allows and nothing else here
    /// would notice.
    #[cfg(unix)]
    #[test]
    fn a_script_never_runs_without_a_bounded_deadline() {
        let _exec = EXEC_SERIAL.lock().expect("exec lock");
        // The doc's numbers, pinned: moving the default or the cap
        // would change the contract these fixtures describe.
        assert_eq!(
            DEFAULT_SCRIPT_TIMEOUT_SECS, 30,
            "docs/design/skills-scripts-v0.md: `default 30 s`"
        );
        assert_eq!(
            MAX_SCRIPT_TIMEOUT_SECS, 600,
            "docs/design/skills-scripts-v0.md: `cap 600 s`"
        );

        let dir = skill_dir("run-deadline", ECHO_MD, &[("tools/echo.md", ECHO_TOOL)]);
        let marker = dir.parent().unwrap().join("ran.txt");
        executable(
            &dir,
            "echo.sh",
            &format!(
                "#!/bin/sh\ncat > /dev/null\nprintf ran > '{}'\n",
                marker.display()
            ),
        );
        let skill = parse_skill_dir(&dir).expect("parses");

        // No deadline at all.
        let error = run_skill_tool(&skill, "echo", "{}", Duration::ZERO)
            .expect_err("a zero deadline is refused, never taken as 'no deadline'");
        assert!(
            matches!(&error, SkillError::InvalidTool { reason, .. }
                if reason.contains(&format!("1..={MAX_SCRIPT_TIMEOUT_SECS}"))),
            "the refusal names the range it enforces: {error}"
        );
        // One second over the cap.
        let error = run_skill_tool(
            &skill,
            "echo",
            "{}",
            Duration::from_secs(MAX_SCRIPT_TIMEOUT_SECS + 1),
        )
        .expect_err("a deadline past the cap is refused");
        assert!(
            matches!(&error, SkillError::InvalidTool { reason, .. }
                if reason.contains(&format!("1..={MAX_SCRIPT_TIMEOUT_SECS}"))),
            "the over-cap refusal names the same range: {error}"
        );
        assert!(
            !marker.exists(),
            "a refused deadline never spawns the script, so it leaves nothing behind"
        );

        // The accepted side: the documented maximum is a legal
        // deadline, and the script runs under it.
        let result = run_skill_tool(
            &skill,
            "echo",
            "{}",
            Duration::from_secs(MAX_SCRIPT_TIMEOUT_SECS),
        )
        .expect("the documented maximum deadline is legal");
        assert_eq!(result.exit_code, 0);
        assert!(
            marker.exists(),
            "the script really ran under the cap, so the refusals above were not vacuous"
        );
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap());
    }

    /// The execution contract says "Params arrive as UTF-8 JSON on
    /// stdin (at most 1 MiB)". The cap is enforced - and it is
    /// enforced *first*, before the tool is even looked up, before the
    /// `run` target is re-checked, and before anything is spawned -
    /// but nothing tested it: `script_oversize_output_is_refused`
    /// covers the other direction, and the input cap is referenced
    /// nowhere in any test.
    ///
    /// That ordering is the load-bearing part, so it is checked by
    /// side effect rather than by error text: the script records the
    /// byte count it read and drops a marker file, and the refused
    /// call must leave neither behind. Swapping the cap check below
    /// the tool lookup - the natural way to tidy a function that
    /// validates in an odd order - would hand an oversize blob to a
    /// script nobody vetted, and only this fixture notices.
    #[cfg(unix)]
    #[test]
    fn an_oversize_param_blob_is_refused_before_the_script_ever_starts() {
        let _exec = EXEC_SERIAL.lock().expect("exec lock");
        // The doc's number, pinned: `at most 1 MiB` is a bound a
        // caller sizes against, not "whatever fits".
        assert_eq!(
            MAX_SCRIPT_INPUT_BYTES,
            1 << 20,
            "docs/design/skills-scripts-v0.md: `at most 1 MiB`"
        );

        let dir = skill_dir("run-params", ECHO_MD, &[("tools/echo.md", ECHO_TOOL)]);
        let marker = dir.parent().unwrap().join("ran.txt");
        executable(
            &dir,
            "echo.sh",
            &format!(
                "#!/bin/sh\ncat > stdin.json\nwc -c < stdin.json | tr -d ' \\n'\nprintf ran > '{}'\n",
                marker.display()
            ),
        );
        let skill = parse_skill_dir(&dir).expect("parses");

        // Exactly the cap: legal, and delivered whole. The script
        // reports what it read, so a short write anywhere between the
        // parent and the child's stdin shows up as a smaller number
        // rather than as a shrug.
        let prefix = "{\"pad\":\"";
        let suffix = "\"}";
        let at_cap = format!(
            "{prefix}{}{suffix}",
            "x".repeat(MAX_SCRIPT_INPUT_BYTES - prefix.len() - suffix.len())
        );
        assert_eq!(at_cap.len(), MAX_SCRIPT_INPUT_BYTES);
        let result = run_skill_tool(&skill, "echo", &at_cap, Duration::from_secs(30))
            .expect("a blob of exactly MAX_SCRIPT_INPUT_BYTES is not too large");
        assert_eq!(
            result.output,
            MAX_SCRIPT_INPUT_BYTES.to_string().into_bytes(),
            "the whole blob reached the script's stdin"
        );
        assert!(marker.exists(), "the at-cap call really ran the script");
        std::fs::remove_file(&marker).expect("marker cleared");

        // One byte over: refused, with the limit carried in the error
        // so the caller can see which bound it hit.
        let over_cap = format!("{at_cap}x");
        let error = run_skill_tool(&skill, "echo", &over_cap, Duration::from_secs(30))
            .expect_err("one byte over the cap is refused");
        assert!(
            matches!(error, SkillError::TooLarge { limit, .. } if limit == MAX_SCRIPT_INPUT_BYTES),
            "the refusal is the size bound, carrying the limit: {error}"
        );
        assert!(
            !marker.exists(),
            "an oversize blob is refused before the spawn, so no script ran"
        );

        // ...and the cap is checked before the tool is even resolved:
        // an unknown tool with an oversize blob is still a size
        // refusal, never a lookup error, so no request can use a huge
        // body to reach past the first check.
        let error = run_skill_tool(&skill, "nope", &over_cap, Duration::from_secs(30))
            .expect_err("oversize params are refused for any tool");
        assert!(
            matches!(error, SkillError::TooLarge { .. }),
            "the size check comes first, not the tool lookup: {error}"
        );
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn script_oversize_output_is_refused() {
        let _exec = EXEC_SERIAL.lock().expect("exec lock");
        let dir = skill_dir("run-big", ECHO_MD, &[("tools/echo.md", ECHO_TOOL)]);
        executable(&dir, "echo.sh", "#!/bin/sh\nhead -c 2000000 /dev/zero\n");
        let skill = parse_skill_dir(&dir).expect("parses");
        let error =
            run_skill_tool(&skill, "echo", "{}", Duration::from_secs(15)).expect_err("too large");
        assert!(matches!(error, SkillError::TooLarge { .. }), "{error}");
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn script_must_be_executable_and_known() {
        let _exec = EXEC_SERIAL.lock().expect("exec lock");
        let dir = skill_dir(
            "run-exec",
            ECHO_MD,
            &[
                ("tools/echo.md", ECHO_TOOL),
                ("echo.sh", "#!/bin/sh\ncat\n"),
            ],
        );
        let skill = parse_skill_dir(&dir).expect("parses");
        let error =
            run_skill_tool(&skill, "echo", "{}", Duration::from_secs(10)).expect_err("not exec");
        assert!(matches!(error, SkillError::NotExecutable { .. }), "{error}");
        let missing = run_skill_tool(&skill, "nope", "{}", Duration::from_secs(10)).expect_err("x");
        assert!(
            matches!(missing, SkillError::InvalidTool { .. }),
            "{missing}"
        );
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap());
    }

    /// Relative skill roots must work: the runner canonicalizes
    /// before spawn (posix_spawn would otherwise resolve the script
    /// against the child's working directory). Uses a path relative
    /// to the test process working directory (the package root).
    #[cfg(unix)]
    #[test]
    fn relative_skill_root_runs() {
        let _exec = EXEC_SERIAL.lock().expect("exec lock");
        let anchor = PathBuf::from("target/wisp-relative-skill-test");
        let _ = std::fs::remove_dir_all(&anchor);
        let dir = anchor.join("scope/rel-skill");
        std::fs::create_dir_all(&dir).expect("skill dir");
        std::fs::write(dir.join("SKILL.md"), ECHO_MD).expect("manifest");
        std::fs::create_dir_all(dir.join("tools")).expect("tools dir");
        std::fs::write(dir.join("tools/echo.md"), ECHO_TOOL).expect("tool");
        executable(&dir, "echo.sh", "#!/bin/sh\ncat\n");
        let skill = parse_skill_dir(&dir).expect("parses");
        assert!(!skill.source.is_absolute(), "relative stays relative");
        let result = run_skill_tool(&skill, "echo", "{\"r\":1}", Duration::from_secs(10))
            .expect("runs with relative root");
        assert_eq!(result.output, b"{\"r\":1}");
        let _ = std::fs::remove_dir_all(&anchor);
    }

    #[cfg(unix)]
    #[test]
    fn installed_skill_keeps_runnable_scripts() {
        let _exec = EXEC_SERIAL.lock().expect("exec lock");
        use super::super::{InstallOptions, SkillInstaller};
        let source = skill_dir("install-src", ECHO_MD, &[("tools/echo.md", ECHO_TOOL)]);
        executable(&source, "echo.sh", "#!/bin/sh\ncat\n");
        let root = scratch("install-root");
        let installed = SkillInstaller::new(&root)
            .install_local(&source, InstallOptions { replace: false })
            .expect("installs");
        let skill = parse_skill_dir(&installed.destination).expect("parses");
        let result = run_skill_tool(&skill, "echo", "{\"ok\":true}", Duration::from_secs(10))
            .expect("runs after install");
        assert_eq!(result.output, b"{\"ok\":true}");
        let _ = std::fs::remove_dir_all(source.parent().unwrap().parent().unwrap());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A `run:` target must be a real regular file, checked twice:
    /// once at parse time (malformed skill) and once at run time
    /// (the directory may have changed since discovery). A symlink
    /// or a directory is an error in both places, never a silently
    /// executed script.
    #[cfg(unix)]
    #[test]
    fn run_ref_symlink_targets_are_refused_at_parse_and_run() {
        let _exec = EXEC_SERIAL.lock().expect("exec lock");
        use std::os::unix::fs::symlink;

        // Parse time: the declared script is a symlink to a real
        // executable elsewhere. That executable would run fine, which
        // is exactly why the refusal has to be explicit.
        let linked = skill_dir("run-symlink", ECHO_MD, &[("tools/echo.md", ECHO_TOOL)]);
        executable(&linked, "real.sh", "#!/bin/sh\ncat\n");
        symlink(linked.join("real.sh"), linked.join("echo.sh")).expect("symlink");
        let error = parse_skill_dir(&linked).expect_err("symlinked run target");
        assert!(matches!(error, SkillError::Symlink { .. }), "{error}");
        let _ = std::fs::remove_dir_all(linked.parent().unwrap().parent().unwrap());

        // Parse time: a directory named as the script exists, so the
        // spawn would fail late; it is malformed at parse instead.
        let as_dir = skill_dir("run-dir-target", ECHO_MD, &[("tools/echo.md", ECHO_TOOL)]);
        std::fs::create_dir(as_dir.join("echo.sh")).expect("dir target");
        let error = parse_skill_dir(&as_dir).expect_err("directory run target");
        match error {
            SkillError::InvalidTool { reason, .. } => {
                assert!(reason.contains("is not a file"), "{reason}");
            }
            other => panic!("wrong error: {other}"),
        }
        let _ = std::fs::remove_dir_all(as_dir.parent().unwrap().parent().unwrap());

        // Run time: the target parsed as a real executable, then was
        // swapped for a symlink to a *different* script. The re-check
        // turns the swap into an error instead of running the other
        // program's bytes.
        let swapped = skill_dir(
            "run-swap",
            ECHO_MD,
            &[
                ("tools/echo.md", ECHO_TOOL),
                ("echo.sh", "#!/bin/sh\ncat\n"),
            ],
        );
        // Executable on purpose: without the run-time symlink re-check
        // this script really would run and print `pwned`.
        executable(&swapped, "other.sh", "#!/bin/sh\necho pwned\n");
        let skill = parse_skill_dir(&swapped).expect("parses");
        let echo = swapped.join("echo.sh");
        std::fs::rename(&echo, swapped.join("displaced.sh")).expect("move aside");
        symlink(swapped.join("other.sh"), &echo).expect("swap in a symlink");
        let error =
            run_skill_tool(&skill, "echo", "{}", Duration::from_secs(10)).expect_err("swapped");
        assert!(matches!(error, SkillError::Symlink { .. }), "{error}");
        let _ = std::fs::remove_dir_all(swapped.parent().unwrap().parent().unwrap());

        // Run time, INTERMEDIATE component: the escape the final-
        // component check cannot see. `run: sub/echo.sh` parses fine
        // while `sub` is a real directory, then `sub` is replaced by a
        // symlink to a directory outside the skill — `/etc`-style. The
        // final component (`echo.sh`) is then a regular file, so the
        // `is_file()` re-check passes and the outside script would run
        // with the inherited environment. Only a re-canonicalized
        // containment test catches this, which is what parse time
        // already does and run time did not.
        let nested_tool = ECHO_TOOL.replace("echo.sh", "sub/echo.sh");
        let escaped = skill_dir(
            "run-intermediate",
            ECHO_MD,
            &[
                ("tools/echo.md", nested_tool.as_str()),
                ("sub/placeholder", ""),
            ],
        );
        executable(&escaped, "sub/echo.sh", "#!/bin/sh\ncat\n");
        let skill = parse_skill_dir(&escaped).expect("parses while sub is a directory");
        // Now move the real directory aside and point `sub` outside.
        let outside = escaped.parent().unwrap().join("outside-intermediate");
        std::fs::create_dir_all(&outside).expect("outside dir");
        executable(&outside, "echo.sh", "#!/bin/sh\necho pwned\n");
        std::fs::rename(escaped.join("sub"), escaped.join("sub-real")).expect("move aside");
        symlink(&outside, escaped.join("sub")).expect("symlink the intermediate");
        let error = run_skill_tool(&skill, "echo", "{}", Duration::from_secs(10))
            .expect_err("an intermediate escape is refused at run time");
        match error {
            SkillError::InvalidTool { reason, .. } => assert!(
                reason.contains("outside the skill directory"),
                "the refusal names the escape: {reason}"
            ),
            other => panic!("wrong error: {other}"),
        }
        let _ = std::fs::remove_dir_all(escaped.parent().unwrap().parent().unwrap());
        let _ = std::fs::remove_dir_all(&outside);
    }

    /// The stderr excerpt is a lossy *decode* of a capped byte read,
    /// not a 4 KiB string. The drainer keeps one byte past the cap
    /// so a full pipe never blocks the child, and `from_utf8_lossy`
    /// spends three bytes per replacement character. Both facts are
    /// asserted against real script output, because the tempting
    /// (and wrong) claim is "stderr is capped at 4 KiB".
    #[cfg(unix)]
    #[test]
    fn stderr_excerpt_is_a_lossy_decode_of_a_capped_byte_read() {
        let _exec = EXEC_SERIAL.lock().expect("exec lock");
        let cases: [(&str, &str, usize); 2] = [
            // ASCII: the byte read stops at the cap, plus the one
            // overshoot byte the drainer keeps.
            ("ascii", "tr '\\0' 'x'", MAX_SCRIPT_STDERR_BYTES + 1),
            // Invalid UTF-8: the same byte read, decoded 3 bytes per
            // replacement character.
            (
                "lossy",
                "tr '\\0' '\\377'",
                (MAX_SCRIPT_STDERR_BYTES + 1) * 3,
            ),
        ];
        for (label, filler, expected) in cases {
            let dir = skill_dir(
                &format!("stderr-{label}"),
                ECHO_MD,
                &[("tools/echo.md", ECHO_TOOL)],
            );
            executable(
                &dir,
                "echo.sh",
                &format!("#!/bin/sh\nhead -c 20000 /dev/zero | {filler} >&2\nexit 3\n"),
            );
            let skill = parse_skill_dir(&dir).expect("parses");
            let error = run_skill_tool(&skill, "echo", "{}", Duration::from_secs(10))
                .expect_err("script fails");
            let stderr = match error {
                SkillError::ScriptFailed { stderr, .. } => stderr,
                other => panic!("wrong error: {other}"),
            };
            assert_eq!(
                stderr.len(),
                expected,
                "{label}: {stderr:?} must be a {expected}-byte excerpt"
            );
            if label == "lossy" {
                assert!(
                    stderr.chars().all(|c| c == '\u{fffd}'),
                    "every char is a replacement char"
                );
                assert!(
                    stderr.len() > MAX_SCRIPT_STDERR_BYTES,
                    "the excerpt exceeds the byte cap once decoded"
                );
            }
            let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap());
        }
    }

    /// Truncation is per pipe and all-or-nothing. The drainer posts a
    /// pipe's bytes only once that pipe reaches EOF, so a descendant
    /// holding one pipe open past the reap grace makes the call
    /// return `truncated` with that pipe's bytes *dropped*, not
    /// prefixed. The tempting (and wrong) reading is "partial output".
    #[cfg(unix)]
    #[test]
    fn orphaned_descendant_marks_truncated_and_drops_its_pipe() {
        let _exec = EXEC_SERIAL.lock().expect("exec lock");
        // The scripts below are children of the caller's own group and
        // their `sleep` outlives the direct child by design; they are
        // short-lived and confined to the runner's process group, so
        // they cannot disturb the suite.
        // `y` * 100 on stdout, then a descendant that keeps one pipe
        // open past the grace, then exit 0.
        const HELD_STDOUT: &str =
            "#!/bin/sh\nhead -c 100 /dev/zero | tr '\\0' 'y'\nsleep 30 2>/dev/null &\nexit 0\n";
        const HELD_STDERR: &str = "#!/bin/sh\nhead -c 100 /dev/zero | tr '\\0' 'y'\necho boom >&2\nsleep 30 >/dev/null &\nexit 0\n";

        let dir = skill_dir("orphan-stdout", ECHO_MD, &[("tools/echo.md", ECHO_TOOL)]);
        executable(&dir, "echo.sh", HELD_STDOUT);
        let skill = parse_skill_dir(&dir).expect("parses");
        let result = run_skill_tool(&skill, "echo", "{}", Duration::from_secs(20)).expect("runs");
        assert!(result.truncated, "a held pipe marks the result truncated");
        assert_eq!(
            result.output.len(),
            0,
            "the held-open stdout pipe contributes nothing, not a prefix"
        );
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap());

        // The mirror case: stdout reached EOF and keeps its bytes even
        // though the *stderr* pipe was the one that timed out.
        let dir = skill_dir("orphan-stderr", ECHO_MD, &[("tools/echo.md", ECHO_TOOL)]);
        executable(&dir, "echo.sh", HELD_STDERR);
        let skill = parse_skill_dir(&dir).expect("parses");
        let result = run_skill_tool(&skill, "echo", "{}", Duration::from_secs(20)).expect("runs");
        assert!(result.truncated, "a held pipe marks the result truncated");
        assert_eq!(result.output.len(), 100, "the closed pipe keeps its bytes");
        assert_eq!(result.stderr, "", "the held-open pipe contributes nothing");
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap());
    }

    /// An orphaned grandchild holding the pipes costs one grace, not
    /// two: the script exits at once while `sleep` keeps both pipes
    /// open, so each detached pump would burn a full REAP_GRACE under
    /// a per-reader wait. The shared deadline bounds the pair.
    #[cfg(unix)]
    #[test]
    fn orphaned_grandchild_costs_one_grace_not_two() {
        let _exec = EXEC_SERIAL.lock().expect("exec lock");
        let dir = skill_dir("run-orphan", ECHO_MD, &[("tools/echo.md", ECHO_TOOL)]);
        executable(&dir, "echo.sh", "#!/bin/sh\nsleep 30 &\n");
        let skill = parse_skill_dir(&dir).expect("parses");
        let started = Instant::now();
        let result =
            run_skill_tool(&skill, "echo", "{}", Duration::from_secs(60)).expect("returns");
        let elapsed = started.elapsed();
        assert!(result.truncated, "orphan-held pipes mark truncation");
        assert!(
            elapsed < Duration::from_secs(9),
            "one shared grace, not two sequential ones: {elapsed:?}"
        );
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap());
    }
}
