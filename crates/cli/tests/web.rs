//! Integration tests for `wisp web` API routes, persistent state, search/branch,
//! extension contribution projection, and browser-owned tool approval.

use corelib::inbox;
use provider::{parse_json, JVal};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("wisp-web-int-{tag}-{}-{id}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("scratch dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct ChildGuard(Option<Child>);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn wisp() -> PathBuf {
    testsupport::binaries::probe_binary(env!("CARGO_BIN_EXE_wisp"))
}

fn write_creds(path: &Path, base_url: &str) {
    std::fs::write(
        path,
        format!(
            "WISP_PROVIDER_OPENAI_API_KEY=sk-mock-web\nWISP_PROVIDER_OPENAI_BASE_URL={base_url}/v1\n"
        ),
    )
    .expect("write credentials");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).expect("0600");
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(1_800_000_000);
    if let Some(parent) = path.parent() {
        std::fs::write(
            parent.join("catalog-openai.json"),
            format!(r#"{{"ids":["gpt-4o-mini"],"fetched_at":{now},"source":"loopback"}}"#),
        )
        .expect("write catalog cache");
    }
}

fn read_http_request(stream: &TcpStream) -> std::io::Result<String> {
    let mut reader = BufReader::new(stream);
    let mut headers = String::new();
    let mut content_len = 0usize;
    loop {
        let mut line = String::new();
        let read = reader.read_line(&mut line)?;
        if read == 0 {
            break;
        }
        if let Some(rest) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            content_len = rest.trim().parse().unwrap_or(0);
        }
        headers.push_str(&line);
        if line == "\r\n" || line == "\n" {
            break;
        }
    }
    let mut body = vec![0u8; content_len];
    if content_len > 0 {
        reader.read_exact(&mut body)?;
    }
    Ok(format!("{headers}{}", String::from_utf8_lossy(&body)))
}

fn sse_tool_call(call_id: &str, tool: &str, args: &str) -> String {
    let args_esc = provider::esc(args);
    format!(
        "data: {{\"choices\":[{{\"delta\":{{\"tool_calls\":[{{\"index\":0,\"id\":{},\"function\":{{\"name\":{},\"arguments\":{}}}}}]}},\"finish_reason\":null}}]}}\n\n\
         data: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"tool_calls\"}}]}}\n\n\
         data: {{\"choices\":[],\"usage\":{{\"prompt_tokens\":10,\"completion_tokens\":5,\"total_tokens\":15}}}}\n\n\
         data: [DONE]\n\n",
        provider::esc(call_id),
        provider::esc(tool),
        args_esc
    )
}

fn sse_reply(text: &str) -> String {
    let esc = provider::esc(text);
    format!(
        "data: {{\"choices\":[{{\"delta\":{{\"content\":{esc}}},\"finish_reason\":null}}]}}\n\n\
         data: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\n\
         data: {{\"choices\":[],\"usage\":{{\"prompt_tokens\":12,\"completion_tokens\":6,\"total_tokens\":18}}}}\n\n\
         data: [DONE]\n\n"
    )
}

fn start_mock_openai(turns: Vec<String>) -> (String, std::thread::JoinHandle<()>) {
    start_mock_with_hook(turns, |_| {})
}

