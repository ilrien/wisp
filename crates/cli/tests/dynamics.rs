//! Dynamic capabilities v0 end-to-end tests
//! (`docs/design/dynamic-capabilities-v0.md`).
//!
//! A project declares rules under `.wisp-chat/dynamics/*.md`; the shipped
//! `wisp exec` binary runs a turn against a loopback mock OpenAI server,
//! and the request body plus the exported journal prove the resolution
//! changed the model, tools, skills, or instructions and journaled its
//! decision.

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const WISP_BIN: &str = env!("CARGO_BIN_EXE_wisp");
const PROCESS_TIMEOUT: Duration = Duration::from_secs(60);
const SERVER_DEADLINE: Duration = Duration::from_secs(90);

fn scratch(tag: &str) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let id = SEQ.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("wisp-dynamics-{tag}-{}-{id}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("scratch root");
    dir
}

fn json_string(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len() + 2);
    escaped.push('"');
    for character in value.chars() {
        match character {
            '"' => escaped.push_str("\\\""),
            '\\' => escaped.push_str("\\\\"),
            '\n' => escaped.push_str("\\n"),
            character if character.is_control() => {
                escaped.push_str(&format!("\\u{:04x}", character as u32));
            }
            character => escaped.push(character),
        }
    }
    escaped.push('"');
    escaped
}

fn text_response(text: &str) -> String {
    let content = json_string(text);
    format!(
        "data: {{\"choices\":[{{\"delta\":{{\"content\":{content}}},\"finish_reason\":null}}]}}\n\ndata: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\ndata: [DONE]\n\n"
    )
}

fn tool_response_with_args(tool: &str, args: &str) -> String {
    let name = json_string(tool);
    let arguments = json_string(args);
    format!(
        "data: {{\"choices\":[{{\"delta\":{{\"tool_calls\":[{{\"index\":0,\"id\":\"call-dynamic\",\"function\":{{\"name\":{name},\"arguments\":{arguments}}}}}]}},\"finish_reason\":null}}]}}\n\ndata: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"tool_calls\"}}]}}\n\ndata: [DONE]\n\n"
    )
}

fn start_provider(
    responses: Vec<String>,
) -> (String, Receiver<String>, JoinHandle<Result<(), String>>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind provider");
    let address = listener.local_addr().expect("provider address");
    let (requests, received) = mpsc::channel();
    let handle = thread::spawn(move || serve_provider(listener, responses, requests));
    (format!("http://{address}"), received, handle)
}

fn serve_provider(
    listener: TcpListener,
    responses: Vec<String>,
    requests: mpsc::Sender<String>,
) -> Result<(), String> {
    listener
        .set_nonblocking(true)
        .map_err(|error| error.to_string())?;
    let deadline = Instant::now() + SERVER_DEADLINE;
    for (index, body) in responses.into_iter().enumerate() {
        let stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    if Instant::now() > deadline {
                        return Err(format!("provider request {index} never arrived"));
                    }
                    thread::sleep(Duration::from_millis(10));
                }
                Err(error) => return Err(error.to_string()),
            }
        };
        handle_exchange(stream, &requests, &body)?;
    }
    Ok(())
}

fn handle_exchange(
    mut stream: TcpStream,
    requests: &mpsc::Sender<String>,
    body: &str,
) -> Result<(), String> {
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .map_err(|error| error.to_string())?;
    let mut raw = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        match stream.read(&mut chunk) {
            Ok(0) => return Ok(()),
            Ok(read) => {
                raw.extend_from_slice(&chunk[..read]);
                if let Some(position) = raw
                    .windows(4)
                    .position(|window| window == b"\r\n\r\n")
                    .map(|position| position + 4)
                {
                    break position;
                }
                if raw.len() > 1024 * 1024 {
                    return Err("request header oversized".to_string());
                }
            }
            Err(error) => return Err(error.to_string()),
        }
    };
    let header_text = String::from_utf8_lossy(&raw[..header_end]).to_ascii_lowercase();
    let content_length = header_text
        .lines()
        .find_map(|line| {
            line.strip_prefix("content-length:")
                .and_then(|value| value.trim().parse::<usize>().ok())
        })
        .unwrap_or(0)
        .min(1024 * 1024);
    let mut body_bytes = raw[header_end..].to_vec();
    while body_bytes.len() < content_length {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => body_bytes.extend_from_slice(&chunk[..read]),
            Err(error) => return Err(error.to_string()),
        }
    }
    let request_text = format!(
        "{}\n\n{}",
        String::from_utf8_lossy(&raw[..header_end]),
        String::from_utf8_lossy(&body_bytes[..body_bytes.len().min(content_length)])
    );
    let _ = requests.send(request_text);
    let reply = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    stream
        .write_all(reply.as_bytes())
        .map_err(|error| error.to_string())?;
    Ok(())
}

