//! M5: local weights behind the provider seam, fully offline.
//!
//! A fake llama.cpp router on loopback serves the catalog,
//! load/unload, and one SSE turn. The test proves three things in
//! order: `wisp models llamacpp` lists the router's ids; the SHIPPED
//! skill (`docs/examples/skills/llama`, staged into a scratch
//! skills root) flips load state through `wisp run`; and `wisp exec`
//! completes a turn through the fixture. Every socket is loopback.

use corelib::SessionId;
use frontend::headless::HeadlessRunner;
use looplib::CallUsage;
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const WISP_BIN: &str = env!("CARGO_BIN_EXE_wisp");
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const PROCESS_TIMEOUT: Duration = Duration::from_secs(60);
const SERVER_DEADLINE: Duration = Duration::from_secs(120);

/// `wisp exec` preflights the coding loadout, which resolves each member
/// binary beside the `wisp` executable. `cargo test -p cli` builds only
/// this package's targets, so those sibling binaries are not guaranteed to
/// exist; the workspace gate builds them. Skip with an explicit reason rather
/// than failing on a missing build artifact.
macro_rules! require_loadout_binaries {
    () => {
        let exe = PathBuf::from(WISP_BIN);
        let dir = match exe.parent() {
            Some(dir) => dir.to_path_buf(),
            None => return,
        };
        let parent = dir.parent().map(|up| up.to_path_buf());
        let available = |binary: &str| {
            dir.join(binary).is_file()
                || parent.as_ref().is_some_and(|up| up.join(binary).is_file())
        };
        let missing: Vec<&str> = ["wisp-fs", "wisp-bash", "wisp-git"]
            .into_iter()
            .filter(|binary| !available(binary))
            .collect();
        if !missing.is_empty() {
            eprintln!(
                "skipping: loadout member binaries {:?} are not built beside {}; \
                 run the workspace gate or build cli with its loadout members",
                missing,
                dir.display()
            );
            return;
        }
    };
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let unique = format!(
            "{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system time after epoch")
                .as_nanos()
        );
        let path = std::env::temp_dir().join("wisp-local-models").join(unique);
        fs::create_dir_all(&path).expect("create temp root");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.path).ok();
    }
}

fn python3() -> PathBuf {
    for dir in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
        let candidate = dir.join("python3");
        if candidate.is_file() {
            return candidate;
        }
    }
    panic!("python3 not found on PATH for the llama skill check");
}

/// The shipped skill, staged into a scratch skills root: the test
/// proves the copy-and-run flow, not a second implementation.
fn stage_shipped_skill(root: &Path) -> PathBuf {
    let shipped =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/examples/skills/llama");
    for name in ["SKILL.md", "llama.py", "list.sh", "load.sh", "unload.sh"] {
        assert!(
            shipped.join(name).is_file(),
            "shipped skill moved: {} is missing",
            shipped.join(name).display()
        );
    }
    let staged = root.join("llama");
    fs::create_dir_all(&staged).expect("create staged skill");
    for name in ["SKILL.md", "llama.py", "list.sh", "load.sh", "unload.sh"] {
        fs::copy(shipped.join(name), staged.join(name)).expect("copy skill file");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for name in ["llama.py", "list.sh", "load.sh", "unload.sh"] {
            fs::set_permissions(staged.join(name), fs::Permissions::from_mode(0o755))
                .expect("skill scripts stay executable");
        }
    }
    root.to_path_buf()
}

type RouterState = Arc<Mutex<HashMap<String, String>>>;

/// A stateful fake router: the catalog reflects load/unload, and
/// chat answers one SSE turn. The thread is detached like the
/// auth fixtures' one-shot mocks; the deadline bounds its life.
fn start_router() -> (String, RouterState) {
    let state: RouterState = Arc::new(Mutex::new(HashMap::from([
        ("local-a".to_string(), "loaded".to_string()),
        ("local-b".to_string(), "unloaded".to_string()),
    ])));
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind loopback router");
    let address = listener.local_addr().expect("loopback router address");
    listener.set_nonblocking(true).expect("nonblocking");
    let worker = Arc::clone(&state);
    thread::spawn(move || {
        let deadline = Instant::now() + SERVER_DEADLINE;
        while Instant::now() < deadline {
            let stream = match listener.accept() {
                Ok((stream, _)) => stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(2));
                    continue;
                }
                Err(_) => return,
            };
            stream.set_read_timeout(Some(REQUEST_TIMEOUT)).ok();
            stream.set_write_timeout(Some(REQUEST_TIMEOUT)).ok();
            if let Err(error) = serve_one(&stream, &worker) {
                eprintln!("router fixture: {error}");
            }
        }
    });
    (format!("http://{address}"), state)
}