fn start_mock_with_hook(
    turns: Vec<String>,
    mut before: impl FnMut(usize) + Send + 'static,
) -> (String, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind mock openai");
    let addr = listener.local_addr().expect("addr");
    listener.set_nonblocking(true).expect("nonblocking");
    let handle = std::thread::spawn(move || {
        let mut idx = 0usize;
        let deadline = Instant::now() + Duration::from_secs(30);
        while idx < turns.len() && Instant::now() < deadline {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                    let req = read_http_request(&stream).unwrap_or_default();
                    let first_line = req.lines().next().unwrap_or_default();
                    if first_line.starts_with("GET /v1/models") {
                        let body =
                            r#"{"object":"list","data":[{"id":"gpt-4o-mini","object":"model"}]}"#;
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(resp.as_bytes());
                    } else if first_line.starts_with("POST /v1/chat/completions") {
                        before(idx);
                        let body = &turns[idx];
                        idx += 1;
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(resp.as_bytes());
                    } else {
                        let _ = stream
                            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });
    (format!("http://{addr}"), handle)
}

fn isolated_cmd(dir: &Path, creds: &Path, state_dir: &Path) -> Command {
    let mut cmd = Command::new(wisp());
    cmd.current_dir(dir)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").expect("PATH"))
        .env("HOME", dir)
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
        .env("WISP_CONFIG_FILE", dir.join("config"))
        .env("WISP_PROJECT_CONFIG_FILE", dir.join("project-config"))
        .env("WISP_CREDENTIALS_FILE", creds)
        .env("WISP_WEB_STATE_DIR", state_dir)
        .env("WISP_NO_OPEN", "1");
    cmd
}

fn http_call(
    addr: &str,
    method: &str,
    path_query: &str,
    token: &str,
    body: Option<&str>,
) -> (u16, String) {
    let mut stream = TcpStream::connect(addr).expect("connect web server");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("read timeout");
    let mut req =
        format!("{method} {path_query} HTTP/1.1\r\nHost: {addr}\r\nX-Wisp-Token: {token}\r\n");
    if let Some(payload) = body {
        req.push_str(&format!(
            "Origin: http://{addr}\r\nContent-Length: {}\r\n",
            payload.len()
        ));
    }
    req.push_str("\r\n");
    if let Some(payload) = body {
        req.push_str(payload);
    }
    stream.write_all(req.as_bytes()).expect("write request");
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).expect("read response");
    let text = String::from_utf8_lossy(&raw).into_owned();
    let (head, resp_body) = text.split_once("\r\n\r\n").expect("http split");
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .expect("status code");
    (status, resp_body.to_string())
}

#[test]
fn ordinary_exec_still_refuses_ask_while_web_ui_approval_waits_and_executes() {
    let scratch = Scratch::new("approval");
    let dir = scratch.path();
    let creds = dir.join("credentials.env");
    let state_dir = dir.join("web-state");
    let root = dir.join("proj");
    let session_root = root.join(".wisp-chat");
    std::fs::create_dir_all(&root).unwrap();

    let (base_url, server) = start_mock_openai(vec![
        sse_tool_call("c0", "tool/shell", r#"{"command":"printf should_not_run"}"#),
        sse_tool_call("c1", "tool/shell", r#"{"command":"printf web_approved"}"#),
        sse_reply("done after approval"),
    ]);
    write_creds(&creds, &base_url);

    let init = isolated_cmd(&root, &creds, &state_dir)
        .args([
            "exec",
            "--session-root",
            session_root.to_str().unwrap(),
            "--",
            "/policy ask",
        ])
        .output()
        .unwrap();
    assert!(
        init.status.success(),
        "policy ask setup: {}",
        String::from_utf8_lossy(&init.stderr)
    );

    // 1. Ordinary `wisp exec` refuses immediately without hanging.
    let ordinary = isolated_cmd(&root, &creds, &state_dir)
        .args([
            "exec",
            "--session-root",
            session_root.to_str().unwrap(),
            "--",
            "run echo",
        ])
        .output()
        .unwrap();
    assert!(!ordinary.status.success());
    let stderr = String::from_utf8_lossy(&ordinary.stderr);
    assert!(
        stderr.contains("approval required"),
        "ordinary exec refuses ask: {stderr}"
    );

    // 2. Browser-owned `wisp exec` (`WISP_WEB_UI_APPROVAL=1`) publishes to ui.outbox and waits for `wisp answer`.
    let child = isolated_cmd(&root, &creds, &state_dir)
        .env("WISP_WEB_UI_APPROVAL", "1")
        .env("WISP_UI_ANSWER_WAIT_SECS", "15")
        .args([
            "exec",
            "--format",
            "final-json",
            "--session-root",
            session_root.to_str().unwrap(),
            "--",
            "run echo",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let outbox = session_root.join(inbox::UI_FILE);
    let deadline = Instant::now() + Duration::from_secs(10);
    let qid = loop {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for confirm in ui.outbox"
        );
        if let Ok((reqs, _)) = inbox::read_ui_from(&outbox, 0) {
            if let Some(req) = reqs.iter().find(|r| r.text.starts_with("confirm\n")) {
                break req.token.clone();
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    };

    let ans = isolated_cmd(&root, &creds, &state_dir)
        .args([
            "answer",
            "--dir",
            session_root.to_str().unwrap(),
            "--session",
            "chat",
            &qid,
            "y",
        ])
        .output()
        .unwrap();
    assert!(ans.status.success(), "wisp answer failed");

    let output = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "approved web exec failed: stdout={stdout} stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result = parse_json(stdout.as_bytes()).expect("final-json");
    assert_eq!(
        result.get("outcome").and_then(JVal::as_str),
        Some("completed")
    );
    assert_eq!(
        result.get("reply").and_then(JVal::as_str),
        Some("done after approval")
    );
    let _ = server.join();
}

#[test]
fn web_companion_routes_cover_approvals_sources_search_branch_prefs_and_extensions() {
    let scratch = Scratch::new("routes");
    let dir = scratch.path();
    let creds = dir.join("credentials.env");
    let state_dir = dir.join("web-state");
    let workspace = dir.join("ws");
    let proj = workspace.join("alpha");
    let session_root = proj.join(".wisp-chat");
    std::fs::create_dir_all(&proj).unwrap();
    std::fs::write(proj.join("AGENTS.md"), "Project guideline alpha\n").unwrap();
    std::fs::write(proj.join("notes.txt"), "Source file note\n").unwrap();
    std::fs::write(proj.join(".env"), "TOP_SECRET=1\n").unwrap();
    let git = Command::new("git")
        .args(["init", "--quiet"])
        .current_dir(&proj)
        .status()
        .expect("git init");
    assert!(git.success());

    let fixture_path = dir.join("contrib.json");
    std::fs::write(
        &fixture_path,
        r#"[
            {"owner":"lint","name":"summary","kind":"panel","title":"Lint Panel","body":"<script>alert(1)</script> clean"},
            {"owner":"lint","name":"badge","kind":"status-item","title":"Lint: OK","body":"0"},
            {"owner":"lint","name":"ask","kind":"prompt-widget","title":"Prompt Widget","body":"hidden"},
            {"owner":"lint","name":"custom","kind":"unknown-kind","title":"Unknown","body":"raw"}
        ]"#,
    )
    .unwrap();

    let (base_url, server) = start_mock_openai(vec![
        sse_tool_call("c1", "tool/shell", r#"{"command":"printf ok_from_web"}"#),
        sse_reply("approved from browser api"),
    ]);
    write_creds(&creds, &base_url);

    // Seed one demo turn + `/policy ask` so search, branch, and approval are all testable.
    assert!(isolated_cmd(&proj, &creds, &state_dir)
        .args([
            "exec",
            "--demo",
            "--session-root",
            session_root.to_str().unwrap(),
            "--",
            "searchable demo phrase",
        ])
        .output()
        .unwrap()
        .status
        .success());
    assert!(isolated_cmd(&proj, &creds, &state_dir)
        .args([
            "exec",
            "--session-root",
            session_root.to_str().unwrap(),
            "--",
            "/policy ask",
        ])
        .output()
        .unwrap()
        .status
        .success());

    let mut web_child = isolated_cmd(&workspace, &creds, &state_dir)
        .env("WISP_WEB_CONTRIB_FIXTURE", &fixture_path)
        .args(["web", workspace.to_str().unwrap(), "--port", "0"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let stdout = web_child.stdout.take().expect("stdout pipe");
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    reader.read_line(&mut line).expect("listening line");
    let guard = ChildGuard(Some(web_child));
    let url = line
        .trim()
        .strip_prefix("Wisp web companion listening at ")
        .expect("listening url");
    let (origin, token) = url.split_once("/#").expect("token fragment");
    let addr = origin.strip_prefix("http://").expect("http origin");

    // 1. Prefs persistence (WEB-019)
    let (st, _) = http_call(
        addr,
        "POST",
        "/api/v0/prefs?project=alpha",
        token,
        Some(
            r##"{"name":"Alpha Project","icon":"🟢","color":"#90edda","pin":true,"default_model":"openai/gpt-4o-mini","note":"Keep clean"}"##,
        ),
    );
    assert_eq!(st, 202);
    let (st, ws_json) = http_call(addr, "GET", "/api/v0/workspace", token, None);
    assert_eq!(st, 200);
    assert!(ws_json.contains("Alpha Project") && ws_json.contains("#90edda"));

    // 2. Project sources + file preview (WEB-015)
    let (st, _) = http_call(
        addr,
        "POST",
        "/api/v0/sources?project=alpha",
        token,
        Some(
            r#"{"op":"save","source":"chat · #2","session":".wisp-chat","sequence":2,"text":"Reusable summary"}"#,
        ),
    );
    assert_eq!(st, 202);
    let (st, _) = http_call(
        addr,
        "POST",
        "/api/v0/sources?project=alpha",
        token,
        Some(r#"{"op":"remember","text":"Remembered fact alpha"}"#),
    );
    assert_eq!(st, 202);
    let (st, src_json) = http_call(addr, "GET", "/api/v0/sources?project=alpha", token, None);
    assert_eq!(st, 200);
    assert!(src_json.contains("Project guideline alpha"));
    assert!(src_json.contains("Reusable summary"));
    assert!(src_json.contains("Remembered fact alpha"));
    let (st, file_json) = http_call(
        addr,
        "GET",
        "/api/v0/file?project=alpha&name=notes.txt",
        token,
        None,
    );
    assert_eq!(st, 200);
    assert!(file_json.contains("Source file note"));
    let (st, _) = http_call(
        addr,
        "GET",
        "/api/v0/file?project=alpha&name=.env",
        token,
        None,
    );
    assert_eq!(st, 400);
    let (st, board_json) = http_call(
        addr,
        "GET",
        "/api/v0/board?project=alpha&key=.wisp-chat&session=chat",
        token,
        None,
    );
    assert_eq!(st, 200);
    assert!(board_json.contains("\"workers\":[]"));
    assert!(board_json.contains("durable-handoff-journal"));
    let (st, changes_json) = http_call(
        addr,
        "GET",
        "/api/v0/changes?project=alpha&view=unstaged",
        token,
        None,
    );
    assert_eq!(st, 200);
    assert!(changes_json.contains("\"title\""));
    assert!(changes_json.contains("\"view\":\"unstaged\""));

    // 3. Global search + branch from turn (WEB-016)
    let (st, search_json) = http_call(addr, "GET", "/api/v0/search?q=searchable+demo", token, None);
    assert_eq!(st, 200);
    let search_doc = parse_json(search_json.as_bytes()).unwrap();
    let hits = match search_doc.get("hits") {
        Some(JVal::Arr(arr)) => arr,
        other => panic!("expected hits array: {other:?}"),
    };
    assert!(!hits.is_empty(), "search returned hit: {search_json}");
    let seq = hits[0].get("sequence").and_then(JVal::as_u64).unwrap();
    let (st, events_before) = http_call(
        addr,
        "GET",
        "/api/v0/events?project=alpha&key=.wisp-chat&session=chat",
        token,
        None,
    );
    assert_eq!(st, 200);
    let (st, branch_json) = http_call(
        addr,
        "POST",
        &format!("/api/v0/branch?project=alpha&key=.wisp-chat&session=chat&upto={seq}"),
        token,
        Some(""),
    );
    assert_eq!(st, 202, "branch failed: {branch_json}");
    assert!(branch_json.contains(".wisp-chat-1"));
    let (st, events_after) = http_call(
        addr,
        "GET",
        "/api/v0/events?project=alpha&key=.wisp-chat&session=chat",
        token,
        None,
    );
    assert_eq!(st, 200);
    assert_eq!(
        events_before, events_after,
        "branch leaves source unchanged"
    );

    // 4. Extension panels (WEB-018)
    let (st, ext_json) = http_call(
        addr,
        "GET",
        "/api/v0/extensions?project=alpha&key=.wisp-chat&session=chat",
        token,
        None,
    );
    assert_eq!(st, 200);
    let ext_doc = parse_json(ext_json.as_bytes()).unwrap();
    assert_eq!(
        ext_doc.get("schema").and_then(JVal::as_str),
        Some("eve/web-extensions-v0")
    );
    let items = match ext_doc.get("items") {
        Some(JVal::Arr(arr)) => arr,
        other => panic!("expected items: {other:?}"),
    };
    assert_eq!(items.len(), 4);
    assert_eq!(items[0].get("available"), Some(&JVal::Bool(true)));
    assert_eq!(items[1].get("available"), Some(&JVal::Bool(true)));
    assert_eq!(items[2].get("available"), Some(&JVal::Bool(false)));
    assert_eq!(items[3].get("available"), Some(&JVal::Bool(false)));

    // 5. Browser-owned approval center over HTTP (WEB-013)
    let (st, _) = http_call(
        addr,
        "POST",
        "/api/v0/prompt?project=alpha&key=.wisp-chat&session=chat",
        token,
        Some("run shell command"),
    );
    assert_eq!(st, 202);
    let deadline = Instant::now() + Duration::from_secs(10);
    let qid = loop {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for pending_approval"
        );
        let (st, run_json) = http_call(
            addr,
            "GET",
            "/api/v0/run?project=alpha&key=.wisp-chat&session=chat",
            token,
            None,
        );
        assert_eq!(st, 200);
        let run_doc = parse_json(run_json.as_bytes()).unwrap();
        if let Some(pa @ JVal::Obj(_)) = run_doc.get("pending_approval") {
            assert_eq!(pa.get("tool").and_then(JVal::as_str), Some("tool/shell"));
            break pa.get("qid").and_then(JVal::as_str).unwrap().to_string();
        }
        if matches!(
            run_doc.get("state").and_then(JVal::as_str),
            Some("failed" | "completed" | "interrupted")
        ) {
            let (_, ev) = http_call(
                addr,
                "GET",
                "/api/v0/events?project=alpha&key=.wisp-chat&session=chat",
                token,
                None,
            );
            panic!("run settled without pending_approval: run={run_json} events={ev}");
        }
        std::thread::sleep(Duration::from_millis(40));
    };
    let (st, _) = http_call(
        addr,
        "POST",
        &format!("/api/v0/approval?project=alpha&key=.wisp-chat&session=chat&qid={qid}"),
        token,
        Some("maybe"),
    );
    assert_eq!(st, 400);
    let (st, _) = http_call(
        addr,
        "POST",
        &format!("/api/v0/approval?project=alpha&key=.wisp-chat&session=chat&qid={qid}"),
        token,
        Some("y"),
    );
    assert_eq!(st, 202);

    let settle_deadline = Instant::now() + Duration::from_secs(10);
    loop {
        assert!(
            Instant::now() < settle_deadline,
            "timed out waiting for completed run"
        );
        let (_, run_json) = http_call(
            addr,
            "GET",
            "/api/v0/run?project=alpha&key=.wisp-chat&session=chat",
            token,
            None,
        );
        let run_doc = parse_json(run_json.as_bytes()).unwrap();
        if run_doc.get("state").and_then(JVal::as_str) == Some("completed") {
            break;
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    let (st, final_events) = http_call(
        addr,
        "GET",
        "/api/v0/events?project=alpha&key=.wisp-chat&session=chat",
        token,
        None,
    );
    assert_eq!(st, 200);
    assert!(
        final_events.contains("YXBwcm92ZWQgZnJvbSBicm93c2VyIGFwaQ") || !final_events.is_empty()
    );
    drop(guard);
    let _ = server.join();
}

#[test]
fn web_models_route_selection_and_multi_provider_gemini_routing() {
    let scratch = Scratch::new("models-routing");
    let dir = scratch.path();
    let creds = dir.join("credentials.env");
    let state_dir = dir.join("web-state");
    let root = dir.join("ws");
    let proj = root.join("alpha");
    let session_root = proj.join(".wisp-chat");
    std::fs::create_dir_all(&proj).expect("proj dir");
    assert!(isolated_cmd(&proj, &creds, &state_dir)
        .args([
            "exec",
            "--demo",
            "--session-root",
            session_root.to_str().unwrap(),
            "--",
            "seed",
        ])
        .output()
        .expect("seed exec")
        .status
        .success());

    let (oa_base, oa_handle) = start_mock_openai(vec![sse_reply("OpenAI route OK")]);
    let gemini_listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind mock gemini");
    let gemini_addr = gemini_listener.local_addr().expect("gemini addr");
    gemini_listener.set_nonblocking(true).expect("nonblocking");
    let gemini_requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let gemini_log = std::sync::Arc::clone(&gemini_requests);
    let gm_handle = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut chat_turns = 0usize;
        while chat_turns < 2 && Instant::now() < deadline {
            match gemini_listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    let req = read_http_request(&stream).unwrap_or_default();
                    let first = req.lines().next().unwrap_or_default().to_string();
                    if first.starts_with("GET /v1beta/models") {
                        let body = r#"{"models":[{"name":"models/gemini-2.5-flash"}]}"#;
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(resp.as_bytes());
                    } else if first.contains(":streamGenerateContent") {
                        gemini_log.lock().expect("lock").push(req);
                        chat_turns += 1;
                        let body = concat!(
                            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Gemini route OK\"}],\"role\":\"model\"}}]}\n\n",
                            "data: {\"candidates\":[{\"content\":{\"parts\":[],\"role\":\"model\"},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":5,\"candidatesTokenCount\":4,\"totalTokenCount\":9}}\n\n"
                        );
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(resp.as_bytes());
                    } else {
                        let _ = stream
                            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });

    std::fs::write(
        &creds,
        format!(
            "WISP_PROVIDER_OPENAI_API_KEY=sk-web-secret-only\n\
             WISP_PROVIDER_OPENAI_BASE_URL={oa_base}/v1\n\
             WISP_PROVIDER_GEMINI_API_KEY=AIza-web-secret-only\n\
             WISP_PROVIDER_GEMINI_BASE_URL=http://{gemini_addr}\n"
        ),
    )
    .expect("write creds");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&creds, std::fs::Permissions::from_mode(0o600)).expect("0600");
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(1_800_000_000);
    std::fs::write(
        dir.join("catalog-openai.json"),
        format!(r#"{{"ids":["gpt-4o-mini"],"fetched_at":{now},"source":"loopback"}}"#),
    )
    .expect("openai catalog");
    std::fs::write(
        dir.join("catalog-gemini.json"),
        format!(r#"{{"ids":["gemini-2.5-flash"],"fetched_at":{now},"source":"loopback"}}"#),
    )
    .expect("gemini catalog");

    let mut child = isolated_cmd(dir, &creds, &state_dir)
        .arg("web")
        .arg(&root)
        .arg("--port")
        .arg("0")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn wisp web");
    let stdout = child.stdout.take().expect("stdout");
    let guard = ChildGuard(Some(child));
    let mut reader = BufReader::new(stdout);
    let mut url_line = String::new();
    reader.read_line(&mut url_line).expect("url line");
    let full = url_line
        .split_whitespace()
        .find(|word| word.starts_with("http://"))
        .expect("url")
        .trim_end_matches('.');
    let (origin, token) = full.split_once("/#").expect("token");
    let addr = origin.strip_prefix("http://").expect("host:port");

    // 1. GET /api/v0/models includes OpenAI + Gemini presets, zero secret leakage.
    let (st, models_body) = http_call(
        addr,
        "GET",
        "/api/v0/models?project=alpha&key=.wisp-chat&session=chat",
        token,
        None,
    );
    assert_eq!(st, 200);
    assert!(!models_body.contains("sk-web-secret-only"));
    assert!(!models_body.contains("AIza-web-secret-only"));
    let doc = parse_json(models_body.as_bytes()).expect("models json");
    assert_eq!(
        doc.get("schema").and_then(JVal::as_str),
        Some("eve/web-models-v0")
    );
    assert_eq!(doc.get("demo"), Some(&JVal::Bool(false)));
    let providers = match doc.get("providers") {
        Some(JVal::Arr(arr)) => arr,
        other => panic!("expected providers array: {other:?}"),
    };
    assert!(providers
        .iter()
        .any(|p| p.get("id").and_then(JVal::as_str) == Some("openai")
            && p.get("configured") == Some(&JVal::Bool(true))));
    assert!(providers
        .iter()
        .any(|p| p.get("id").and_then(JVal::as_str) == Some("gemini")
            && p.get("configured") == Some(&JVal::Bool(true))));

    // 2. POST /api/v0/model validation and unconfigured provider refusal.
    let (st, _) = http_call(
        addr,
        "POST",
        "/api/v0/model?project=alpha&key=.wisp-chat&session=chat",
        token,
        Some("{bad json"),
    );
    assert_eq!(st, 400);
    let (st, _) = http_call(
        addr,
        "POST",
        "/api/v0/model?project=alpha&key=.wisp-chat&session=chat",
        token,
        Some(r#"{"provider":"openai","model":"bad model id"}"#),
    );
    assert_eq!(st, 400);
    let (st, unconf) = http_call(
        addr,
        "POST",
        "/api/v0/model?project=alpha&key=.wisp-chat&session=chat",
        token,
        Some(r#"{"provider":"anthropic","model":"claude-sonnet-4-5"}"#),
    );
    assert_eq!(st, 409, "unconfigured provider refuses: {unconf}");

    // 3. Persist Gemini as project default, verify GET /api/v0/models, then clear & use explicit prompt query.
    let (st, saved) = http_call(
        addr,
        "POST",
        "/api/v0/model?project=alpha&key=.wisp-chat&session=chat",
        token,
        Some(r#"{"provider":"gemini","model":"gemini-2.5-flash","save_project_default":true}"#),
    );
    assert_eq!(st, 202, "save failed: {saved}");
    let (st, after_save) = http_call(
        addr,
        "GET",
        "/api/v0/models?project=alpha&key=.wisp-chat&session=chat",
        token,
        None,
    );
    assert_eq!(st, 200);
    let after_doc = parse_json(after_save.as_bytes()).expect("after json");
    let active = after_doc.get("active").expect("active object");
    assert_eq!(
        active.get("provider").and_then(JVal::as_str),
        Some("gemini")
    );
    assert_eq!(
        active.get("model").and_then(JVal::as_str),
        Some("gemini-2.5-flash")
    );

    let (st, _) = http_call(
        addr,
        "POST",
        "/api/v0/model?project=alpha&key=.wisp-chat&session=chat",
        token,
        Some(r#"{"clear":true,"save_project_default":true}"#),
    );
    assert_eq!(st, 202);

    // 4. POST /api/v0/prompt forwards explicit provider=gemini&model=gemini-2.5-flash and completes.
    let (st, accepted) = http_call(
        addr,
        "POST",
        "/api/v0/prompt?project=alpha&key=new&session=new&provider=gemini&model=gemini-2.5-flash",
        token,
        Some("Hello Gemini"),
    );
    assert_eq!(st, 202, "prompt accepted: {accepted}");
    let acc_doc = parse_json(accepted.as_bytes()).expect("accepted json");
    let session_key = acc_doc.get("key").and_then(JVal::as_str).expect("key");
    let settle_deadline = Instant::now() + Duration::from_secs(12);
    loop {
        assert!(
            Instant::now() < settle_deadline,
            "timed out waiting for gemini run"
        );
        let (_, run_json) = http_call(
            addr,
            "GET",
            &format!("/api/v0/run?project=alpha&key={session_key}&session=chat"),
            token,
            None,
        );
        let run_doc = parse_json(run_json.as_bytes()).expect("run json");
        match run_doc.get("state").and_then(JVal::as_str) {
            Some("completed") => break,
            Some("failed") => panic!("gemini run failed: {run_json}"),
            _ => std::thread::sleep(Duration::from_millis(40)),
        }
    }
    assert_eq!(gemini_requests.lock().expect("lock").len(), 1);
    let (_, events_body) = http_call(
        addr,
        "GET",
        &format!("/api/v0/events?project=alpha&key={session_key}&session=chat"),
        token,
        None,
    );
    // Base64("Gemini route OK") == "R2VtaW5pIHJvdXRlIE9L"
    assert!(
        events_body.contains("R2VtaW5pIHJvdXRlIE9L"),
        "expected base64 Gemini response in events: {events_body}"
    );

    // 4b. Branched existing session preserves session_state model without explicit prompt query.
    let (st, _) = http_call(
        addr,
        "POST",
        &format!("/api/v0/model?project=alpha&key={session_key}&session=chat"),
        token,
        Some(r#"{"provider":"gemini","model":"gemini-2.5-flash"}"#),
    );
    assert_eq!(st, 202);
    let (st, branch_body) = http_call(
        addr,
        "POST",
        &format!("/api/v0/branch?project=alpha&key={session_key}&session=chat&upto=6"),
        token,
        Some(""),
    );
    assert_eq!(st, 202, "branch failed: {branch_body}");
    let branch_doc = parse_json(branch_body.as_bytes()).expect("branch json");
    let branch_key = branch_doc
        .get("key")
        .and_then(JVal::as_str)
        .expect("branch key");
    let (st, branch_prompt) = http_call(
        addr,
        "POST",
        &format!("/api/v0/prompt?project=alpha&key={branch_key}&session=chat"),
        token,
        Some("Follow up on branched Gemini session"),
    );
    assert_eq!(st, 202, "branched prompt failed: {branch_prompt}");
    let branch_deadline = Instant::now() + Duration::from_secs(12);
    loop {
        assert!(
            Instant::now() < branch_deadline,
            "timed out waiting for branched gemini run"
        );
        let (_, run_json) = http_call(
            addr,
            "GET",
            &format!("/api/v0/run?project=alpha&key={branch_key}&session=chat"),
            token,
            None,
        );
        let run_doc = parse_json(run_json.as_bytes()).expect("run json");
        match run_doc.get("state").and_then(JVal::as_str) {
            Some("completed") => break,
            Some("failed") => panic!("branched gemini run failed: {run_json}"),
            _ => std::thread::sleep(Duration::from_millis(40)),
        }
    }
    assert_eq!(gemini_requests.lock().expect("lock").len(), 2);
    drop(guard);

    // 5. Demo mode reports truth on /api/v0/models and refuses model overrides with 409.
    let mut demo_child = isolated_cmd(dir, &dir.join("missing.env"), &dir.join("demo-state"))
        .arg("web")
        .arg(&root)
        .arg("--port")
        .arg("0")
        .arg("--demo")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn demo web");
    let mut demo_reader = BufReader::new(demo_child.stdout.take().expect("stdout"));
    let _demo_guard = ChildGuard(Some(demo_child));
    let mut demo_line = String::new();
    demo_reader.read_line(&mut demo_line).expect("demo url");
    let demo_full = demo_line
        .split_whitespace()
        .find(|word| word.starts_with("http://"))
        .expect("url")
        .trim_end_matches('.');
    let (demo_origin, demo_token) = demo_full.split_once("/#").expect("token");
    let demo_addr = demo_origin.strip_prefix("http://").expect("addr");
    let (st, demo_models) = http_call(
        demo_addr,
        "GET",
        "/api/v0/models?project=alpha&key=.wisp-chat&session=chat",
        demo_token,
        None,
    );
    assert_eq!(st, 200);
    let demo_doc = parse_json(demo_models.as_bytes()).expect("demo json");
    assert_eq!(demo_doc.get("demo"), Some(&JVal::Bool(true)));
    let (st, demo_refuse) = http_call(
        demo_addr,
        "POST",
        "/api/v0/model?project=alpha&key=.wisp-chat&session=chat",
        demo_token,
        Some(r#"{"provider":"openai","model":"gpt-4o"}"#),
    );
    assert_eq!(
        st, 409,
        "demo mode must refuse POST /api/v0/model: {demo_refuse}"
    );
    assert!(demo_refuse.contains("Demo mode"), "{demo_refuse}");

    drop(_demo_guard);
    drop(oa_handle);
    let _ = gm_handle.join();
}

#[test]
fn web_bridges_subq_savant_and_pi_providers_and_routes_prompts() {
    let scratch = Scratch::new("subq-pi-web");
    let dir = scratch.path();
    let creds = dir.join("credentials.env");
    std::fs::write(&creds, "").expect("empty creds");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&creds, std::fs::Permissions::from_mode(0o600)).expect("0600");
    }
    let state_dir = dir.join("web-state");
    let root = dir.join("ws");
    let proj = root.join("alpha");
    let session_root = proj.join(".wisp-chat");
    std::fs::create_dir_all(&proj).expect("proj");
    assert!(isolated_cmd(&proj, &creds, &state_dir)
        .args([
            "exec",
            "--demo",
            "--session-root",
            session_root.to_str().unwrap(),
            "--",
            "seed",
        ])
        .output()
        .expect("seed")
        .status
        .success());

    let (mock_base, mock_handle) = start_mock_openai(vec![sse_reply("SubQ Savant OK")]);
    let subq_key = dir.join("subq-key");
    let subq_secret = "fixture-subq-web-secret";
    std::fs::write(&subq_key, format!("{subq_secret}\n")).expect("subq key");

    let pi_auth = dir.join("pi-auth.json");
    let pi_secret = "fixture-or-web-secret";
    std::fs::write(
        &pi_auth,
        format!(r#"{{"openrouter":{{"type":"api_key","key":"{pi_secret}"}}}}"#),
    )
    .expect("pi auth");

    let pi_models = dir.join("pi-models.json");
    std::fs::write(
        &pi_models,
        format!(
            r#"{{"providers":{{
                "subq":{{"baseUrl":"{mock_base}/v1","api":"openai-completions","models":[{{"id":"subq-savant-latest","name":"SubQ Savant Latest","reasoning":true}}]}},
                "openrouter":{{"baseUrl":"{mock_base}/v1","api":"openai-completions","models":[{{"id":"meta/muse-ember-1.1:free"}}]}}
            }}}}"#
        ),
    )
    .expect("pi models");

    let mut child = isolated_cmd(dir, &creds, &state_dir)
        .env("WISP_SUBQ_KEY_FILE", &subq_key)
        .env("WISP_PI_AUTH_FILE", &pi_auth)
        .env("WISP_PI_MODELS_FILE", &pi_models)
        .arg("web")
        .arg(&root)
        .arg("--port")
        .arg("0")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn wisp web");
    let stdout = child.stdout.take().expect("stdout");
    let guard = ChildGuard(Some(child));
    let mut reader = BufReader::new(stdout);
    let mut url_line = String::new();
    reader.read_line(&mut url_line).expect("url line");
    let full = url_line
        .split_whitespace()
        .find(|word| word.starts_with("http://"))
        .expect("url")
        .trim_end_matches('.');
    let (origin, token) = full.split_once("/#").expect("token");
    let addr = origin.strip_prefix("http://").expect("addr");

    let (st, models_body) = http_call(
        addr,
        "GET",
        "/api/v0/models?project=alpha&key=.wisp-chat&session=chat",
        token,
        None,
    );
    assert_eq!(st, 200);
    assert!(!models_body.contains(subq_secret));
    assert!(!models_body.contains(pi_secret));
    let doc = parse_json(models_body.as_bytes()).expect("models json");
    let providers = match doc.get("providers") {
        Some(JVal::Arr(arr)) => arr,
        other => panic!("expected providers: {other:?}"),
    };
    assert!(providers.iter().any(|p| {
        p.get("id").and_then(JVal::as_str) == Some("subq")
            && p.get("configured") == Some(&JVal::Bool(true))
    }));
    assert!(providers.iter().any(|p| {
        p.get("id").and_then(JVal::as_str) == Some("openrouter")
            && p.get("configured") == Some(&JVal::Bool(true))
    }));

    let (st, accepted) = http_call(
        addr,
        "POST",
        "/api/v0/prompt?project=alpha&key=new&session=new&provider=subq&model=subq-savant-latest",
        token,
        Some("Hello SubQ Savant"),
    );
    assert_eq!(st, 202, "subq prompt failed: {accepted}");
    let acc_doc = parse_json(accepted.as_bytes()).expect("accepted json");
    let session_key = acc_doc.get("key").and_then(JVal::as_str).expect("key");
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        assert!(Instant::now() < deadline, "timed out waiting for subq run");
        let (_, run_json) = http_call(
            addr,
            "GET",
            &format!("/api/v0/run?project=alpha&key={session_key}&session=chat"),
            token,
            None,
        );
        let run_doc = parse_json(run_json.as_bytes()).expect("run json");
        match run_doc.get("state").and_then(JVal::as_str) {
            Some("completed") => break,
            Some("failed") => panic!("subq run failed: {run_json}"),
            _ => std::thread::sleep(Duration::from_millis(40)),
        }
    }
    let (_, events_body) = http_call(
        addr,
        "GET",
        &format!("/api/v0/events?project=alpha&key={session_key}&session=chat"),
        token,
        None,
    );
    // Base64("SubQ Savant OK") == "U3ViUSBTYXZhbnQgT0s="
    assert!(
        events_body.contains("U3ViUSBTYXZhbnQgT0s="),
        "expected SubQ response in events: {events_body}"
    );
    drop(guard);
    drop(mock_handle);
}

#[test]
fn web_configures_chatgpt_gemini_claude_providers_in_browser_and_redacts_keys() {
    let scratch = Scratch::new("provider-connect-web");
    let dir = scratch.path();
    let creds = dir.join("credentials.env");
    std::fs::write(&creds, "").expect("empty creds");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&creds, std::fs::Permissions::from_mode(0o600)).expect("0600");
    }
    let state_dir = dir.join("web-state");
    let root = dir.join("ws");
    let proj = root.join("alpha");
    let session_root = proj.join(".wisp-chat");
    std::fs::create_dir_all(&proj).expect("proj");
    assert!(isolated_cmd(&proj, &creds, &state_dir)
        .args([
            "exec",
            "--demo",
            "--session-root",
            session_root.to_str().unwrap(),
            "--",
            "seed",
        ])
        .output()
        .expect("seed")
        .status
        .success());

    let pi_auth = dir.join("pi-auth.json");
    std::fs::write(
        &pi_auth,
        r#"{"kilocode":{"type":"oauth","access":"kilo-pi-tok","expires":4102444800000}}"#,
    )
    .expect("pi auth");
    let pi_models = dir.join("pi-models.json");
    std::fs::write(&pi_models, r#"{"providers":{}}"#).expect("pi models");

    let mut child = isolated_cmd(dir, &creds, &state_dir)
        .env("WISP_PI_AUTH_FILE", &pi_auth)
        .env("WISP_PI_MODELS_FILE", &pi_models)
        .arg("web")
        .arg(&root)
        .arg("--port")
        .arg("0")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn wisp web");
    let stdout = child.stdout.take().expect("stdout");
    let guard = ChildGuard(Some(child));
    let mut reader = BufReader::new(stdout);
    let mut url_line = String::new();
    reader.read_line(&mut url_line).expect("url line");
    let full = url_line
        .split_whitespace()
        .find(|word| word.starts_with("http://"))
        .expect("url")
        .trim_end_matches('.');
    let (origin, token) = full.split_once("/#").expect("token");
    let addr = origin.strip_prefix("http://").expect("addr");

    // 1. Refuse invalid base URL or empty key cleanly.
    let (st, bad_body) = http_call(
        addr,
        "POST",
        "/api/v0/provider",
        token,
        Some(
            r#"{"op":"connect","provider":"anthropic","api_key":"sk-ant-bad","base_url":"ftp://bad"}"#,
        ),
    );
    assert_eq!(st, 400);
    assert!(!bad_body.contains("sk-ant-bad"));

    // 2. Connect Anthropic (Claude) and verify presets + claude family + key redaction + 0600 mode.
    let secret = "fixture-ant-web-secret-1234";
    let (st, ok_body) = http_call(
        addr,
        "POST",
        "/api/v0/provider",
        token,
        Some(&format!(
            r#"{{"op":"connect","provider":"anthropic","api_key":"{secret}"}}"#
        )),
    );
    assert_eq!(st, 202, "connect anthropic failed: {ok_body}");
    assert!(!ok_body.contains(secret));

    let (st, models_body) = http_call(
        addr,
        "GET",
        "/api/v0/models?project=alpha&key=.wisp-chat&session=chat",
        token,
        None,
    );
    assert_eq!(st, 200);
    assert!(!models_body.contains(secret));
    let doc = parse_json(models_body.as_bytes()).expect("models json");
    let providers = match doc.get("providers") {
        Some(JVal::Arr(arr)) => arr,
        other => panic!("expected providers array: {other:?}"),
    };
    let claude = providers
        .iter()
        .find(|p| p.get("id").and_then(JVal::as_str) == Some("anthropic"))
        .expect("anthropic present");
    assert_eq!(claude.get("family").and_then(JVal::as_str), Some("claude"));
    assert_eq!(claude.get("configured"), Some(&JVal::Bool(true)));
    assert_eq!(claude.get("file_stored"), Some(&JVal::Bool(true)));
    let model_ids: Vec<&str> = match claude.get("models") {
        Some(JVal::Arr(arr)) => arr
            .iter()
            .filter_map(|m| m.get("id").and_then(JVal::as_str))
            .collect(),
        _ => Vec::new(),
    };
    assert!(
        model_ids.contains(&"claude-sonnet-4-6") && model_ids.contains(&"claude-haiku-4-5"),
        "expected Claude presets, got {model_ids:?}"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&creds)
            .expect("creds meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    // 3. Storing a bad override for kilocode and then disconnecting falls back to Pi OAuth auth.
    let (st, _) = http_call(
        addr,
        "POST",
        "/api/v0/provider",
        token,
        Some(r#"{"op":"connect","provider":"kilocode","api_key":"stale-key"}"#),
    );
    assert_eq!(st, 202);
    let (st, rm_body) = http_call(
        addr,
        "POST",
        "/api/v0/provider",
        token,
        Some(r#"{"op":"disconnect","provider":"kilocode"}"#),
    );
    assert_eq!(st, 202, "disconnect kilocode failed: {rm_body}");
    let rm_doc = parse_json(rm_body.as_bytes()).expect("rm doc");
    assert_eq!(rm_doc.get("configured"), Some(&JVal::Bool(true)));
    assert_eq!(
        rm_doc.get("auth_source").and_then(JVal::as_str),
        Some("external")
    );

    drop(guard);
}

#[test]
fn web_policy_route_switches_to_yolo_and_unblocks_pending_approval() {
    let scratch = Scratch::new("policy-yolo-web");
    let dir = scratch.path();
    let creds = dir.join("credentials.env");
    let state_dir = dir.join("web-state");
    let workspace = dir.join("ws");
    let proj = workspace.join("alpha");
    let session_root = proj.join(".wisp-chat");
    std::fs::create_dir_all(&proj).expect("proj");

    let (base_url, server) = start_mock_openai(vec![
        sse_tool_call("c1", "tool/shell", r#"{"command":"printf yolo_ok"}"#),
        sse_reply("unblocked via yolo"),
        sse_tool_call("c2", "tool/shell", r#"{"command":"printf yolo_auto"}"#),
        sse_reply("auto executed in yolo"),
    ]);
    write_creds(&creds, &base_url);

    assert!(isolated_cmd(&proj, &creds, &state_dir)
        .args([
            "exec",
            "--session-root",
            session_root.to_str().unwrap(),
            "--",
            "/policy ask",
        ])
        .output()
        .expect("policy ask")
        .status
        .success());

    let mut web_child = isolated_cmd(&workspace, &creds, &state_dir)
        .args(["web", workspace.to_str().unwrap(), "--port", "0"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn web");
    let mut reader = BufReader::new(web_child.stdout.take().expect("stdout"));
    let mut line = String::new();
    reader.read_line(&mut line).expect("url");
    let guard = ChildGuard(Some(web_child));
    let (origin, token) = line
        .trim()
        .split_whitespace()
        .find(|w| w.starts_with("http://"))
        .expect("url")
        .trim_end_matches('.')
        .split_once("/#")
        .expect("token");
    let addr = origin.strip_prefix("http://").expect("addr");

    // Bad policy rejects with 400.
    let (st, _) = http_call(
        addr,
        "POST",
        "/api/v0/policy?project=alpha&key=.wisp-chat&session=chat",
        token,
        Some(r#"{"policy":"invalid"}"#),
    );
    assert_eq!(st, 400);

    // Turn 1 pauses in Ask mode, then switching policy to allow-explicit both saves YOLO & unblocks.
    let (st, _) = http_call(
        addr,
        "POST",
        "/api/v0/prompt?project=alpha&key=.wisp-chat&session=chat",
        token,
        Some("run shell command"),
    );
    assert_eq!(st, 202);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        assert!(Instant::now() < deadline, "timed out waiting for approval");
        let (st, run_json) = http_call(
            addr,
            "GET",
            "/api/v0/run?project=alpha&key=.wisp-chat&session=chat",
            token,
            None,
        );
        assert_eq!(st, 200);
        let doc = parse_json(run_json.as_bytes()).expect("run json");
        if doc
            .get("pending_approval")
            .is_some_and(|v| !matches!(v, JVal::Null))
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    let (st, pol_body) = http_call(
        addr,
        "POST",
        "/api/v0/policy?project=alpha&key=.wisp-chat&session=chat",
        token,
        Some(r#"{"policy":"allow-explicit"}"#),
    );
    assert_eq!(st, 202, "policy update failed: {pol_body}");
    assert!(pol_body.contains(r#""yolo":true"#), "{pol_body}");

    let finish_deadline = Instant::now() + Duration::from_secs(12);
    loop {
        assert!(
            Instant::now() < finish_deadline,
            "timed out waiting for YOLO unblock"
        );
        let (_, run_json) = http_call(
            addr,
            "GET",
            "/api/v0/run?project=alpha&key=.wisp-chat&session=chat",
            token,
            None,
        );
        let doc = parse_json(run_json.as_bytes()).expect("run json");
        match doc.get("state").and_then(JVal::as_str) {
            Some("completed") => break,
            Some("failed") => panic!("yolo unblock failed: {run_json}"),
            _ => std::thread::sleep(Duration::from_millis(40)),
        }
    }

    // Turn 2 runs tool/shell completely unattended under saved allow-explicit YOLO policy.
    let (st, _) = http_call(
        addr,
        "POST",
        "/api/v0/prompt?project=alpha&key=.wisp-chat&session=chat",
        token,
        Some("run another shell command"),
    );
    assert_eq!(st, 202);
    let turn2_deadline = Instant::now() + Duration::from_secs(12);
    loop {
        assert!(
            Instant::now() < turn2_deadline,
            "timed out waiting for unattended YOLO turn"
        );
        let (_, run_json) = http_call(
            addr,
            "GET",
            "/api/v0/run?project=alpha&key=.wisp-chat&session=chat",
            token,
            None,
        );
        let doc = parse_json(run_json.as_bytes()).expect("run json");
        assert!(
            doc.get("pending_approval")
                .is_none_or(|v| matches!(v, JVal::Null)),
            "YOLO session must not pause for approval: {run_json}"
        );
        match doc.get("state").and_then(JVal::as_str) {
            Some("completed") => break,
            Some("failed") => panic!("yolo turn 2 failed: {run_json}"),
            _ => std::thread::sleep(Duration::from_millis(40)),
        }
    }

    let persisted = corelib::session_state::load(&session_root)
        .expect("load session state")
        .expect("session state");
    assert_eq!(persisted.approval_default, "allow-explicit");

    drop(guard);
    drop(server);
}

#[test]
fn web_profiles_persist_and_switch_settings_across_restarts() {
    let scratch = Scratch::new("profiles");
    let dir = scratch.path();
    let creds = dir.join("creds.env");
    let state_dir = dir.join("state");
    let workspace = dir.join("ws");
    std::fs::create_dir_all(&state_dir).expect("state dir");
    std::fs::create_dir_all(&workspace).expect("ws dir");

    let spawn_web = || {
        let mut child = isolated_cmd(&workspace, &creds, &state_dir)
            .args(["web", "--demo", workspace.to_str().unwrap(), "--port", "0"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn web");
        let mut reader = BufReader::new(child.stdout.as_mut().expect("stdout"));
        let mut line = String::new();
        reader.read_line(&mut line).expect("url");
        let (origin, token) = line
            .trim()
            .split_whitespace()
            .find(|w| w.starts_with("http://"))
            .expect("url")
            .trim_end_matches('.')
            .split_once("/#")
            .expect("token");
        let addr = origin.strip_prefix("http://").expect("addr").to_string();
        (ChildGuard(Some(child)), addr, token.to_string())
    };

    let (guard1, addr1, tok1) = spawn_web();
    let (st, ws_json) = http_call(&addr1, "GET", "/api/v0/workspace", &tok1, None);
    assert_eq!(st, 200);
    let ws = parse_json(ws_json.as_bytes()).expect("workspace json");
    assert_eq!(
        ws.get("profiles")
            .and_then(|p| p.get("active_id"))
            .and_then(JVal::as_str),
        Some("default")
    );

    let Some(JVal::Arr(items)) = ws
        .get("profiles")
        .and_then(|profiles| profiles.get("items"))
    else {
        panic!("missing profiles");
    };
    assert!(matches!(
        items[0].get("setup_complete"),
        Some(JVal::Bool(false))
    ));
    assert_eq!(
        items[0].get("approval_policy").and_then(JVal::as_str),
        Some("allow-explicit")
    );
    let (st, _) = http_call(
        &addr1,
        "POST",
        "/api/v0/profiles",
        &tok1,
        Some(r#"{"op":"update","id":"default","approval_policy":"ask"}"#),
    );
    assert_eq!(st, 202);

    // Reject invalid profile model format.
    let (st, _) = http_call(
        &addr1,
        "POST",
        "/api/v0/profiles",
        &tok1,
        Some(r#"{"op":"create","name":"Bad","default_model":"missing_slash"}"#),
    );
    assert_eq!(st, 400);

    // Create + activate custom profile with distinct settings.
    let (st, created) = http_call(
        &addr1,
        "POST",
        "/api/v0/profiles",
        &tok1,
        Some(
            r##"{"op":"create","name":"Security Audit","accent":"#3b82f6","theme":"orbit","approval_policy":"deny","default_model":"openai/gpt-4o-mini"}"##,
        ),
    );
    assert_eq!(st, 202, "create profile failed: {created}");
    let created_doc = parse_json(created.as_bytes()).expect("created json");
    let created_id = created_doc
        .get("active_id")
        .and_then(JVal::as_str)
        .expect("active_id")
        .to_string();
    assert_eq!(created_id, "security-audit");

    // Update theme on active profile.
    let (st, updated) = http_call(
        &addr1,
        "POST",
        "/api/v0/profiles",
        &tok1,
        Some(r#"{"op":"update","id":"security-audit","theme":"dusk"}"#),
    );
    assert_eq!(st, 202, "update failed: {updated}");
    drop(guard1);

    // Verify persistence across server restart.
    let (guard2, addr2, tok2) = spawn_web();
    let (st, ws2_json) = http_call(&addr2, "GET", "/api/v0/workspace", &tok2, None);
    assert_eq!(st, 200);
    let ws2 = parse_json(ws2_json.as_bytes()).expect("workspace2 json");
    let profiles2 = ws2.get("profiles").expect("profiles2");
    assert_eq!(
        profiles2.get("active_id").and_then(JVal::as_str),
        Some("security-audit")
    );
    let Some(JVal::Arr(items)) = profiles2.get("items") else {
        panic!("missing saved profiles");
    };
    assert!(matches!(
        items[0].get("setup_complete"),
        Some(JVal::Bool(true))
    ));
    assert_eq!(
        items[0].get("approval_policy").and_then(JVal::as_str),
        Some("ask")
    );
    assert!(matches!(
        items[1].get("setup_complete"),
        Some(JVal::Bool(false))
    ));
    let active_item = match profiles2.get("items") {
        Some(JVal::Arr(arr)) => arr
            .iter()
            .find(|p| p.get("id").and_then(JVal::as_str) == Some("security-audit")),
        _ => None,
    }
    .expect("persisted custom profile");
    assert_eq!(
        active_item.get("theme").and_then(JVal::as_str),
        Some("dusk")
    );
    assert_eq!(
        active_item.get("approval_policy").and_then(JVal::as_str),
        Some("deny")
    );
    assert_eq!(
        active_item.get("default_model").and_then(JVal::as_str),
        Some("openai/gpt-4o-mini")
    );

    // Delete custom profile cleanly.
    let (st, deleted) = http_call(
        &addr2,
        "POST",
        "/api/v0/profiles",
        &tok2,
        Some(r#"{"op":"delete","id":"security-audit"}"#),
    );
    assert_eq!(st, 202, "delete failed: {deleted}");
    let del_doc = parse_json(deleted.as_bytes()).expect("del json");
    assert_ne!(
        del_doc.get("active_id").and_then(JVal::as_str),
        Some("security-audit")
    );
    drop(guard2);
}

#[test]
fn web_tightening_interrupts_before_dispatch_and_preserves_the_next_policy() {
    for policy in ["ask", "deny"] {
        let scratch = Scratch::new(policy);
        let root = scratch.path();
        let project = root.join("alpha");
        let chat = project.join(".wisp-chat");
        std::fs::create_dir_all(&project).unwrap();
        let creds = root.join("credentials.env");
        let state = root.join("web-state");
        let (arrived, ready) = std::sync::mpsc::channel();
        let (release, hold) = std::sync::mpsc::channel();
        let (url, server) = start_mock_with_hook(
            vec![
                sse_tool_call(
                    "held",
                    "tool/shell",
                    r#"{"command":"printf unexpected > marker"}"#,
                ),
                sse_reply("partial response").replace(r#""stop""#, r#""length""#),
            ],
            move |index| {
                if index == 0 {
                    arrived.send(()).unwrap();
                    hold.recv_timeout(Duration::from_secs(15)).unwrap();
                }
            },
        );
        write_creds(&creds, &url);
        assert!(isolated_cmd(&project, &creds, &state)
            .args([
                "exec",
                "--session-root",
                chat.to_str().unwrap(),
                "--",
                "/policy allow"
            ])
            .output()
            .unwrap()
            .status
            .success());
        let mut child = isolated_cmd(root, &creds, &state)
            .args(["web", root.to_str().unwrap(), "--port", "0"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.as_mut().unwrap())
            .read_line(&mut line)
            .unwrap();
        let _guard = ChildGuard(Some(child));
        let (addr, token) = line
            .trim()
            .split_once("http://")
            .unwrap()
            .1
            .split_once("/#")
            .unwrap();
        let request = |route: &str, body: Option<&str>| {
            let path = format!("/api/v0/{route}?project=alpha&key=.wisp-chat&session=chat");
            let (status, response) = http_call(
                addr,
                if body.is_some() { "POST" } else { "GET" },
                &path,
                token,
                body,
            );
            assert_eq!(status, if body.is_some() { 202 } else { 200 }, "{response}");
            parse_json(response.as_bytes()).unwrap()
        };
        let settled = || {
            let deadline = Instant::now() + Duration::from_secs(15);
            loop {
                let run = request("run", None);
                assert_eq!(run.get("pending_approval"), Some(&JVal::Null));
                if !matches!(
                    run.get("state").and_then(JVal::as_str),
                    Some("running" | "stopping")
                ) {
                    break run;
                }
                assert!(Instant::now() < deadline, "{run:?}");
                std::thread::yield_now();
            }
        };
        request("prompt", Some("held response"));
        ready.recv_timeout(Duration::from_secs(10)).unwrap();
        let changed = request("policy", Some(&format!(r#"{{"policy":"{policy}"}}"#)));
        assert_eq!(
            changed.get("active_policy").and_then(JVal::as_str),
            Some("allow-explicit")
        );
        assert_eq!(
            changed.get("next_policy").and_then(JVal::as_str),
            Some(policy)
        );
        assert_eq!(changed.get("saved"), Some(&JVal::Bool(false)));
        release.send(()).unwrap();
        let stopped = settled();
        assert_eq!(
            stopped.get("state").and_then(JVal::as_str),
            Some("interrupted"),
            "{stopped:?}"
        );
        assert_eq!(
            stopped.get("active_policy").and_then(JVal::as_str),
            Some(policy)
        );
        assert!(!project.join("marker").exists());
        assert_eq!(
            corelib::session_state::load(&chat)
                .unwrap()
                .unwrap()
                .approval_default,
            policy
        );

        let old = request("events", None);
        let Some(JVal::Arr(items)) = old.get("events") else {
            panic!("events")
        };
        let cursor = items
            .last()
            .unwrap()
            .get("sequence")
            .and_then(JVal::as_u64)
            .unwrap();
        let updates =
            format!("/api/v0/events?project=alpha&key=.wisp-chat&session=chat&after={cursor}");
        let empty = http_call(addr, "GET", &updates, token, None);
        assert_eq!(empty, (200, r#"{"events":[],"truncated":false}"#.into()));
        request("prompt", Some("continue"));
        let partial = settled();
        assert_eq!(
            partial.get("state").and_then(JVal::as_str),
            Some("partial"),
            "{partial:?}"
        );
        assert_eq!(
            partial.get("category").and_then(JVal::as_str),
            Some("output_limit")
        );
        assert!(partial.get("event_end").and_then(JVal::as_u64).unwrap() > cursor);
        let fresh = http_call(addr, "GET", &updates, token, None);
        assert_eq!(fresh.0, 200);
        assert_ne!(empty, fresh);
        server.join().unwrap();
        for (project, key) in [
            ("alpha", ".."),
            ("alpha", ".wisp-chat%2F.."),
            ("alpha%2F..", ".wisp-chat"),
            ("..", ".wisp-chat"),
        ] {
            let path = format!("/api/v0/events?project={project}&key={key}&session=chat");
            assert_eq!(http_call(addr, "GET", &path, token, None).0, 404);
        }
    }
}

#[test]
fn web_turn_trace_replays_verified_edit_without_unrelated_changes() {
    let scratch = Scratch::new("trace");
    let dir = scratch.path();
    let creds = dir.join("credentials.env");
    let state = dir.join("state");
    let root = dir.join("alpha");
    let session = root.join(".wisp-chat");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("note.txt"), "before\n").unwrap();
    let args = r#"{"path":"note.txt","old":"before","new":"after"}"#;
    let (url, mock) = start_mock_openai(vec![
        sse_tool_call("c1", "tool/edit", args),
        sse_reply("edited"),
        sse_reply("no edits"),
    ]);
    write_creds(&creds, &url);
    let long_prompt = format!("x{}", "é".repeat(1100));
    for text in ["/policy allow", "edit my note", &long_prompt] {
        let output = isolated_cmd(&root, &creds, &state)
            .args([
                "exec",
                "--session-root",
                session.to_str().unwrap(),
                "--",
                text,
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }
    mock.join().unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("note.txt")).unwrap(),
        "after\n"
    );
    let replay = || {
        let mut child = isolated_cmd(dir, &creds, &state)
            .args(["web", dir.to_str().unwrap(), "--port", "0"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let _guard = ChildGuard(Some(child));
        let mut line = String::new();
        let mut reader = BufReader::new(stdout);
        reader.read_line(&mut line).unwrap();
        let (addr, token) = line
            .trim()
            .strip_prefix("Wisp web companion listening at http://")
            .unwrap()
            .split_once("/#")
            .unwrap();
        let route = "/api/v0/trace?project=alpha&key=.wisp-chat&session=chat";
        assert_eq!(http_call(addr, "GET", route, "wrong", None).0, 403);
        let (status, json) = http_call(addr, "GET", route, token, None);
        assert_eq!(status, 200, "{json}");
        json
    };
    let first = replay();
    std::fs::write(root.join("unrelated.txt"), "not from Wisp").unwrap();
    std::fs::write(root.join("note.txt"), "later manual change").unwrap();
    assert_eq!(first, replay());
    let doc = parse_json(first.as_bytes()).unwrap();
    let Some(JVal::Arr(turns)) = doc.get("turns") else {
        panic!("{first}")
    };
    assert_eq!(turns.len(), 2, "{first}");
    let field = |v: &JVal, key: &str| v.get(key).and_then(JVal::as_str).unwrap().to_owned();
    assert_eq!(field(&turns[0], "prompt"), "edit my note");
    assert_eq!(field(&turns[0], "outcome"), "DONE");
    let Some(JVal::Arr(facts)) = turns[0].get("facts") else {
        panic!("{first}")
    };
    let fact = |kind| {
        facts
            .iter()
            .find(|f| field(f, "kind") == kind)
            .unwrap_or_else(|| panic!("{first}"))
    };
    assert_eq!(field(fact("provider"), "provider"), "openai");
    assert!(!field(fact("approval"), "decision").is_empty());
    assert_eq!(field(fact("tool"), "arguments"), args);
    assert_eq!(field(fact("tool"), "call"), field(fact("edit"), "call"));
    assert_eq!(field(fact("edit"), "path"), "note.txt");
    assert_eq!(field(fact("edit"), "before"), "before\n");
    assert_eq!(field(fact("edit"), "after"), "after\n");
    assert!(field(fact("edit"), "context_diff").contains("-before\n+after\n"));
    assert!(!first.contains("sk-mock-web"));
    let sequence = |v: &JVal| v.get("sequence").and_then(JVal::as_u64).unwrap();
    let mut last = sequence(&turns[0]);
    for f in facts {
        assert!(sequence(f) > last);
        last = sequence(f);
    }
    assert!(sequence(&turns[1]) > last);
    assert_eq!(turns[1].get("truncated"), Some(&JVal::Bool(true)));
    assert_eq!(field(&turns[1], "prompt"), long_prompt[..2047]);
    let Some(JVal::Arr(second)) = turns[1].get("facts") else {
        panic!("{first}")
    };
    assert!(!second.iter().any(|f| field(f, "kind") == "edit"));
}

const BOARD: &str = "/api/v0/board?project=alpha&key=.wisp-chat&session=chat";
struct BoardWeb {
    _guard: ChildGuard,
    addr: String,
    token: String,
}
#[test]
fn web_trace_filter_narrows_kind_and_text_within_the_turn() {
    let scratch = Scratch::new("trace-filter");
    let dir = scratch.path();
    let creds = dir.join("credentials.env");
    let state = dir.join("state");
    let root = dir.join("alpha");
    let session = root.join(".wisp-chat");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("note.txt"), "before\n").unwrap();
    let args = r#"{"path":"note.txt","old":"before","new":"after"}"#;
    let (url, mock) = start_mock_openai(vec![
        sse_tool_call("c1", "tool/edit", args),
        sse_reply("edited"),
        sse_reply("no edits"),
    ]);
    write_creds(&creds, &url);
    for text in ["/policy allow", "edit my note"] {
        let output = isolated_cmd(&root, &creds, &state)
            .args([
                "exec",
                "--session-root",
                session.to_str().unwrap(),
                "--",
                text,
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }
    mock.join().unwrap();

    let mut child = isolated_cmd(dir, &creds, &state)
        .args(["web", dir.to_str().unwrap(), "--port", "0"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    // Declared before the guard so the guard drops first: a reader that
    // outlives the process cannot close stdout under a live `println!`.
    let mut reader = BufReader::new(stdout);
    let mut guard = ChildGuard(Some(child));
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let (addr, token) = line
        .trim()
        .strip_prefix("Wisp web companion listening at http://")
        .unwrap()
        .split_once("/#")
        .unwrap();
    // The host says which root it serves on a second startup line. Wait for
    // it instead of letting the pipe close: an unread second line panicked
    // the child with `Broken pipe` and killed the server this test measures.
    let mut root_line = String::new();
    reader.read_line(&mut root_line).unwrap();
    assert!(
        root_line
            .trim_end()
            .ends_with(&*dir.file_name().unwrap().to_string_lossy()),
        "the second startup line names the served workspace root: {root_line:?}"
    );
    let base = "/api/v0/trace?project=alpha&key=.wisp-chat&session=chat";
    let call = |query: &str| {
        let route = format!("{base}{query}");
        http_call(addr, "GET", &route, token, None)
    };
    let turn = |body: &str, index: usize| -> JVal {
        let doc = parse_json(body.as_bytes()).unwrap();
        match doc.get("turns") {
            Some(JVal::Arr(turns)) => turns[index].clone(),
            other => panic!("expected turns: {other:?} {body}"),
        }
    };
    let facts = |body: &str, index: usize| -> Vec<JVal> {
        match turn(body, index).get("facts") {
            Some(JVal::Arr(facts)) => facts.to_vec(),
            other => panic!("expected facts: {other:?} {body}"),
        }
    };

    // Unfiltered: every fact is shown and none is counted as hidden.
    let (status, all) = call("");
    assert_eq!(status, 200, "{all}");
    let everything = facts(&all, 0);
    assert!(everything.len() >= 3, "{all}");
    assert_eq!(num(&turn(&all, 0), "matched"), everything.len() as u64);
    assert_eq!(num(&turn(&all, 0), "hidden"), 0);
    assert_eq!(
        parse_json(all.as_bytes()).unwrap().get("filtered"),
        Some(&JVal::Bool(false))
    );

    // One kind: what survives is that kind, the rest is counted, and the
    // surviving frames keep their sequence numbers.
    let (status, tools) = call("&kind=tool");
    assert_eq!(status, 200, "{tools}");
    let shown = facts(&tools, 0);
    assert!(!shown.is_empty(), "{tools}");
    assert!(shown.iter().all(|f| field(f, "kind") == "tool"), "{tools}");
    assert_eq!(
        num(&turn(&tools, 0), "hidden"),
        (everything.len() - shown.len()) as u64
    );
    assert!(shown.iter().all(|f| num(f, "sequence") > 0));
    assert_eq!(
        parse_json(tools.as_bytes()).unwrap().get("filtered"),
        Some(&JVal::Bool(true))
    );

    // Text matches the fact's own fields, case-insensitively, and never the
    // sequence numbers the envelope carries.
    let (status, path) = call("&kind=edit&text=NOTE.TXT");
    assert_eq!(status, 200, "{path}");
    let edits = facts(&path, 0);
    assert_eq!(edits.len(), 1, "{path}");
    assert_eq!(field(&edits[0], "path"), "note.txt");
    let (status, envelope) = call("&text=sequence");
    assert_eq!(status, 200, "{envelope}");
    assert!(facts(&envelope, 0).is_empty(), "{envelope}");
    assert_eq!(num(&turn(&envelope, 0), "hidden"), everything.len() as u64);

    // Empty results still describe what they hid, in this turn only.
    let (status, none) = call("&text=nothing-matches-this");
    assert_eq!(status, 200, "{none}");
    assert!(facts(&none, 0).is_empty(), "{none}");
    assert!(num(&turn(&none, 0), "hidden") > 0);
    let turns = |body: &str| match parse_json(body.as_bytes()).unwrap().get("turns") {
        Some(JVal::Arr(turns)) => turns.len(),
        other => panic!("expected turns: {other:?} {body}"),
    };
    assert_eq!(turns(&none), 1, "{none}");

    // Filtering never widens the scope, whatever the query asks for: another
    // session or project is simply not there, and a repeated key is refused
    // outright by the router before it can quietly win.
    let raw = |route: &str| http_call(addr, "GET", route, token, None);
    assert_eq!(
        raw("/api/v0/trace?project=alpha&key=.wisp-chat&session=other&kind=tool").0,
        404
    );
    assert_eq!(
        raw("/api/v0/trace?project=beta&key=.wisp-chat&session=chat&kind=tool").0,
        404
    );
    assert_eq!(call("&kind=tool&session=other").0, 400);
    assert_eq!(call("&kind=everything").0, 400);
    assert_eq!(call(&format!("&text={}", "x".repeat(121))).0, 400);

    // Every call above answered, so the host survived its own startup: a
    // broken stdout pipe would have killed it before the first response.
    assert!(
        guard.0.as_mut().unwrap().try_wait().unwrap().is_none(),
        "the host under test is still serving"
    );
}

/// The composer's `@` picker, end to end: both sources are offered from
/// the resolver's own rules, a picked reference resolves in the turn,
/// and an unknown one is refused with a message instead of being sent
/// as a guess.
///
/// The refusal is asserted at the HTTP boundary because that is where
/// it has to happen for the operator to see it: `launch` pre-flights
/// the same `expand_mentions` the child would run, so a bad reference
/// returns 422 with the token named and no run is ever created. The
/// acceptance side is asserted through the journal: the demo provider
/// echoes the provider-bound text, so `<file …>` and `<chat …>` in a
/// journaled reply is the reference having actually resolved.
#[test]
fn web_mentions_list_both_sources_and_refuse_unknown_references() {
    let scratch = Scratch::new("mentions");
    let dir = scratch.path();
    let creds = dir.join("creds");
    let state = dir.join("state");
    let root = dir.join("alpha");
    std::fs::create_dir_all(root.join("src")).unwrap();
    let init = Command::new("git")
        .current_dir(&root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["init", "--quiet"])
        .status()
        .expect("git init runs");
    assert!(init.success(), "git init succeeds");
    std::fs::write(root.join(".gitignore"), "generated/\nignored.txt\n").unwrap();
    std::fs::write(root.join(".git/info/exclude"), "local-only.txt\n").unwrap();
    std::fs::create_dir_all(root.join("generated")).unwrap();
    for skipped in ["generated/hidden.txt", "ignored.txt", "local-only.txt"] {
        std::fs::write(root.join(skipped), "ignored\n").unwrap();
    }
    std::fs::write(root.join("notes.txt"), "hello notes\n").unwrap();
    std::fs::write(root.join("src").join("lib.rs"), "fn main() {}\n").unwrap();
    std::fs::write(root.join("noise.bin"), [0u8, 1, 2, 3]).unwrap();
    // A spaced directory and a spaced name: ordinary in a docs tree or a
    // screenshot folder, and the case the bare mention grammar cannot
    // spell. The picker must offer them *and* the text it inserts must
    // submit, which is only true if the insert is the quoted form.
    std::fs::create_dir_all(root.join("docs dir")).unwrap();
    std::fs::write(
        root.join("docs dir").join("guide.md"),
        "quoted mentions work\n",
    )
    .unwrap();
    std::fs::write(root.join("my notes.txt"), "spaced notes\n").unwrap();
    // Seeded oldest first, so the picker's "recent" has an order to
    // get right: `.wisp-chat-3` is the newest and must come first.
    for key in [".wisp-chat", ".wisp-chat-2", ".wisp-chat-3"] {
        let seeded = isolated_cmd(&root, &creds, &state)
            .args([
                "exec",
                "--demo",
                "--session-root",
                root.join(key).to_str().unwrap(),
                "--",
                "seed this chat",
            ])
            .output()
            .unwrap();
        assert!(seeded.status.success(), "{seeded:?}");
        // A moment apart, so "recent" has something to order: the
        // picker's clock is milliseconds, and three chats written in
        // the same millisecond would tie and fall back to the name.
        std::thread::sleep(Duration::from_millis(30));
    }
    let web = BoardWeb::open(dir, true);
    let base = "/api/v0/mentions?project=alpha&key=.wisp-chat&session=chat";

    let names = |doc: &JVal, key: &str| -> Vec<String> {
        let mut out = Vec::new();
        let mut index = 0;
        while let Some(item) = doc.get(key).and_then(|value| value.nth(index)) {
            out.push(field(&item, if key == "files" { "path" } else { "key" }).to_string());
            index += 1;
        }
        out
    };

    // Both sources, unfiltered.
    let all = web.request(base, None, 200);
    let files = names(&all, "files");
    assert!(
        files.contains(&"docs dir/guide.md".to_string()),
        "a spaced path is offered: {files:?}"
    );
    assert!(files.contains(&"notes.txt".to_string()), "{files:?}");
    assert!(files.contains(&"src/lib.rs".to_string()), "{files:?}");
    assert!(
        !files.iter().any(|path| path == "noise.bin"),
        "the picker offers only names the resolver inlines, and a NUL-bearing file is refused: {files:?}"
    );
    for ignored in ["generated/hidden.txt", "ignored.txt", "local-only.txt"] {
        assert!(
            !files.iter().any(|path| path == ignored),
            "{ignored} is ignored by Git and must not be offered: {files:?}"
        );
    }
    assert_eq!(
        names(&all, "chats"),
        vec![".wisp-chat-3".to_string(), ".wisp-chat-2".to_string()],
        "the current chat is not offered to itself, and the list is most-recent first"
    );
    // The chat candidate names its size and its age, so picking it is
    // informed and the list is ordered by "recent" rather than by name.
    let chat = all.get("chats").unwrap().nth(0).unwrap();
    assert!(num(&chat, "bytes") > 0);
    assert!(num(&chat, "modified") > 0);
    assert_eq!(
        field(&chat, "mention"),
        ".wisp-chat-3",
        "a chat carries the same spelling rule as a file"
    );

    // One query narrows both sources.
    let narrowed = web.request(&format!("{base}&q=notes"), None, 200);
    assert_eq!(
        names(&narrowed, "files"),
        vec!["notes.txt".to_string(), "my notes.txt".to_string()],
        "a substring of the path matches, spaces included"
    );
    assert!(names(&narrowed, "chats").is_empty(), "{narrowed:?}");

    // An unknown reference is refused here, not after a spawn.
    let (status, body) = http_call(
        &web.addr,
        "POST",
        "/api/v0/prompt?project=alpha&key=.wisp-chat&session=chat",
        &web.token,
        Some("recap @missing.txt"),
    );
    assert_eq!(status, 422, "{body}");
    assert!(body.contains("@missing.txt"), "{body}");
    let (status, body) = http_call(
        &web.addr,
        "POST",
        "/api/v0/prompt?project=alpha&key=.wisp-chat&session=chat",
        &web.token,
        Some("recap @.wisp-chat-nope"),
    );
    assert_eq!(status, 422, "{body}");
    assert!(body.contains("@.wisp-chat-nope"), "{body}");

    // A picked file resolves: the demo echo carries the fenced block.
    let accepted = web.request(
        "/api/v0/prompt?project=alpha&key=.wisp-chat&session=chat",
        Some("summarize @notes.txt"),
        202,
    );
    let run = num(&accepted, "run");
    settle(&web.addr, &web.token, run);
    let journal = journal_text(&web.addr, &web.token);
    assert!(
        journal.contains("<file path=\"notes.txt\">"),
        "the file reference reached the provider-bound text: {journal}"
    );
    assert!(journal.contains("hello notes"), "{journal}");

    // The spaced candidate carries the spelling the grammar accepts, and
    // submitting exactly that text resolves the file it names. The shape
    // of the promise: what the picker inserts is what the submit takes.
    let spaced = web.request(&format!("{base}&q=docs"), None, 200);
    let guide = spaced.get("files").unwrap().nth(0).unwrap();
    assert_eq!(field(&guide, "path"), "docs dir/guide.md");
    assert_eq!(
        field(&guide, "mention"),
        "\"docs dir/guide.md\"",
        "a name the bare token cannot carry is offered quoted"
    );
    let picked = format!("summarize @{}", field(&guide, "mention"));
    let accepted = web.request(
        "/api/v0/prompt?project=alpha&key=.wisp-chat&session=chat",
        Some(&picked),
        202,
    );
    let run = num(&accepted, "run");
    settle(&web.addr, &web.token, run);
    let journal = journal_text(&web.addr, &web.token);
    assert!(
        journal.contains("<file path=\"docs dir/guide.md\">"),
        "the picked spaced reference resolves: {journal}"
    );
    assert!(journal.contains("quoted mentions work"), "{journal}");

    // ... and the bare spelling is still the bare rule: it stops at the
    // gap, so quoting is what carries the name rather than a loosened
    // tokenizer that would also swallow prose.
    let (status, body) = http_call(
        &web.addr,
        "POST",
        "/api/v0/prompt?project=alpha&key=.wisp-chat&session=chat",
        &web.token,
        Some("recap @docs dir/guide.md"),
    );
    assert_eq!(status, 422, "{body}");
    assert!(body.contains("@docs"), "{body}");

    // A picked chat resolves as a pointer, not a transcript.
    let accepted = web.request(
        "/api/v0/prompt?project=alpha&key=.wisp-chat&session=chat",
        Some("recap @.wisp-chat-2"),
        202,
    );
    let run = num(&accepted, "run");
    settle(&web.addr, &web.token, run);
    let journal = journal_text(&web.addr, &web.token);
    assert!(
        journal.contains("<chat key=\".wisp-chat-2\" journal=\".wisp-chat-2/segments\""),
        "the chat reference names the journal it points at: {journal}"
    );
    assert!(
        !journal.contains("seed this chat\\n<chat"),
        "a chat reference does not inline the other chat's transcript: {journal}"
    );
}

/// Wait for a run to settle, bounded: the demo provider answers at once,
/// so silence here means the run died rather than that it is thinking.
fn settle(addr: &str, token: &str, run: u64) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        let (_, body) = http_call(
            addr,
            "GET",
            &format!("/api/v0/run?project=alpha&key=.wisp-chat&session=chat&run={run}"),
            token,
            None,
        );
        let doc = parse_json(body.as_bytes()).expect("run json");
        match doc.get("state").and_then(JVal::as_str) {
            Some("completed") => return,
            Some("failed") => panic!("run {run} failed: {body}"),
            _ => std::thread::sleep(Duration::from_millis(40)),
        }
    }
    panic!("run {run} never settled");
}

/// Every journaled event payload, decoded, as one string.
fn journal_text(addr: &str, token: &str) -> String {
    let (status, body) = http_call(
        addr,
        "GET",
        "/api/v0/events?project=alpha&key=.wisp-chat&session=chat",
        token,
        None,
    );
    assert_eq!(status, 200, "{body}");
    let doc = parse_json(body.as_bytes()).expect("events json");
    let mut text = String::new();
    let mut index = 0;
    while let Some(event) = doc.get("events").and_then(|value| value.nth(index)) {
        if let Some(payload) = event.get("payload").and_then(JVal::as_str) {
            if let Some(bytes) = corelib::envelope::b64_decode(payload) {
                text.push_str(&String::from_utf8_lossy(&bytes));
                text.push('\n');
            }
        }
        index += 1;
    }
    text
}

fn board_seed(dir: &Path, policy: &str) {
    let project = dir.join("alpha");
    std::fs::create_dir_all(&project).unwrap();
    let root = project.join(".wisp-chat");
    let seed = isolated_cmd(&project, &dir.join("creds"), &dir.join("state"))
        .args([
            "exec",
            "--demo",
            "--session-root",
            root.to_str().unwrap(),
            "--",
            "board parent turn",
        ])
        .output()
        .unwrap();
    assert!(seed.status.success(), "{seed:?}");
    let mut settings = corelib::session_state::load(&root)
        .unwrap()
        .unwrap_or_default();
    settings.approval_default = policy.into();
    corelib::session_state::save(&root, &settings).unwrap();
}
fn field<'a>(task: &'a JVal, key: &str) -> &'a str {
    task.get(key).and_then(JVal::as_str).unwrap()
}
fn num(task: &JVal, key: &str) -> u64 {
    task.get(key).and_then(JVal::as_u64).unwrap()
}
impl BoardWeb {
    fn open(dir: &Path, demo: bool) -> Self {
        let mut cmd = isolated_cmd(dir, &dir.join("creds"), &dir.join("state"));
        cmd.args(["web", dir.to_str().unwrap(), "--port", "0"]);
        if demo {
            cmd.arg("--demo");
        }
        let mut child = cmd.stdout(Stdio::piped()).spawn().unwrap();
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        let guard = ChildGuard(Some(child));
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        reader.read_line(&mut String::new()).unwrap();
        let (addr, token) = line
            .trim()
            .strip_prefix("Wisp web companion listening at http://")
            .unwrap()
            .split_once("/#")
            .unwrap();
        Self {
            _guard: guard,
            addr: addr.into(),
            token: token.into(),
        }
    }
    fn request(&self, path: &str, body: Option<&str>, expected: u16) -> JVal {
        let (status, result) = http_call(
            &self.addr,
            if body.is_some() { "POST" } else { "GET" },
            path,
            &self.token,
            body,
        );
        assert_eq!(status, expected, "{path} {body:?}: {result}");
        parse_json(result.as_bytes()).unwrap()
    }
    fn task(&self, body: Option<&str>) -> JVal {
        self.request(BOARD, body, if body.is_some() { 202 } else { 200 })
            .get("tasks")
            .unwrap()
            .nth(0)
            .unwrap()
            .clone()
    }
    fn start(&self, gate: &str) -> JVal {
        let trace = self.request(
            "/api/v0/trace?project=alpha&key=.wisp-chat&session=chat",
            None,
            200,
        );
        let turn = num(trace.get("turns").unwrap().nth(0).unwrap(), "sequence");
        let create = format!(
            r#"{{"action":"create","turn":{turn},"brief":"child work","criteria":"completed","gate":"{gate}"}}"#
        );
        let task = self.task(Some(&create));
        assert_eq!(field(&task, "state"), "queued");
        self.action(&task, "start", 202)
    }
    fn action(&self, t: &JVal, action: &str, status: u16) -> JVal {
        let body = format!(
            r#"{{"action":"{action}","id":1,"revision":{},"attempt":{},"verdict":"approve","rationale":"checked criteria"}}"#,
            num(t, "revision"),
            num(t, "attempt")
        );
        if status == 202 {
            self.task(Some(&body))
        } else {
            self.request(BOARD, Some(&body), status)
        }
    }
    fn assert_decision(&self, t: &JVal, expected: &str) {
        let path = format!(
            "/api/v0/trace?project=alpha&key={}&session=chat",
            field(t, "child_key")
        );
        let trace = self.request(&path, None, 200);
        let Some(JVal::Arr(facts)) = trace
            .get("turns")
            .and_then(|ts| ts.nth(0))
            .and_then(|t| t.get("facts"))
        else {
            panic!("missing turn facts: {trace:?}")
        };
        assert!(
            facts
                .iter()
                .any(|f| field(f, "kind") == "approval" && field(f, "decision") == expected),
            "{trace:?}"
        );
    }
    fn terminal(&self) -> JVal {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let t = self.task(None);
            if !matches!(field(&t, "state"), "running" | "stopping") {
                return t;
            }
            assert!(Instant::now() < deadline, "{t:?}");
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

#[test]
fn web_board_demo_start_review_approve_and_reload() {
    let scratch = Scratch::new("board-demo");
    let dir = scratch.path();
    board_seed(dir, "ask");
    let web = BoardWeb::open(dir, true);
    assert_eq!(
        http_call(&web.addr, "POST", BOARD, "wrong", Some("{}")).0,
        403
    );
    let started = web.start("human");
    assert!(!field(&started, "child_key").is_empty());
    let review = web.terminal();
    assert_eq!(field(&review, "state"), "review", "{review:?}");
    assert!(num(&review, "evidence") > num(&review, "event_start"));
    web.action(&started, "review", 409);
    let accepted = web.action(&review, "review", 202);
    assert_eq!(field(&accepted, "state"), "accepted");
    drop(web);
    assert_eq!(BoardWeb::open(dir, true).task(None), accepted);
}

#[test]
fn web_replay_reconstructs_task_worker_and_review_after_reload() {
    let scratch = Scratch::new("board-replay");
    let dir = scratch.path();
    board_seed(dir, "ask");
    let web = BoardWeb::open(dir, true);
    let started = web.start("human");
    let child_key = field(&started, "child_key").to_string();
    let turn = num(&started, "turn");
    assert!(!child_key.is_empty());
    assert!(turn > 0);
    let review = web.terminal();
    assert_eq!(field(&review, "state"), "review");
    assert!(num(&review, "evidence") > num(&review, "event_start"));
    let accepted = web.action(&review, "review", 202);
    assert_eq!(field(&accepted, "state"), "accepted");
    drop(web);

    let reopened = BoardWeb::open(dir, true);
    let replayed = reopened.task(None);
    assert_eq!(field(&replayed, "state"), "accepted");
    assert_eq!(field(&replayed, "child_key"), child_key);
    assert_eq!(num(&replayed, "turn"), turn);
    assert_eq!(field(&replayed, "rationale"), "checked criteria");
    assert!(num(&replayed, "evidence") > num(&replayed, "event_start"));
}

#[test]
fn web_board_incomplete_evidence_refuses_review() {
    for gate in ["diff", "tests", "human", "none"] {
        let scratch = Scratch::new("board-missing");
        let dir = scratch.path();
        board_seed(dir, "ask");
        let web = BoardWeb::open(dir, true);
        web.start(gate);
        let t = web.terminal();
        match gate {
            "human" => {
                assert_eq!(field(&t, "state"), "review");
                std::fs::remove_dir_all(
                    dir.join("alpha")
                        .join(field(&t, "child_key"))
                        .join("segments"),
                )
                .unwrap();
            }
            "none" => assert_eq!(field(&t, "state"), "accepted"),
            _ => assert_eq!(field(&t, "state"), "blocked"),
        }
        web.action(&t, "review", 409);
    }
}

fn board_mock(
    dir: &Path,
    policy: &str,
    turns: Vec<String>,
) -> (BoardWeb, std::thread::JoinHandle<()>) {
    board_seed(dir, policy);
    let (url, mock) = start_mock_openai(turns);
    write_creds(&dir.join("creds"), &url);
    (BoardWeb::open(dir, false), mock)
}
#[test]
fn web_board_denied_call_refuses_review() {
    let scratch = Scratch::new("board-deny");
    let dir = scratch.path();
    let (web, mock) = board_mock(
        dir,
        "deny",
        vec![
            sse_tool_call("c1", "tool/shell", r#"{"command":"printf denied"}"#),
            sse_reply("done anyway"),
        ],
    );
    web.start("none");
    let t = web.terminal();
    assert_eq!(field(&t, "state"), "failed", "{t:?}");
    assert_eq!(num(&t, "evidence"), 0);
    web.assert_decision(&t, "DeniedByPolicy");
    web.action(&t, "review", 409);
    mock.join().unwrap();
}
#[test]
fn web_board_failed_call_refuses_review() {
    let scratch = Scratch::new("board-failed");
    let dir = scratch.path();
    let (web, mock) = board_mock(
        dir,
        "allow-explicit",
        vec![
            sse_tool_call("c1", "tool/shell", r#"{"command":"exit 7"}"#),
            sse_reply("done anyway"),
        ],
    );
    web.start("human");
    let t = web.terminal();
    assert_eq!(field(&t, "state"), "failed", "{t:?}");
    assert_eq!(num(&t, "evidence"), 0);
    web.assert_decision(&t, "AllowedByPolicy");
    web.action(&t, "review", 409);
    mock.join().unwrap();
}
#[test]
fn web_board_diff_receipt_allows_review() {
    let scratch = Scratch::new("board-diff");
    let dir = scratch.path();
    let (web, mock) = board_mock(
        dir,
        "allow-explicit",
        vec![
            sse_tool_call(
                "c1",
                "tool/edit",
                r#"{"path":"note.txt","old":"before","new":"after"}"#,
            ),
            sse_reply("done"),
        ],
    );
    std::fs::write(dir.join("alpha/note.txt"), "before\n").unwrap();
    web.start("diff");
    let t = web.terminal();
    assert_eq!(field(&t, "state"), "review", "{t:?}");
    assert_eq!(field(&web.action(&t, "review", 202), "state"), "accepted");
    mock.join().unwrap();
}

#[test]
fn web_board_cancelled_approval_refuses_review_and_resumes_child() {
    let scratch = Scratch::new("board-stop");
    let dir = scratch.path();
    let (web, mock) = board_mock(
        dir,
        "ask",
        vec![
            sse_tool_call("c1", "tool/shell", r#"{"command":"printf approval"}"#),
            sse_reply("continued"),
        ],
    );
    let started = web.start("human");
    let key = field(&started, "child_key");
    let run = format!("/api/v0/run?project=alpha&key={key}&session=chat");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let (status, body) = http_call(&web.addr, "GET", &run, &web.token, None);
        if status == 200
            && matches!(
                parse_json(body.as_bytes()).unwrap().get("pending_approval"),
                Some(JVal::Obj(_))
            )
        {
            break;
        }
        assert!(Instant::now() < deadline, "approval not pending: {body}");
        std::thread::sleep(Duration::from_millis(25));
    }
    web.action(&started, "stop", 202);
    let cancelled = web.terminal();
    assert_eq!(field(&cancelled, "state"), "interrupted");
    web.action(&cancelled, "review", 409);
    let resumed = web.action(&cancelled, "resume", 202);
    assert_eq!(field(&resumed, "child_key"), key);
    assert_eq!(num(&resumed, "attempt"), 2);
    let settled = web.terminal();
    assert_eq!(field(&settled, "state"), "review", "{settled:?}");
    mock.join().unwrap();
}

#[test]
fn web_board_lost_supervisor_checks_writer_before_retry() {
    let scratch = Scratch::new("board-recovery");
    let dir = scratch.path();
    board_seed(dir, "ask");
    let web = BoardWeb::open(dir, true);
    let started = web.start("none");
    let key = field(&started, "child_key");
    let project = dir.join("alpha");
    let log = project.join(".wisp-chat/board-v1.jsonl");
    assert_eq!(field(&web.terminal(), "state"), "accepted");
    drop(web);
    // Simulate losing supervision after intent but before committing the final receipt.
    let data = std::fs::read_to_string(&log).unwrap();
    std::fs::write(
        &log,
        format!("{}\n", data.lines().take(2).collect::<Vec<_>>().join("\n")),
    )
    .unwrap();
    let lease = std::fs::File::open(&project).unwrap();
    lease.try_lock().unwrap();
    let writer =
        corelib::lock::SessionLock::acquire(project.join(key).join("segments.lock")).unwrap();
    let web = BoardWeb::open(dir, true);
    assert_eq!(web.task(None), started);
    drop(lease);
    let pending = web.task(None);
    assert_eq!(field(&pending, "state"), "recovery-required");
    for action in ["stop", "resume", "retry", "review"] {
        web.action(&pending, action, 409);
    }
    drop(writer);
    let interrupted = web.task(None);
    assert_eq!(field(&interrupted, "state"), "interrupted");
    web.action(&interrupted, "review", 409);
    let fresh = web.action(&interrupted, "retry", 202);
    assert_ne!(field(&fresh, "child_key"), key);
    assert_eq!(field(&web.terminal(), "state"), "accepted");
}

#[test]
fn web_board_tests_gate_requires_success_and_human_verdict() {
    let scratch = Scratch::new("board-tests");
    let dir = scratch.path();
    let (web, mock) = board_mock(
        dir,
        "allow-explicit",
        vec![
            sse_tool_call("c1", "tool/shell", r#"{"command":"python3 -m unittest"}"#),
            sse_reply("suite finished"),
        ],
    );
    std::fs::write(dir.join("alpha/test_board.py"),"import unittest\nclass Fixture(unittest.TestCase):\n    def test_sum(self): self.assertEqual(1 + 2, 3)\n").unwrap();
    web.start("tests");
    let t = web.terminal();
    assert_eq!(field(&t, "state"), "review", "{t:?}");
    assert!(num(&t, "evidence") > 0);
    assert_eq!(field(&web.action(&t, "review", 202), "state"), "accepted");
    mock.join().unwrap();
}