struct Fixture {
    temp: PathBuf,
    project: PathBuf,
    home: PathBuf,
    config: PathBuf,
    credentials: PathBuf,
    base_url: String,
    requests: Receiver<String>,
    server: Option<JoinHandle<Result<(), String>>>,
}

impl Fixture {
    fn new(tag: &str, responses: Vec<String>) -> Self {
        let temp = scratch(tag);
        let project = temp.join("project");
        let home = temp.join("home");
        let config = temp.join("config");
        let credentials = temp.join("credentials.json");
        fs::create_dir_all(&project).expect("project");
        fs::create_dir_all(&home).expect("home");
        fs::write(&credentials, b"").expect("credentials");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&credentials, fs::Permissions::from_mode(0o600))
                .expect("protect credentials");
        }
        fs::write(
            temp.join("catalog-mock.json"),
            r#"{"ids":["mock-model","mock-model-2","mock-a","mock-b"],"fetched_at":1,"source":"loopback"}"#,
        )
        .expect("catalog");
        let (base_url, requests, server) = start_provider(responses);
        Self {
            temp,
            project,
            home,
            config,
            credentials,
            base_url,
            requests,
            server: Some(server),
        }
    }

    fn write_rule(&self, file: &str, body: &str) {
        let dir = self.project.join(".wisp-chat").join("dynamics");
        fs::create_dir_all(&dir).expect("dynamics dir");
        fs::write(dir.join(file), body).expect("rule writes");
    }

    fn write_skill(&self, name: &str, description: &str) {
        let dir = self.project.join(".wisp-chat").join("skills").join(name);
        fs::create_dir_all(&dir).expect("skill dir");
        fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {description}\n---\nBody for {name}.\n"),
        )
        .expect("skill writes");
    }

    fn trust(&self) {
        let key = fs::canonicalize(&self.project)
            .expect("canonical project")
            .display()
            .to_string();
        fs::write(self.home.join("trust"), format!("{key} = always\n")).expect("trust");
    }

    fn run(&self, session: &Path, envs: &[(&str, &str)], prompt: &str) -> Output {
        let mut command = Command::new(WISP_BIN);
        command
            .current_dir(&self.project)
            .args([
                "exec",
                session.to_str().expect("session root"),
                "--",
                prompt,
            ])
            .env_clear()
            .env(
                "PATH",
                std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_owned()),
            )
            .env("HOME", &self.home)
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
            .env("WISP_CONFIG_FILE", &self.config)
            .env("WISP_CREDENTIALS_FILE", &self.credentials)
            .env("WISP_TRUST_FILE", self.home.join("trust"))
            .env("WISP_PROVIDER_MOCK_API_KEY", "loopback-key")
            .env("WISP_PROVIDER_MOCK_BASE_URL", &self.base_url)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (key, value) in envs {
            command.env(key, value);
        }
        let mut child = command.spawn().expect("spawn wisp");
        let deadline = Instant::now() + PROCESS_TIMEOUT;
        loop {
            match child.try_wait().expect("poll wisp") {
                Some(_) => break,
                None if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
                None => {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("wisp timed out after {PROCESS_TIMEOUT:?}: {prompt:?}");
                }
            }
        }
        child.wait_with_output().expect("collect wisp output")
    }

    fn run_allowed(&self, session: &Path, envs: &[(&str, &str)], prompt: &str) -> Output {
        let allowed = self.run(session, envs, "/policy allow");
        assert!(
            allowed.status.success(),
            "policy allow: {}",
            String::from_utf8_lossy(&allowed.stderr)
        );
        self.run(session, envs, prompt)
    }

    fn body(&self) -> String {
        self.requests
            .recv_timeout(Duration::from_secs(5))
            .expect("provider request captured")
    }

    fn finish(&mut self) {
        if let Some(server) = self.server.take() {
            match server.join().expect("provider thread") {
                Ok(()) => {}
                Err(error) => panic!("provider fixture: {error}"),
            }
        }
    }

    fn export(&self, session: &Path, session_id: &str) -> String {
        let out = self.temp.join("dynamic-export.jsonl");
        let id = corelib::SessionId::new(session_id).expect("session id");
        corelib::export::export_session_jsonl(&session.join("segments"), &id, &out)
            .expect("export the session");
        let mut text = String::new();
        for line in fs::read_to_string(&out).expect("read export").lines() {
            let envelope =
                corelib::envelope::decode_envelope(line.as_bytes()).expect("envelope decodes");
            if envelope.kind == corelib::EventKind::Custom {
                text.push_str(&String::from_utf8_lossy(&envelope.payload));
                text.push('\n');
            }
        }
        text
    }
}

