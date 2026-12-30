//! Opt-in Docker sandbox provider (v0).
//!
//! Contract: `docs/design/docker-sandbox-v0.md`. The provider is a
//! driver seam — one trait runs a `docker` argv — with a real driver
//! (`std::process::Command`) and a scripted driver for the offline
//! gates, so gate tests never need a Docker daemon. The default sandbox
//! level stays `off`; nothing here runs unless the level is `docker`.

use std::cell::RefCell;
#[cfg(test)]
use std::collections::VecDeque;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

/// The workdir inside the container where the project root is bound.
pub(crate) const CONTAINER_WORKDIR: &str = "/workspace";
/// The only PATH handed to a container child; no host env is forwarded.
pub(crate) const CHILD_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
/// Wall cap for container control commands (`create`, `start`,
/// `inspect`, `rm`). Shell exec calls use the session shell bounds.
pub(crate) const CONTROL_TIMEOUT: Duration = Duration::from_secs(30);
/// Output cap for container control commands.
pub(crate) const CONTROL_CAP: usize = 8 << 10;
/// Longest command excerpt carried in an `exec` lifecycle fact.
const COMMAND_EXCERPT: usize = 200;
/// Longest sampled detail carried on a lifecycle failure fact.
const DETAIL_EXCERPT: usize = 512;

static CONTAINER_SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// One finished driver invocation: exit code (`None` = timed out or
/// killed before the wait observed a code) and captured output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DockerRun {
    pub(crate) code: Option<i32>,
    pub(crate) stdout: Vec<u8>,
    pub(crate) stderr: Vec<u8>,
}

/// The Docker CLI seam. `argv[0]` is the program; the rest are its
/// arguments.
pub(crate) trait DockerDriver {
    fn run(
        &self,
        argv: &[String],
        timeout: Duration,
        cap: usize,
        stop: &mut dyn FnMut() -> bool,
    ) -> Result<DockerRun, String>;
}

/// Production driver: spawns the argv through the shared bounded shell
/// capture, so timeouts, output caps, and cancellation behave the same
/// way the host shell's do.
pub(crate) struct ProcessDockerDriver;

impl DockerDriver for ProcessDockerDriver {
    fn run(
        &self,
        argv: &[String],
        timeout: Duration,
        cap: usize,
        stop: &mut dyn FnMut() -> bool,
    ) -> Result<DockerRun, String> {
        let Some((program, rest)) = argv.split_first() else {
            return Err("sandbox docker: empty argv".to_string());
        };
        let mut spawn = std::process::Command::new(program);
        spawn.args(rest);
        let captured = crate::session::capture_shell(spawn, None, timeout, cap, stop)?;
        Ok(DockerRun {
            code: captured.status.and_then(|status| status.code()),
            stdout: captured.stdout,
            stderr: captured.stderr,
        })
    }
}

/// Scripted driver for the offline gates: records every argv and pops
/// one scripted reply per call (a default success when the queue is
/// empty).
#[cfg(test)]
pub(crate) struct ScriptedDockerDriver {
    calls: RefCell<Vec<Vec<String>>>,
    replies: RefCell<VecDeque<Result<DockerRun, String>>>,
}

#[cfg(test)]
impl ScriptedDockerDriver {
    pub(crate) fn new(replies: Vec<Result<DockerRun, String>>) -> Self {
        Self {
            calls: RefCell::new(Vec::new()),
            replies: RefCell::new(replies.into_iter().collect()),
        }
    }

    pub(crate) fn calls(&self) -> Vec<Vec<String>> {
        self.calls.borrow().clone()
    }
}

#[cfg(test)]
impl DockerDriver for ScriptedDockerDriver {
    fn run(
        &self,
        argv: &[String],
        _timeout: Duration,
        _cap: usize,
        stop: &mut dyn FnMut() -> bool,
    ) -> Result<DockerRun, String> {
        self.calls.borrow_mut().push(argv.to_vec());
        if stop() {
            return Err("cancelled".to_string());
        }
        match self.replies.borrow_mut().pop_front() {
            Some(reply) => reply,
            None => Ok(DockerRun {
                code: Some(0),
                stdout: Vec::new(),
                stderr: Vec::new(),
            }),
        }
    }
}