fn read_request(stream: &TcpStream) -> std::io::Result<(String, Vec<u8>)> {
    let mut stream = stream.try_clone()?;
    let mut head = Vec::new();
    let mut piece = [0u8; 1024];
    let header_end = loop {
        let n = stream.read(&mut piece)?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "request ended before headers",
            ));
        }
        head.extend_from_slice(&piece[..n]);
        if let Some(position) = head.windows(4).position(|w| w == b"\r\n\r\n") {
            break position + 4;
        }
    };
    let headers = String::from_utf8_lossy(&head[..header_end]).to_ascii_lowercase();
    let content_length = headers
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = head[header_end..].to_vec();
    while body.len() < content_length {
        let n = stream.read(&mut piece)?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "request ended before body",
            ));
        }
        body.extend_from_slice(&piece[..n]);
    }
    body.truncate(content_length);
    Ok((
        String::from_utf8_lossy(&head[..header_end]).into_owned(),
        body,
    ))
}

fn write_response(stream: &TcpStream, content_type: &str, body: &str) -> std::io::Result<()> {
    let mut stream = stream.try_clone()?;
    let response = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes())?;
    stream.flush()
}

/// Crude `"model": "<id>"` extraction: the fixture only needs the
/// one field the manager posts, and a JSON dependency for that
/// would be heavier than the scan.
fn posted_model(body: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(body);
    let key = text.find("\"model\"")?;
    let colon = text[key..].find(':')?;
    let rest = text[key + colon + 1..].trim_start();
    let quoted = rest.strip_prefix('"')?;
    let end = quoted.find('"')?;
    Some(quoted[..end].to_string())
}

fn serve_one(stream: &TcpStream, state: &RouterState) -> Result<(), String> {
    let (head, body) = read_request(stream).map_err(|error| format!("read: {error}"))?;
    let route = head.lines().next().unwrap_or_default().to_string();
    // The router serves two catalogs, like the real one: the
    // management list at `/models` (ids plus statuses, for the
    // skill) and the OpenAI list at `/v1/models` (ids alone, for
    // `wisp models`).
    if route.starts_with("GET /models ") || route.starts_with("GET /v1/models ") {
        let guard = state.lock().map_err(|error| format!("lock: {error}"))?;
        let mut ids: Vec<&String> = guard.keys().collect();
        ids.sort();
        let management = route.starts_with("GET /models ");
        let entries: Vec<String> = ids
            .iter()
            .map(|id| {
                if management {
                    format!(
                        "{{\"id\":\"{id}\",\"status\":{{\"value\":\"{}\"}},\"source\":\"preset\"}}",
                        guard[*id]
                    )
                } else {
                    format!("{{\"id\":\"{id}\"}}")
                }
            })
            .collect();
        let catalog = format!("{{\"data\":[{}]}}", entries.join(","));
        return write_response(stream, "application/json", &catalog)
            .map_err(|error| format!("write catalog: {error}"));
    }
    if route.starts_with("POST /models/load ") || route.starts_with("POST /models/unload ") {
        let Some(model) = posted_model(&body) else {
            return Err("manager posted no model id".to_string());
        };
        let mut guard = state.lock().map_err(|error| format!("lock: {error}"))?;
        if !guard.contains_key(&model) {
            return Err(format!("manager posted unknown model {model:?}"));
        }
        let status = if route.contains("/load ") {
            "loaded"
        } else {
            "unloaded"
        };
        guard.insert(model, status.to_string());
        return write_response(stream, "application/json", "{}")
            .map_err(|error| format!("write ack: {error}"));
    }
    if route.starts_with("POST /v1/chat/completions ") {
        let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"local hi\"},\"finish_reason\":null}]}\n\n\
             data: {\"choices\":[],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":2,\"total_tokens\":7}}\n\n\
             data: [DONE]\n\n";
        return write_response(stream, "text/event-stream", sse)
            .map_err(|error| format!("write turn: {error}"));
    }
    // Unknown routes answer 404 instead of hanging: a client that
    // probes somewhere unexpected must fail fast with evidence,
    // not stall the test on a read timeout.
    eprintln!("router fixture: unexpected request {route:?}");
    let mut stream = stream
        .try_clone()
        .map_err(|error| format!("clone: {error}"))?;
    let body = "{\"error\":{\"message\":\"fixture has no such route\"}}";
    let response = format!(
        "HTTP/1.1 404 Not Found\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    stream
        .write_all(response.as_bytes())
        .map_err(|error| format!("write 404: {error}"))?;
    stream
        .flush()
        .map_err(|error| format!("flush 404: {error}"))?;
    Ok(())
}

fn run_wisp(
    project: &Path,
    home: &Path,
    credentials: &Path,
    config: &Path,
    trust: &Path,
    args: &[&str],
    stdin: Option<&str>,
) -> Output {
    let mut command = Command::new(WISP_BIN);
    command
        .current_dir(project)
        .args(args)
        .env_clear()
        .env(
            "PATH",
            std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_owned()),
        )
        .env("HOME", home)
        .env(
            "RUSTUP_HOME",
            std::env::var("RUSTUP_HOME").unwrap_or_else(|_| {
                format!("{}/.rustup", std::env::var("HOME").unwrap_or_default())
            }),
        )
        .env(
            "CARGO_HOME",
            std::env::var("CARGO_HOME").unwrap_or_else(|_| {
                format!("{}/.cargo", std::env::var("HOME").unwrap_or_default())
            }),
        )
        .env("WISP_CREDENTIALS_FILE", credentials)
        .env("WISP_CONFIG_FILE", config)
        .env("WISP_TRUST_FILE", trust)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().expect("spawn wisp");
    if let Some(text) = stdin {
        child
            .stdin
            .take()
            .expect("piped stdin")
            .write_all(text.as_bytes())
            .expect("write stdin");
    }
    let deadline = Instant::now() + PROCESS_TIMEOUT;
    loop {
        match child.try_wait().expect("poll wisp") {
            Some(_) => break,
            None if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
            None => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("wisp timed out after {PROCESS_TIMEOUT:?}: {args:?}");
            }
        }
    }
    child.wait_with_output().expect("reap wisp")
}