#[test]
fn dynamic_rule_swaps_model_for_marked_session_and_journals_the_choice() {
    let mut fixture = Fixture::new("model", vec![text_response("overridden")]);
    fixture.trust();
    fixture.write_rule(
        "fast.md",
        "---\nname: fast-session\nwhen: session.id == tenant-a ; caller.channel == slack:channel:eng ; turn.text contains deploy\nmodel: mock/mock-model-2\ndescription: Long deploy turns use the fast model\n---\nOperator notes only.\n",
    );
    let session = fixture.temp.join("session");
    let envs = [
        ("WISP_SESSION_ID", "tenant-a"),
        ("WISP_CHANNEL_CONVERSATION", "slack:channel:eng"),
    ];
    let output = fixture.run(&session, &envs, "please deploy the release");
    assert!(
        output.status.success(),
        "status {:?}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let request = fixture.body();
    assert!(
        request.contains("\"model\":\"mock-model-2\""),
        "provider request carries the resolved model: {request}"
    );
    fixture.finish();
    let journal = fixture.export(&session, "tenant-a");
    assert!(
        journal.contains("eve/dynamic-resolution-v0"),
        "decision fact is journaled: {journal}"
    );
    assert!(
        journal.contains("fast-session") && journal.contains("mock/mock-model-2"),
        "fact names the rule and the choice: {journal}"
    );
}

#[test]
fn dynamic_rule_changes_advertised_tools_and_appends_instructions() {
    let mut fixture = Fixture::new("tools", vec![text_response("done")]);
    fixture.trust();
    fixture.write_rule(
        "tools.md",
        "---\nname: narrow-tools\nwhen: turn.text contains tighten\ntools_deny: tool/shell, tool/search\ninstructions: Prefer terse answers.\n---\n",
    );
    let session = fixture.temp.join("session");
    let output = fixture.run(&session, &[], "tighten this turn");
    assert!(
        output.status.success(),
        "status {:?}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let request = fixture.body();
    assert!(
        !request.contains("\"name\":\"tool/shell\""),
        "denied tool is not advertised: {request}"
    );
    assert!(
        !request.contains("\"name\":\"tool/search\""),
        "denied tool is not advertised: {request}"
    );
    assert!(
        request.contains("Prefer terse answers."),
        "instructions fragment reaches the request: {request}"
    );
    fixture.finish();
}

#[test]
fn dynamic_rule_selects_a_skill_allowlist_enforced_by_the_executor() {
    let mut fixture = Fixture::new(
        "skills",
        vec![
            tool_response_with_args("eve__skill", r#"{"name":"beta"}"#),
            text_response("skill refused"),
        ],
    );
    fixture.trust();
    fixture.write_skill("alpha", "Allowed skill");
    fixture.write_skill("beta", "Blocked skill");
    fixture.write_rule(
        "skills.md",
        "---\nname: only-alpha\nwhen: turn.text contains skill\nskills: alpha\n---\n",
    );
    let session = fixture.temp.join("session");
    let output = fixture.run_allowed(&session, &[], "use a skill");
    assert!(
        output.status.success(),
        "status {:?}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let first = fixture.body();
    assert!(
        first.contains("eve__skill"),
        "catalog tool is advertised: {first}"
    );
    let second = fixture.body();
    assert!(
        second.contains("skills allowlist") || second.contains("not in"),
        "blocked skill was refused through the chosen allowlist: {second}"
    );
    fixture.finish();
    let journal = fixture.export(&session, "chat");
    assert!(
        journal.contains("\"skills\":[\"alpha\"]"),
        "journal fact records the chosen skill set: {journal}"
    );
}

#[test]
fn dynamic_rule_target_error_fails_closed_and_journals_the_reason() {
    let mut fixture = Fixture::new("error", vec![text_response("unchanged")]);
    fixture.trust();
    fixture.write_rule(
        "bad-target.md",
        "---\nname: bad-target\nwhen: \"*\"\nmodel: nosuchprovider/x\n---\n",
    );
    let session = fixture.temp.join("session");
    let output = fixture.run(&session, &[], "hello");
    assert!(
        output.status.success(),
        "status {:?}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let request = fixture.body();
    assert!(
        request.contains("\"model\":\"mock-model\""),
        "failed rule leaves the session model unchanged: {request}"
    );
    assert!(
        !request.contains("nosuchprovider"),
        "failed rule does not retarget the request: {request}"
    );
    fixture.finish();
    let journal = fixture.export(&session, "chat");
    assert!(
        journal.contains("bad-target") || journal.contains("outcome\":\"error"),
        "decision error is journaled: {journal}"
    );
    assert!(
        journal.contains("unavailable"),
        "journal records the fail-closed reason: {journal}"
    );
}

#[test]
fn multiple_rules_resolve_by_priority_and_ties_by_name() {
    let mut fixture = Fixture::new("precedence", vec![text_response("priority")]);
    fixture.trust();
    fixture.write_rule(
        "low.md",
        "---\nname: low\npriority: 1\nwhen: \"*\"\nmodel: mock/mock-a\n---\n",
    );
    fixture.write_rule(
        "high.md",
        "---\nname: high\npriority: 50\nwhen: \"*\"\nmodel: mock/mock-b\n---\n",
    );
    let session = fixture.temp.join("session");
    let output = fixture.run(&session, &[], "hello");
    assert!(
        output.status.success(),
        "status {:?}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let request = fixture.body();
    assert!(
        request.contains("\"model\":\"mock-b\""),
        "higher priority wins: {request}"
    );
    fixture.finish();
    let journal = fixture.export(&session, "chat");
    assert!(
        journal.contains("\"rule\":\"high\""),
        "fact names the winning rule: {journal}"
    );
    assert!(
        journal.contains("\"model\":\"mock/mock-b\""),
        "fact names the winning choice: {journal}"
    );
}

#[test]
fn project_without_declarations_writes_no_resolution_fact() {
    let mut fixture = Fixture::new("nodyn", vec![text_response("baseline")]);
    fixture.trust();
    let session = fixture.temp.join("session");
    let output = fixture.run(&session, &[], "hello");
    assert!(
        output.status.success(),
        "status {:?}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let request = fixture.body();
    assert!(
        request.contains("\"model\":\"mock-model\""),
        "baseline request unchanged: {request}"
    );
    fixture.finish();
    let journal = fixture.export(&session, "chat");
    assert!(
        !journal.contains("eve/dynamic-resolution-v0"),
        "no declaration means no resolution fact: {journal}"
    );
}

#[test]
fn malformed_declaration_fails_closed_with_reason() {
    let mut fixture = Fixture::new("malformed", vec![text_response("baseline")]);
    fixture.trust();
    fixture.write_rule(
        "broken.md",
        "---\nname: broken\nwhen: turn.mood == happy\nmodel: mock/mock-model-2\n---\n",
    );
    let session = fixture.temp.join("session");
    let output = fixture.run(&session, &[], "hello");
    assert!(
        output.status.success(),
        "status {:?}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let request = fixture.body();
    assert!(
        request.contains("\"model\":\"mock-model\""),
        "malformed declaration leaves the request unchanged: {request}"
    );
    fixture.finish();
    let journal = fixture.export(&session, "chat");
    assert!(
        journal.contains("\"outcome\":\"error\""),
        "malformed declaration fails closed in the journal: {journal}"
    );
    assert!(
        journal.contains("unknown input"),
        "journal records the declaration reason: {journal}"
    );
}