/// Shared handle to the per-session Docker sandbox state.
pub(crate) type DockerHandle = Rc<RefCell<DockerSandbox>>;

pub(crate) fn handle() -> DockerHandle {
    Rc::new(RefCell::new(DockerSandbox::new()))
}

pub(crate) fn create_argv(image: &str, container: &str, root: &Path) -> Vec<String> {
    vec![
        "docker".to_string(),
        "create".to_string(),
        "--name".to_string(),
        container.to_string(),
        "--network".to_string(),
        "none".to_string(),
        "--workdir".to_string(),
        CONTAINER_WORKDIR.to_string(),
        "--env".to_string(),
        "HOME=/tmp".to_string(),
        "--env".to_string(),
        format!("PATH={CHILD_PATH}"),
        "--volume".to_string(),
        format!("{}:{CONTAINER_WORKDIR}", root.display()),
        image.to_string(),
        "/bin/sh".to_string(),
        "-c".to_string(),
        "sleep infinity".to_string(),
    ]
}

pub(crate) fn start_argv(container: &str) -> Vec<String> {
    vec![
        "docker".to_string(),
        "start".to_string(),
        container.to_string(),
    ]
}

pub(crate) fn inspect_argv(container: &str) -> Vec<String> {
    vec![
        "docker".to_string(),
        "inspect".to_string(),
        "--format".to_string(),
        "{{.State.Running}}".to_string(),
        container.to_string(),
    ]
}

pub(crate) fn exec_argv(container: &str, command: &str) -> Vec<String> {
    vec![
        "docker".to_string(),
        "exec".to_string(),
        "--workdir".to_string(),
        CONTAINER_WORKDIR.to_string(),
        "--env".to_string(),
        "HOME=/tmp".to_string(),
        "--env".to_string(),
        format!("PATH={CHILD_PATH}"),
        container.to_string(),
        "/bin/sh".to_string(),
        "-c".to_string(),
        command.to_string(),
    ]
}

pub(crate) fn remove_argv(container: &str) -> Vec<String> {
    vec![
        "docker".to_string(),
        "rm".to_string(),
        "--force".to_string(),
        container.to_string(),
    ]
}

/// Per-session lifecycle: lazily creates one container, reuses it for
/// shell calls, records journal-ready lifecycle facts, and removes it
/// on stop.
pub(crate) struct DockerSandbox {
    driver: Rc<dyn DockerDriver>,
    image: Option<String>,
    container: Option<String>,
    events: Vec<String>,
}

impl std::fmt::Debug for DockerSandbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DockerSandbox")
            .field("image", &self.image)
            .field("container", &self.container)
            .field("events", &self.events.len())
            .finish()
    }
}