fn assert_success(label: &str, out: &Output) -> (String, String) {
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        out.status.success(),
        "{label} failed ({}): stdout={stdout:?} stderr={stderr:?}",
        out.status
    );
    (stdout, stderr)
}

#[test]
fn local_router_lists_manages_and_answers_offline() {
    require_loadout_binaries!();
    let _ = python3();
    let temp = TempDir::new("wisp-local-models");
    let project = temp.path().join("project");
    let session_root = temp.path().join("session");
    let home = temp.path().join("home");
    let credentials = temp.path().join("credentials.env");
    let config = temp.path().join("config.toml");
    let trust = temp.path().join("trust");
    let skills = temp.path().join("skills");
    fs::create_dir_all(&project).expect("create project");
    fs::create_dir_all(&home).expect("create home");
    fs::create_dir_all(&skills).expect("create skills");
    fs::write(&credentials, "").expect("write credentials file");
    fs::write(&config, "").expect("write config");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&credentials, fs::Permissions::from_mode(0o600))
            .expect("protect credentials file");
        fs::set_permissions(&config, fs::Permissions::from_mode(0o600))
            .expect("protect config file");
    }
    let skills_root = stage_shipped_skill(&skills);
    let (base_url, _) = start_router();
    // Wisp's OpenAI shape hangs both calls off the stored base, so
    // login stores the `/v1` root; the skill strips it back for
    // the management paths. One URL serves both, like the real
    // router.
    let api_base = format!("{base_url}/v1");

    // Keyless login against the router: local servers take no key.
    let login = run_wisp(
        &project,
        &home,
        &credentials,
        &config,
        &trust,
        &["login", "llamacpp", &api_base],
        Some("\n"),
    );
    assert_success("login llamacpp", &login);

    // The catalog is the router's live list, cached for the picker.
    let models = run_wisp(
        &project,
        &home,
        &credentials,
        &config,
        &trust,
        &["models", "llamacpp"],
        None,
    );
    let (models_out, _) = assert_success("models llamacpp", &models);
    assert!(
        models_out.contains("local-a") && models_out.contains("local-b"),
        "router ids listed: {models_out:?}"
    );
    let cached = fs::read_to_string(temp.path().join("catalog-llamacpp.json"))
        .expect("catalog cached beside the credentials");
    assert_eq!(cached, "{\"ids\":[\"local-a\",\"local-b\"]}", "{cached}");

    // The shipped skill manages the same router: list reads both
    // statuses, load/unload flip them, and the next list proves it.
    let params = |extra: &str| format!("{{\"server\": \"{api_base}\"{extra}}}");
    let list = run_wisp(
        &project,
        &home,
        &credentials,
        &config,
        &trust,
        &[
            "skills",
            "run",
            "llama",
            "list",
            "--params",
            &params(""),
            skills_root.to_str().expect("utf-8 skills root"),
        ],
        None,
    );
    let (list_out, _) = assert_success("llama list", &list);
    assert!(
        list_out.contains("\"local-a\"")
            && list_out.contains("\"loaded\"")
            && list_out.contains("\"local-b\"")
            && list_out.contains("\"unloaded\""),
        "both router statuses read: {list_out:?}"
    );
    let load = run_wisp(
        &project,
        &home,
        &credentials,
        &config,
        &trust,
        &[
            "skills",
            "run",
            "llama",
            "load",
            "--params",
            &params(", \"model\": \"local-b\""),
            skills_root.to_str().expect("utf-8 skills root"),
        ],
        None,
    );
    let (load_out, _) = assert_success("llama load local-b", &load);
    assert!(load_out.contains("\"loaded\""), "{load_out:?}");
    let unload = run_wisp(
        &project,
        &home,
        &credentials,
        &config,
        &trust,
        &[
            "skills",
            "run",
            "llama",
            "unload",
            "--params",
            &params(", \"model\": \"local-a\""),
            skills_root.to_str().expect("utf-8 skills root"),
        ],
        None,
    );
    assert_success("llama unload local-a", &unload);
    let relist = run_wisp(
        &project,
        &home,
        &credentials,
        &config,
        &trust,
        &[
            "skills",
            "run",
            "llama",
            "list",
            "--params",
            &params(""),
            skills_root.to_str().expect("utf-8 skills root"),
        ],
        None,
    );
    let (relist_out, _) = assert_success("llama list after flips", &relist);
    assert!(
        relist_out.contains("\"local-b\"") && relist_out.contains("\"loaded\""),
        "local-b stayed loaded: {relist_out:?}"
    );
    // The statuses flipped as a pair: local-a now reads unloaded.
    // A bare `contains("unloaded")` would pass on the stale first
    // list, so the pair is asserted as one row.
    let row_a = relist_out
        .split("\"local-a\"")
        .nth(1)
        .and_then(|tail| tail.split("\"local-b\"").next())
        .unwrap_or_default();
    assert!(
        row_a.contains("\"unloaded\""),
        "local-a flipped to unloaded: {relist_out:?}"
    );

    // The turn itself, fully offline: discovery picks the first
    // cached id, the fixture answers, the reply is its bytes.
    let turn = run_wisp(
        &project,
        &home,
        &credentials,
        &config,
        &trust,
        &[
            "exec",
            session_root.to_str().expect("utf-8 session root"),
            "--sandbox",
            "off",
            "--",
            "say hi from local weights",
        ],
        None,
    );
    let (turn_out, _) = assert_success("exec against the router", &turn);
    assert!(
        turn_out.contains("local hi"),
        "the reply is the router's bytes: {turn_out:?}"
    );

    // The call journaled as a usage frame against the local id:
    // the fixture's token counts, unpriced (local weights are
    // outside the price table), with no routing selection.
    let runner = HeadlessRunner::open(
        &session_root.join("segments"),
        SessionId::new("chat").expect("the exec session id is valid"),
        "wisp-local-models-test",
    )
    .expect("the exec session replays");
    let usages: Vec<CallUsage> = runner
        .replay(None)
        .expect("replay reads the journal")
        .events
        .iter()
        .filter(|event| event.kind == "usage")
        .filter_map(|event| CallUsage::parse(&String::from_utf8_lossy(&event.payload).into_owned()))
        .collect();
    assert_eq!(usages.len(), 1, "one turn journals one usage");
    let billed = &usages[0];
    assert_eq!(billed.model, "local-a");
    assert_eq!(billed.via, None);
    assert_eq!(
        (
            billed.prompt_tokens,
            billed.completion_tokens,
            billed.total_tokens
        ),
        (5, 2, 7)
    );
    assert_eq!(billed.cost_usd_micro, None);
}