impl DockerSandbox {
    pub(crate) fn new() -> Self {
        Self {
            driver: Rc::new(ProcessDockerDriver),
            image: None,
            container: None,
            events: Vec::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_driver(driver: Rc<dyn DockerDriver>) -> Self {
        Self {
            driver,
            image: None,
            container: None,
            events: Vec::new(),
        }
    }

    pub(crate) fn set_image(&mut self, image: Option<String>) {
        self.image = image
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
    }

    #[cfg(test)]
    pub(crate) fn set_driver(&mut self, driver: Rc<dyn DockerDriver>) {
        self.driver = driver;
    }

    pub(crate) fn take_events(&mut self) -> Vec<String> {
        std::mem::take(&mut self.events)
    }

    fn image(&self) -> Result<String, String> {
        match &self.image {
            Some(image) => Ok(image.clone()),
            None => Err(
                "sandbox docker: no image configured (pass --sandbox-image <image> or set WISP_SANDBOX_IMAGE)"
                    .to_string(),
            ),
        }
    }

    /// Ensures the session container exists and is running; returns its
    /// name. Fail-closed: any create/start/inspect failure returns an
    /// error and removes a half-started container, and the caller never
    /// falls back to the host shell.
    pub(crate) fn ensure(
        &mut self,
        root: &Path,
        stop: &mut dyn FnMut() -> bool,
    ) -> Result<String, String> {
        if let Some(container) = &self.container {
            return Ok(container.clone());
        }
        let image = self.image()?;
        let container = format!(
            "wisp-sbx-{}-{}",
            std::process::id(),
            CONTAINER_SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        let create = create_argv(&image, &container, root);
        let created = self
            .driver
            .run(&create, CONTROL_TIMEOUT, CONTROL_CAP, stop)
            .map_err(|error| format!("sandbox docker: container create failed: {error}"))?;
        if created.code != Some(0) {
            return Err(format!(
                "sandbox docker: container create failed: {}",
                detail(&created)
            ));
        }
        let start = start_argv(&container);
        let started = self
            .driver
            .run(&start, CONTROL_TIMEOUT, CONTROL_CAP, stop)
            .map_err(|error| format!("sandbox docker: container start failed: {error}"))?;
        if started.code != Some(0) {
            self.remove_quietly(&container);
            return Err(format!(
                "sandbox docker: container start failed: {}",
                detail(&started)
            ));
        }
        let inspect = inspect_argv(&container);
        let state = self
            .driver
            .run(&inspect, CONTROL_TIMEOUT, CONTROL_CAP, stop)
            .map_err(|error| format!("sandbox docker: container inspect failed: {error}"))?;
        let running =
            state.code == Some(0) && String::from_utf8_lossy(&state.stdout).trim() == "true";
        if !running {
            self.remove_quietly(&container);
            return Err(format!(
                "sandbox docker: container is not running after start: {}",
                detail(&state)
            ));
        }
        self.container = Some(container.clone());
        self.events.push(created_event(&container, &image));
        Ok(container)
    }

    fn remove_quietly(&self, container: &str) {
        let mut never = || false;
        let argv = remove_argv(container);
        let _ = self
            .driver
            .run(&argv, CONTROL_TIMEOUT, CONTROL_CAP, &mut never);
    }

    /// Runs one shell command in the session container and records the
    /// `exec` and `settled` lifecycle facts.
    pub(crate) fn exec(
        &mut self,
        container: &str,
        command: &str,
        timeout: Duration,
        cap: usize,
        stop: &mut dyn FnMut() -> bool,
    ) -> Result<DockerRun, String> {
        self.events.push(exec_event(container, command));
        let argv = exec_argv(container, command);
        match self.driver.run(&argv, timeout, cap, stop) {
            Ok(run) => {
                let verdict = match run.code {
                    None => format!("timed out after {}s; partial output", timeout.as_secs()),
                    Some(code) => format!("exit {code}"),
                };
                self.events.push(settled_event(container, &verdict));
                Ok(run)
            }
            Err(error) => {
                self.events.push(settled_event(container, &error));
                if error == "cancelled" {
                    Err(error)
                } else {
                    Err(format!("sandbox docker: exec failed: {error}"))
                }
            }
        }
    }

    /// Removes the session container (idempotent) and returns the
    /// lifecycle facts to journal plus an optional removal error.
    pub(crate) fn stop(&mut self) -> (Vec<String>, Option<String>) {
        let mut error = None;
        if let Some(container) = self.container.take() {
            let mut never = || false;
            let argv = remove_argv(&container);
            let outcome = self
                .driver
                .run(&argv, CONTROL_TIMEOUT, CONTROL_CAP, &mut never);
            let removed = matches!(&outcome, Ok(run) if run.code == Some(0));
            match &outcome {
                Ok(_) if removed => {}
                Ok(run) => {
                    error = Some(format!(
                        "sandbox docker: container remove failed: {}",
                        detail(run)
                    ));
                }
                Err(reason) => {
                    error = Some(format!("sandbox docker: container remove failed: {reason}"));
                }
            }
            self.events
                .push(stopped_event(&container, removed, error.as_deref()));
        }
        let events = std::mem::take(&mut self.events);
        (events, error)
    }
}

impl Drop for DockerSandbox {
    fn drop(&mut self) {
        if self.container.is_some() {
            let _ = self.stop();
        }
    }
}

fn detail(run: &DockerRun) -> String {
    let stderr = String::from_utf8_lossy(&run.stderr).trim().to_string();
    let sampled = if stderr.is_empty() {
        match run.code {
            Some(code) => format!("exit {code}"),
            None => "timed out".to_string(),
        }
    } else {
        stderr
    };
    sampled.chars().take(DETAIL_EXCERPT).collect()
}

fn json_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

fn created_event(container: &str, image: &str) -> String {
    format!(
        "{{\"v\":1,\"event\":\"created\",\"container\":\"{}\",\"image\":\"{}\",\"network\":\"none\"}}",
        json_escape(container),
        json_escape(image)
    )
}

fn exec_event(container: &str, command: &str) -> String {
    let excerpt: String = command.chars().take(COMMAND_EXCERPT).collect();
    format!(
        "{{\"v\":1,\"event\":\"exec\",\"container\":\"{}\",\"command\":\"{}\"}}",
        json_escape(container),
        json_escape(&excerpt)
    )
}

fn settled_event(container: &str, verdict: &str) -> String {
    format!(
        "{{\"v\":1,\"event\":\"settled\",\"container\":\"{}\",\"verdict\":\"{}\"}}",
        json_escape(container),
        json_escape(verdict)
    )
}

fn stopped_event(container: &str, removed: bool, error: Option<&str>) -> String {
    let mut out = format!(
        "{{\"v\":1,\"event\":\"stopped\",\"container\":\"{}\",\"removed\":{removed}",
        json_escape(container)
    );
    if let Some(error) = error {
        out.push_str(&format!(",\"error\":\"{}\"", json_escape(error)));
    }
    out.push('}');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scripted(
        replies: Vec<Result<DockerRun, String>>,
    ) -> (Rc<ScriptedDockerDriver>, DockerSandbox) {
        let scripted = Rc::new(ScriptedDockerDriver::new(replies));
        let driver: Rc<dyn DockerDriver> = scripted.clone();
        let mut sandbox = DockerSandbox::with_driver(driver);
        sandbox.set_image(Some("wisp-test:latest".to_string()));
        (scripted, sandbox)
    }

    fn ok(code: i32, stdout: &str) -> Result<DockerRun, String> {
        Ok(DockerRun {
            code: Some(code),
            stdout: stdout.as_bytes().to_vec(),
            stderr: Vec::new(),
        })
    }

    fn fail(code: i32, stderr: &str) -> Result<DockerRun, String> {
        Ok(DockerRun {
            code: Some(code),
            stdout: Vec::new(),
            stderr: stderr.as_bytes().to_vec(),
        })
    }

    fn container_calls(scripted: &ScriptedDockerDriver) -> Vec<Vec<String>> {
        scripted
            .calls()
            .into_iter()
            .map(|argv| argv.into_iter().skip(1).collect())
            .collect()
    }

    #[test]
    fn create_argv_pins_network_none_and_project_bind() {
        let root = Path::new("/tmp/project-root");
        let argv = create_argv("wisp-test:latest", "wisp-sbx-1-2", root);
        assert_eq!(
            argv,
            vec![
                "docker",
                "create",
                "--name",
                "wisp-sbx-1-2",
                "--network",
                "none",
                "--workdir",
                "/workspace",
                "--env",
                "HOME=/tmp",
                "--env",
                "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
                "--volume",
                "/tmp/project-root:/workspace",
                "wisp-test:latest",
                "/bin/sh",
                "-c",
                "sleep infinity",
            ]
        );
    }

    #[test]
    fn exec_argv_passes_only_minimal_env() {
        let argv = exec_argv("wisp-sbx-1-2", "echo hi");
        assert_eq!(
            argv,
            vec![
                "docker",
                "exec",
                "--workdir",
                "/workspace",
                "--env",
                "HOME=/tmp",
                "--env",
                "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
                "wisp-sbx-1-2",
                "/bin/sh",
                "-c",
                "echo hi",
            ]
        );
        let env_values: Vec<&String> = argv
            .windows(2)
            .filter(|pair| pair[0] == "--env")
            .map(|pair| &pair[1])
            .collect();
        assert_eq!(env_values.len(), 2, "only HOME and PATH are forwarded");
        assert!(
            env_values.iter().any(|value| value.as_str() == "HOME=/tmp"),
            "no host HOME leaks into the child"
        );
    }

    #[test]
    fn scripted_driver_records_created_exec_settled_in_order() {
        let (scripted, mut sandbox) =
            scripted(vec![ok(0, ""), ok(0, ""), ok(0, "true\n"), ok(0, "hi\n")]);
        let mut never = || false;
        let container = sandbox
            .ensure(Path::new("/tmp/project"), &mut never)
            .expect("the scripted container comes up");
        let run = sandbox
            .exec(
                &container,
                "echo hi",
                Duration::from_secs(5),
                1024,
                &mut never,
            )
            .expect("the scripted exec answers");
        assert_eq!(run.code, Some(0));
        assert_eq!(String::from_utf8_lossy(&run.stdout), "hi\n");
        let verbs = container_calls(&scripted);
        let names: Vec<&str> = verbs
            .iter()
            .map(|argv| argv.first().map(String::as_str).unwrap_or(""))
            .collect();
        assert_eq!(names, vec!["create", "start", "inspect", "exec"]);
        let events = sandbox.take_events();
        assert_eq!(events.len(), 3, "created, exec, settled: {events:?}");
        assert!(events[0].contains("\"event\":\"created\""), "{}", events[0]);
        assert!(events[0].contains("\"network\":\"none\""), "{}", events[0]);
        assert!(events[1].contains("\"event\":\"exec\""), "{}", events[1]);
        assert!(
            events[1].contains("\"command\":\"echo hi\""),
            "{}",
            events[1]
        );
        assert!(events[2].contains("\"event\":\"settled\""), "{}", events[2]);
        assert!(
            events[2].contains("\"verdict\":\"exit 0\""),
            "{}",
            events[2]
        );
    }

    #[test]
    fn create_failure_fails_closed_without_host_fallback() {
        let (scripted, mut sandbox) =
            scripted(vec![fail(1, "Cannot connect to the Docker daemon")]);
        let mut never = || false;
        let error = sandbox
            .ensure(Path::new("/tmp/project"), &mut never)
            .expect_err("a create failure refuses the call");
        assert!(
            error.contains("sandbox docker: container create failed"),
            "{error}"
        );
        assert!(
            error.contains("Cannot connect to the Docker daemon"),
            "the daemon's own words survive: {error}"
        );
        let calls = scripted.calls();
        assert_eq!(calls.len(), 1, "only the create attempt ran: {calls:?}");
        assert_eq!(calls[0][1], "create");
        let events = sandbox.take_events();
        assert!(
            events.is_empty(),
            "no lifecycle fact claims a container that never existed: {events:?}"
        );
    }

    #[test]
    fn missing_image_refuses_with_the_config_hint() {
        let scripted = Rc::new(ScriptedDockerDriver::new(Vec::new()));
        let driver: Rc<dyn DockerDriver> = scripted.clone();
        let mut sandbox = DockerSandbox::with_driver(driver);
        let mut never = || false;
        let error = sandbox
            .ensure(Path::new("/tmp/project"), &mut never)
            .expect_err("without an image there is nothing to create");
        assert!(error.contains("--sandbox-image"), "{error}");
        assert!(error.contains("WISP_SANDBOX_IMAGE"), "{error}");
        assert!(
            scripted.calls().is_empty(),
            "no docker command runs without an image"
        );
    }

    #[test]
    fn inspect_not_running_cleans_up_partial_container() {
        let (scripted, mut sandbox) = scripted(vec![ok(0, ""), ok(0, ""), ok(0, "false\n")]);
        let mut never = || false;
        let error = sandbox
            .ensure(Path::new("/tmp/project"), &mut never)
            .expect_err("a container that is not running is refused");
        assert!(error.contains("not running after start"), "{error}");
        let verbs: Vec<String> = container_calls(&scripted)
            .iter()
            .map(|argv| argv.first().cloned().unwrap_or_default())
            .collect();
        assert_eq!(
            verbs,
            vec!["create", "start", "inspect", "rm"],
            "the half-started container is removed"
        );
        assert!(
            sandbox.take_events().is_empty(),
            "a failed create leaves no created fact"
        );
    }

    #[test]
    fn stop_removes_container_once_and_records_stopped() {
        let (scripted, mut sandbox) = scripted(vec![
            ok(0, ""),
            ok(0, ""),
            ok(0, "true\n"),
            ok(0, ""),
            ok(0, ""),
        ]);
        let mut never = || false;
        sandbox
            .ensure(Path::new("/tmp/project"), &mut never)
            .expect("the scripted container comes up");
        let _ = sandbox.take_events();
        let (events, error) = sandbox.stop();
        assert!(error.is_none(), "cleanup succeeded: {error:?}");
        assert_eq!(events.len(), 1, "one stopped fact: {events:?}");
        assert!(events[0].contains("\"event\":\"stopped\""), "{}", events[0]);
        assert!(events[0].contains("\"removed\":true"), "{}", events[0]);
        let calls_after_first = scripted.calls().len();
        let (second_events, second_error) = sandbox.stop();
        assert!(second_events.is_empty(), "stop is idempotent");
        assert!(second_error.is_none());
        assert_eq!(
            scripted.calls().len(),
            calls_after_first,
            "a second stop runs no second docker rm"
        );
        let last = scripted.calls().pop().expect("an rm call was recorded");
        assert_eq!(last[1], "rm");
        assert_eq!(last[2], "--force");
    }

    #[test]
    fn stop_failure_is_reported_and_journaled_as_not_removed() {
        let (_scripted, mut sandbox) = scripted(vec![
            ok(0, ""),
            ok(0, ""),
            ok(0, "true\n"),
            fail(1, "permission denied"),
        ]);
        let mut never = || false;
        sandbox
            .ensure(Path::new("/tmp/project"), &mut never)
            .expect("the scripted container comes up");
        let _ = sandbox.take_events();
        let (events, error) = sandbox.stop();
        assert!(
            error
                .as_deref()
                .is_some_and(|message| message.contains("permission denied")),
            "the removal failure is surfaced: {error:?}"
        );
        assert_eq!(events.len(), 1, "{events:?}");
        assert!(
            events[0].contains("\"removed\":false"),
            "the fact tells the truth about removal: {}",
            events[0]
        );
    }

    /// Real-daemon smoke test: never part of the default gate. Run
    /// explicitly with `WISP_DOCKER_SMOKE=1` and
    /// `WISP_DOCKER_SMOKE_IMAGE=<image>` when a daemon is available.
    #[test]
    #[ignore = "requires a Docker daemon (set WISP_DOCKER_SMOKE=1)"]
    fn real_daemon_smoke_is_ignored_by_default() {
        if std::env::var("WISP_DOCKER_SMOKE").ok().as_deref() != Some("1") {
            return;
        }
        let image = std::env::var("WISP_DOCKER_SMOKE_IMAGE")
            .expect("WISP_DOCKER_SMOKE_IMAGE names an image present in the daemon");
        let root = std::env::temp_dir();
        let mut sandbox = DockerSandbox::new();
        sandbox.set_image(Some(image));
        let mut never = || false;
        let container = sandbox
            .ensure(&root, &mut never)
            .expect("the smoke container comes up");
        let run = sandbox
            .exec(
                &container,
                "echo smoke",
                Duration::from_secs(10),
                1024,
                &mut never,
            )
            .expect("the smoke exec runs");
        assert_eq!(run.code, Some(0));
        assert!(String::from_utf8_lossy(&run.stdout).contains("smoke"));
        let (_events, error) = sandbox.stop();
        assert!(error.is_none(), "cleanup removes the smoke container");
    }
}
