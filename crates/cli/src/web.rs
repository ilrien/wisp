mod board;
mod mentions;
mod trace;

use crate::repo::changes as repo_changes;
use crate::web_state::{
    configure_provider, extensions_json, json_string, load_project_data, models_json,
    mutate_profiles, mutate_sources, parse_project_default_model, parse_session_policy,
    profiles_json, project_files_json, project_prefs_json, project_sources_json, project_trust,
    read_project_file, save_session_policy, search_workspace, session_prefs_json,
    set_session_model, settle_turn_boundary, update_prefs, validate_model_id, SearchProject,
};
use corelib::inbox::{self, InboxMessage, UI_ANSWER_FILE, UI_FILE};
use corelib::{Sequence, SessionId};
use fanoutlib::read_workers;
use frontend::{events_json::event_to_json, Capability, FrontendHello, FrontendKind, Session};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{IsTerminal, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Default)]
struct Runs {
    next: u64,
    entries: BTreeMap<(String, String), Run>,
}

struct Run {
    board: Option<Arc<board::Binding>>,
    id: u64,
    child: Option<Child>,
    state: &'static str,
    outbox_offset: u64,
    session_dir: PathBuf,
    active_policy: &'static str,
    desired_policy: Option<&'static str>,
    result: std::sync::mpsc::Receiver<FinalResult>,
    outcome: FinalResult,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingApproval {
    qid: String,
    scope: String,
    tool: String,
    detail: String,
    destructive: bool,
    reason: String,
    raw: String,
}

impl PendingApproval {
    fn to_json(&self) -> String {
        format!(
            r#"{{"qid":{},"scope":{},"tool":{},"detail":{},"destructive":{},"reason":{},"raw":{}}}"#,
            json_string(&self.qid),
            json_string(&self.scope),
            json_string(&self.tool),
            json_string(&self.detail),
            self.destructive,
            json_string(&self.reason),
            json_string(&self.raw),
        )
    }
}

#[derive(Default, Debug, Clone)]
pub(crate) struct FinalResult {
    pub(crate) outcome: Option<&'static str>,
    pub(crate) category: Option<&'static str>,
    pub(crate) start: Option<u64>,
    pub(crate) end: Option<u64>,
    pub(crate) reply: Option<String>,
}

// Drain even oversized replies. The journal owns the text. Only forward
// typed metadata, never arbitrary stderr, provider payloads or local paths.
pub(crate) fn read_result(mut stream: impl Read) -> FinalResult {
    const LIMIT: u64 = 2 * 1024 * 1024;
    let mut bytes = Vec::new();
    if stream
        .by_ref()
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .is_err()
        || bytes.len() as u64 > LIMIT
    {
        let _ = std::io::copy(&mut stream, &mut std::io::sink());
        return FinalResult::default();
    }
    let Ok(doc) = provider::parse_json(&bytes) else {
        return FinalResult::default();
    };
    let field = |key| doc.get(key).and_then(provider::JVal::as_str);
    if field("schema") != Some("eve/final-result-v0") {
        return FinalResult::default();
    }
    let (outcome, category) = match field("outcome") {
        Some("completed") => ("completed", None),
        Some("partial") => ("partial", Some("output_limit")),
        Some("cancelled") => ("cancelled", None),
        Some("failed") => {
            let error = field("error").unwrap_or_default().to_ascii_lowercase();
            let category = if error.contains("session kernel lock held")
                || error.contains("locked")
                || error.contains("already open")
                || error.contains("in use")
            {
                "session_locked"
            } else if error.contains("provider")
                || error.contains("login")
                || error.contains("credential")
            {
                "provider"
            } else if field("session_id").is_none() {
                "startup"
            } else {
                "execution"
            };
            ("failed", Some(category))
        }
        _ => return FinalResult::default(),
    };
    FinalResult {
        outcome: Some(outcome),
        category,
        start: doc.get("event_start").and_then(provider::JVal::as_u64),
        end: doc.get("event_end").and_then(provider::JVal::as_u64),
        reply: field("reply").map(str::to_string),
    }
}

fn stored_policy(path: &Path) -> &'static str {
    match corelib::session_state::load(path) {
        Ok(None) => "allow-explicit",
        Ok(Some(state)) => match state.approval_default.as_str() {
            "allow-explicit" => "allow-explicit",
            "ask" | "allow" => "ask",
            _ => "deny",
        },
        Err(_) => "ask",
    }
}

impl Run {
    fn receipt(&self, pending: Option<&PendingApproval>) -> String {
        let approval = pending
            .map(PendingApproval::to_json)
            .unwrap_or_else(|| "null".into());
        let word = |s: Option<&str>| s.map(json_string).unwrap_or_else(|| "null".into());
        let number = |n: Option<u64>| n.map(|v| v.to_string()).unwrap_or_else(|| "null".into());
        format!(
            r#"{{"run":{},"state":"{}","pending_approval":{approval},"active_policy":{},"next_policy":{},"outcome":{},"category":{},"event_start":{},"event_end":{}}}"#,
            self.id,
            self.state,
            json_string(self.active_policy),
            word(self.desired_policy),
            word(self.outcome.outcome),
            word(self.outcome.category),
            number(self.outcome.start),
            number(self.outcome.end)
        )
    }

    fn interrupt(&mut self) -> Result<(), Failure> {
        let child = self.child.as_mut().ok_or((409, "Already finished"))?;
        #[cfg(unix)]
        rustix::process::kill_process(
            rustix::process::Pid::from_child(child),
            rustix::process::Signal::INT,
        )
        .map_err(|_| (409, "Could not interrupt run"))?;
        #[cfg(not(unix))]
        child.kill().map_err(|_| (409, "Could not interrupt run"))?;
        self.state = "stopping";
        Ok(())
    }

    fn poll(&mut self) {
        let Some(child) = &mut self.child else { return };
        if let Ok(Some(status)) = child.try_wait() {
            self.child = None;
            // The reader normally reaches EOF before wait. Bound the fallback
            // in case another process inherited a writer.
            self.outcome = self
                .result
                .recv_timeout(Duration::from_millis(100))
                .unwrap_or_default();
            self.state = match self.outcome.outcome {
                _ if self.board.is_some() && self.state == "stopping" => "interrupted",
                Some("partial") => "partial",
                Some("cancelled") => "interrupted",
                Some("completed") if status.success() => "completed",
                _ if self.state == "stopping" => "interrupted",
                _ => "failed",
            };
            if let Some(policy) = self.desired_policy.take() {
                if save_session_policy(&self.session_dir, policy).is_err() {
                    self.outcome.category = Some("policy_save");
                    self.state = "failed";
                }
            }
            self.active_policy = stored_policy(&self.session_dir);
        }
    }
}

fn parse_confirm_body(qid: &str, body: &str) -> PendingApproval {
    let trimmed = body.trim();
    let (without_risk, destructive) = match trimmed.strip_suffix(" [destructive]") {
        Some(rest) => (rest, true),
        None => (trimmed, false),
    };
    let (scope, rest) = if let Some(after) =
        without_risk.strip_prefix("y allow for this session / n deny: allow ")
    {
        ("Allow for this session", after)
    } else if let Some(after) = without_risk.strip_prefix("y allow once / n deny: allow ") {
        ("Allow once", after)
    } else {
        ("Allow once", without_risk)
    };
    let clean_target = rest.strip_suffix('?').unwrap_or(rest);
    let (tool, detail) = clean_target
        .split_once(' ')
        .map(|(t, d)| (t.to_string(), d.to_string()))
        .unwrap_or_else(|| ("approval".to_string(), clean_target.to_string()));
    let reason = if tool == "import" {
        "File import requires confirmation".to_string()
    } else if destructive {
        "Session policy requires approval · marked destructive".to_string()
    } else {
        "Session policy requires approval".to_string()
    };
    PendingApproval {
        qid: qid.to_string(),
        scope: scope.to_string(),
        tool,
        detail,
        destructive,
        reason,
        raw: trimmed.to_string(),
    }
}

fn answered_qids(path: &Path, session_id: &str) -> BTreeSet<String> {
    let mut answered = BTreeSet::new();
    let Ok((answers, _)) = inbox::read_ui_answers_from(&path.join(UI_ANSWER_FILE), 0) else {
        return answered;
    };
    for answer in answers {
        if answer.session == session_id && crate::plain::answer_words(answer.text.trim()).is_some()
        {
            answered.insert(answer.token);
        }
    }
    answered
}

fn pending_approvals_in_outbox(path: &Path, session_id: &str, offset: u64) -> Vec<PendingApproval> {
    let Ok((requests, _)) = inbox::read_ui_from(&path.join(UI_FILE), offset) else {
        return Vec::new();
    };
    let answered = answered_qids(path, session_id);
    requests
        .into_iter()
        .filter(|req| req.session == session_id && !answered.contains(&req.token))
        .filter_map(|req| {
            let (method, body) = req.text.split_once('\n').unwrap_or((req.text.as_str(), ""));
            (method == "confirm").then(|| parse_confirm_body(&req.token, body))
        })
        .collect()
}

fn run_status(host: &Host, params: &Params, stop: bool) -> Result<String, Failure> {
    let bad = (400, "Missing run coordinates");
    let project_id = params.get("project").ok_or(bad)?.clone();
    let key_name = params.get("key").ok_or(bad)?.clone();
    let key = (project_id, key_name);
    let mut runs = host.runs.lock().expect("run table");
    let Some(run) = runs.entries.get_mut(&key) else {
        return if stop {
            Err((409, "Run unavailable"))
        } else {
            Ok(r#"{"state":"idle","pending_approval":null}"#.into())
        };
    };
    run.poll();
    if stop {
        if params.get("run") != Some(&run.id.to_string()) || run.state != "running" {
            return Err((409, "Run changed or finished"));
        }
        run.interrupt()?;
    }
    let pending = if run.state == "running" {
        let expected = run.id;
        let offset = run.outbox_offset;
        drop(runs);
        let (path, id) = poll_session(host, params)?;
        let mut pending_list = pending_approvals_in_outbox(&path, id.as_str(), offset);
        let latest = pending_list.pop();
        let runs = host.runs.lock().expect("run table");
        return Ok(runs
            .entries
            .get(&key)
            .map(|r| {
                r.receipt(
                    latest
                        .as_ref()
                        .filter(|_| r.id == expected && r.state == "running"),
                )
            })
            .unwrap_or_else(|| r#"{"state":"idle","pending_approval":null}"#.into()));
    } else {
        None
    };
    Ok(run.receipt(pending.as_ref()))
}

const INDEX: &str = include_str!("../../../dist/web/index.html");
const MAX_REQUEST_BYTES: usize = 16 * 1024;
const MAX_PROMPT_BYTES: usize = 8192;

pub(crate) fn query_params(query: &str) -> Option<BTreeMap<String, String>> {
    let mut params = BTreeMap::new();
    for pair in query.split('&').filter(|pair| !pair.is_empty()) {
        let (key, value) = pair.split_once('=')?;
        if params
            .insert(percent_decode(key)?, percent_decode(value)?)
            .is_some()
        {
            return None;
        }
    }
    Some(params)
}

pub(crate) fn percent_decode(raw: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(raw.len());
    let mut chars = raw.as_bytes().iter().copied();
    while let Some(byte) = chars.next() {
        if byte == b'%' {
            bytes.push(hex_value(chars.next()?)? * 16 + hex_value(chars.next()?)?);
        } else if byte == b'+' {
            bytes.push(b' ');
        } else {
            bytes.push(byte);
        }
    }
    String::from_utf8(bytes).ok()
}
fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{json_string, parse_confirm_body, percent_decode, query_params};
    #[test]
    fn result_metadata_is_bounded_and_excludes_private_errors() {
        let failure = super::read_result(br#"{"schema":"eve/final-result-v0","outcome":"failed","error":"session kernel lock held: private details"}"#.as_slice());
        assert_eq!(failure.category, Some("session_locked"));
        assert!(!format!("{failure:?}").contains("private"));
        let mut oversized = std::io::Cursor::new(vec![b'a'; 2 * 1024 * 1024 + 100]);
        assert!(super::read_result(&mut oversized).outcome.is_none());
        assert_eq!(oversized.position(), oversized.get_ref().len() as u64);
        for invalid in ["", r#"{"schema":"other","outcome":"completed"}"#, "{"] {
            assert!(super::read_result(invalid.as_bytes()).outcome.is_none());
        }
    }

    #[test]
    fn workspace_json_escapes_path_delimiters() {
        assert_eq!(json_string("a\\b\n"), "\"a\\\\b\\n\"");
    }
    #[test]
    fn query_values_decode_without_accepting_invalid_utf8() {
        assert_eq!(percent_decode("a%2Fb+space"), Some("a/b space".into()));
        assert_eq!(percent_decode("%ff"), None);
        assert_eq!(
            query_params("project=one&session=s-1").expect("query"),
            [
                ("project".into(), "one".into()),
                ("session".into(), "s-1".into())
            ]
            .into_iter()
            .collect()
        );
    }
    #[test]
    fn confirm_body_parses_scope_tool_detail_and_risk() {
        let parsed = parse_confirm_body(
            "q-1",
            "y allow for this session / n deny: allow tool/shell rm -rf tmp? [destructive]",
        );
        assert_eq!(parsed.qid, "q-1");
        assert_eq!(parsed.scope, "Allow for this session");
        assert_eq!(parsed.tool, "tool/shell");
        assert_eq!(parsed.detail, "rm -rf tmp");
        assert!(parsed.destructive);
        assert!(parsed.reason.contains("destructive"));
    }
}

type Failure = (u16, &'static str);
type Params = BTreeMap<String, String>;
struct Host {
    runs: Mutex<Runs>,
    tails: Mutex<BTreeMap<PathBuf, Tail>>,
    root: PathBuf,
    address: String,
    token: String,
    demo: bool,
}

pub fn run(root: &Path, port: u16, demo: bool) {
    if let Err(err) = listen(root, port, demo) {
        eprintln!("wisp web: {err}");
        std::process::exit(1)
    }
}
fn open_browser(url: String) {
    if !std::io::stdin().is_terminal()
        || !std::io::stdout().is_terminal()
        || std::env::var_os("WISP_NO_OPEN").is_some()
    {
        return;
    }

    // A desktop opener can stay alive until the browser closes. Reap it
    // independently so the first page request can be served immediately.
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    std::thread::spawn(move || {
        let result = Command::new(opener)
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if !result.is_ok_and(|status| status.success()) {
            eprintln!(
                "wisp web: {opener} failed. Open the full private URL above in your browser."
            );
        }
    });
}

fn listen(root: &Path, port: u16, demo: bool) -> std::io::Result<()> {
    let root = root.canonicalize()?;
    std::fs::read_dir(&root)?;
    let listener = TcpListener::bind(("127.0.0.1", port))?;
    let address = listener.local_addr()?.to_string();
    let mut bytes = [0u8; 32];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    let token = corelib::b64_encode(&bytes);
    let url = format!("http://{address}/#{token}");
    println!("Wisp web companion listening at {url}");
    println!("Workspace root: {}", root.display());
    open_browser(url);
    if !demo {
        std::thread::spawn(|| {
            let _ = crate::external_auth::pi_catalog_models("subq");
        });
    }
    let host = Arc::new(Host {
        runs: Mutex::default(),
        tails: Mutex::default(),
        root,
        address,
        token,
        demo,
    });
    // Reap even when the tab is closed. Never wait on a process holding the table lock.
    let monitor = Arc::downgrade(&host);
    std::thread::spawn(move || {
        while let Some(host) = monitor.upgrade() {
            host.runs
                .lock()
                .expect("run table")
                .entries
                .values_mut()
                .for_each(Run::poll);
            board::settle(&host);
            drop(host);
            std::thread::sleep(Duration::from_millis(200));
        }
    });
    let mut workers = Vec::<std::thread::JoinHandle<()>>::new();
    for incoming in listener.incoming() {
        let mut stream = incoming?;
        workers.retain(|w| !w.is_finished());
        if workers.len() >= 24 {
            continue;
        }
        let host = host.clone();
        workers.push(std::thread::spawn(move || {
            if let Err((status, error)) = serve(&mut stream, &host) {
                respond(
                    &mut stream,
                    status,
                    "application/json",
                    format!("{{\"error\":{}}}", json_string(&error)).as_bytes(),
                );
            }
        }));
    }
    Ok(())
}

fn serve(stream: &mut TcpStream, host: &Host) -> Result<(), (u16, String)> {
    let bad = (400, "Invalid request".to_string());
    let denied = (403, "Open the private link printed by wisp web".to_string());
    let limit = Duration::from_secs(5);
    stream
        .set_write_timeout(Some(limit))
        .map_err(|_| bad.clone())?;
    let start = std::time::Instant::now();
    let mut buf = [0u8; MAX_REQUEST_BYTES];
    let mut n = 0;
    let end = loop {
        stream
            .set_read_timeout(Some(limit.saturating_sub(start.elapsed())))
            .map_err(|_| bad.clone())?;
        let read = stream.read(&mut buf[n..]).map_err(|_| bad.clone())?;
        if read == 0 {
            return Err(bad);
        }
        n += read;
        if let Some(end) = buf[..n].windows(4).position(|x| x == b"\r\n\r\n") {
            break end;
        }
        if n == buf.len() {
            return Err((413, "Headers too large".to_string()));
        }
    };
    let mut lines = std::str::from_utf8(&buf[..end])
        .map_err(|_| bad.clone())?
        .split("\r\n");
    let mut request = lines
        .next()
        .ok_or_else(|| bad.clone())?
        .split_ascii_whitespace();
    let method = request.next().ok_or_else(|| bad.clone())?;
    let target = request.next().ok_or_else(|| bad.clone())?;
    if request.next() != Some("HTTP/1.1") || request.next().is_some() {
        return Err(bad);
    }
    let mut headers = BTreeMap::new();
    for line in lines {
        let (name, value) = line.split_once(':').ok_or_else(|| bad.clone())?;
        if name.trim() != name
            || headers
                .insert(name.to_ascii_lowercase(), value.trim())
                .is_some()
        {
            return Err(bad);
        }
    }
    if headers.contains_key("transfer-encoding") {
        return Err(bad);
    }
    if headers.get("host") != Some(&host.address.as_str()) {
        return Err(denied);
    }
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if method == "GET" {
        let asset: Option<(&str, &[u8])> = match path {
            "/" | "/index.html" => Some(("text/html; charset=utf-8", INDEX.as_bytes())),
            "/app.js" => Some((
                "text/javascript",
                include_bytes!("../../../dist/web/app.js"),
            )),
            "/style.css" => Some(("text/css", include_bytes!("../../../dist/web/style.css"))),
            "/dusk.png" => Some(("image/png", include_bytes!("../../../docs/art/dusk.png"))),
            "/signal.svg" => Some((
                "image/svg+xml",
                include_bytes!("../../../dist/web/signal.svg"),
            )),
            "/wisp-hero.png" => Some((
                "image/png",
                include_bytes!("../../../docs/art/wisp-hero-v3.png"),
            )),
            "/wisp-orbit.png" => Some((
                "image/png",
                include_bytes!("../../../docs/art/wisp-hero-v1.png"),
            )),
            "/health" => Some(("application/json", br#"{"ok":true}"#)),
            _ => None,
        };
        if let Some((mime, bytes)) = asset {
            respond(stream, 200, mime, bytes);
            return Ok(());
        }
    }
    if headers.get("x-wisp-token") != Some(&host.token.as_str()) {
        return Err(denied);
    }
    let params = query_params(query).ok_or_else(|| bad.clone())?;
    let body = match (method, path) {
        ("GET", "/api/v0/workspace") => workspace(host),
        ("GET", "/api/v0/models") => models_route(host, &params).map_err(into_api_err)?,
        ("GET", "/api/v0/trace") => trace::read(host, &params).map_err(into_api_err)?,
        ("GET", "/api/v0/mentions") => mentions::candidates(host, &params).map_err(into_api_err)?,
        ("GET", "/api/v0/events") => events(host, &params).map_err(into_api_err)?,
        ("GET", "/api/v0/run") => run_status(host, &params, false).map_err(into_api_err)?,
        ("GET", "/api/v0/sources") => {
            let p = selected(host, &params).map_err(into_api_err)?;
            let direct = p.sessions.contains_key(".");
            project_sources_json(&p.dir, direct)
        }
        ("GET", "/api/v0/board") => board_route(host, &params).map_err(into_api_err)?,
        ("GET", "/api/v0/changes") => {
            let p = selected(host, &params).map_err(into_api_err)?;
            let tail = params.get("view").map(String::as_str).unwrap_or("status");
            let (title, text) = repo_changes(&p.dir, tail)
                .map_err(|_| (500, "Cannot read working tree".to_string()))?;
            format!(
                r#"{{"title":{},"view":{},"text":{}}}"#,
                json_string(title),
                json_string(tail),
                json_string(&text)
            )
        }
        ("GET", "/api/v0/file") => {
            let p = selected(host, &params).map_err(into_api_err)?;
            let name = params
                .get("name")
                .ok_or_else(|| (400, "Missing file name".to_string()))?;
            read_project_file(&p.dir, name).map_err(into_api_err)?
        }
        ("GET", "/api/v0/search") => {
            let query_text = params
                .get("q")
                .ok_or_else(|| (400, "Missing search query".to_string()))?;
            let projects = discover(&host.root)
                .into_iter()
                .map(|p| {
                    let name = p
                        .dir
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("/")
                        .to_owned();
                    let sessions = p.sessions.into_iter().collect::<Vec<_>>();
                    SearchProject {
                        id: p.id,
                        name,
                        dir: p.dir,
                        sessions,
                    }
                })
                .collect::<Vec<_>>();
            search_workspace(&projects, query_text).map_err(into_api_err)?
        }
        ("GET", "/api/v0/extensions") => {
            let p = selected(host, &params).map_err(into_api_err)?;
            extensions_json(&p.dir)
        }
        (
            "POST",
            "/api/v0/board" | "/api/v0/prompt" | "/api/v0/stop" | "/api/v0/project"
            | "/api/v0/approval" | "/api/v0/branch" | "/api/v0/sources" | "/api/v0/prefs"
            | "/api/v0/model" | "/api/v0/provider" | "/api/v0/policy" | "/api/v0/profiles",
        ) => {
            if headers.get("origin").copied() != Some(format!("http://{}", host.address).as_str()) {
                return Err(denied);
            }
            let len = headers
                .get("content-length")
                .ok_or_else(|| bad.clone())?
                .parse::<usize>()
                .map_err(|_| bad.clone())?;
            if len > MAX_PROMPT_BYTES {
                return Err((413, "Payload exceeds 8192 bytes".to_string()));
            }
            let mut body = vec![0; len];
            let prefix = &buf[end + 4..n];
            if prefix.len() > len {
                return Err(bad);
            }
            body[..prefix.len()].copy_from_slice(prefix);
            stream
                .read_exact(&mut body[prefix.len()..])
                .map_err(|_| bad.clone())?;
            let text = std::str::from_utf8(&body).map_err(|_| bad.clone())?;
            match path {
                "/api/v0/stop" if text.is_empty() => {
                    run_status(host, &params, true).map_err(into_api_err)?
                }
                "/api/v0/board" => board::action(host, &params, text).map_err(into_api_err)?,
                "/api/v0/project" => create_project(host, text).map_err(into_api_err)?,
                "/api/v0/prompt" => {
                    preflight_mentions(host, &params, text)?;
                    submit(host, &params, text).map_err(into_api_err)?
                }
                "/api/v0/approval" => submit_approval(host, &params, text).map_err(into_api_err)?,
                "/api/v0/branch" if text.is_empty() => {
                    branch_session(host, &params).map_err(into_api_err)?
                }
                "/api/v0/sources" => {
                    let p = selected(host, &params).map_err(into_api_err)?;
                    let direct = p.sessions.contains_key(".");
                    mutate_sources(&p.dir, direct, text).map_err(into_api_err)?
                }
                "/api/v0/prefs" => {
                    let p = selected(host, &params).map_err(into_api_err)?;
                    let session_key = params.get("key").map(String::as_str);
                    if let Some(key) = session_key {
                        if key != "new" && !p.sessions.contains_key(key) {
                            return Err((404, "Session unavailable".to_string()));
                        }
                    }
                    update_prefs(&p.dir, session_key, text).map_err(into_api_err)?
                }
                "/api/v0/model" => set_model_route(host, &params, text)?,
                "/api/v0/provider" => configure_provider(text)?,
                "/api/v0/policy" => set_policy_route(host, &params, text)?,
                "/api/v0/profiles" => mutate_profiles(text)?,
                _ => return Err(bad),
            }
        }
        _ => return Err((404, "Unknown route".to_string())),
    };
    let status = if method == "POST" { 202 } else { 200 };
    respond(stream, status, "application/json", body.as_bytes());
    Ok(())
}

fn into_api_err((status, msg): Failure) -> (u16, String) {
    (status, msg.to_string())
}

fn models_route(host: &Host, params: &Params) -> Result<String, Failure> {
    let project = params.get("project");
    let key = params.get("key");
    let session_param = params.get("session");

    if project.is_none() && (key.is_some() || session_param.is_some()) {
        return Err((400, "Missing project parameter"));
    }
    if session_param.is_some() && key.is_none() {
        return Err((400, "Missing key parameter"));
    }
    if let Some(k) = key {
        if k != "new" && session_param.is_none() {
            return Err((400, "Missing session parameter"));
        }
        if k == "new" && session_param.is_some_and(|s| s != "new") {
            return Err((400, "Invalid session parameter for new session"));
        }
    }

    let mut project_dir_buf: Option<PathBuf> = None;
    let mut session_dir_buf: Option<PathBuf> = None;

    if project.is_some() {
        let p = selected(host, params)?;
        if let Some(k) = key {
            if k != "new" {
                let (sdir, _) = session(&p, params)?;
                session_dir_buf = Some(sdir);
            }
        }
        project_dir_buf = Some(p.dir);
    }

    Ok(models_json(
        host.demo,
        project_dir_buf.as_deref(),
        session_dir_buf.as_deref(),
    ))
}

fn set_model_route(host: &Host, params: &Params, body: &str) -> Result<String, (u16, String)> {
    if host.demo {
        return Err((
            409,
            "Demo mode (--demo) runs local echo only. Restart wisp web without --demo to switch live models."
                .to_string(),
        ));
    }
    let p = selected(host, params).map_err(into_api_err)?;
    let key = params
        .get("key")
        .ok_or_else(|| (400, "Missing session key".to_string()))?;
    let session_dir = if key == "new" {
        if params.get("session").map(String::as_str) != Some("new") {
            return Err((400, "Invalid new session".to_string()));
        }
        if p.sessions.contains_key(".") || directory(&p.dir.join("segments")) {
            return Err((
                409,
                "This project uses a direct journal and cannot add a sibling session".to_string(),
            ));
        }
        None
    } else {
        if params.get("session").is_none() {
            return Err((400, "Missing session id".to_string()));
        }
        let (path, id) = session(&p, params).map_err(into_api_err)?;
        if id.as_str() != "chat" {
            return Err((409, "Read-only journal".to_string()));
        }
        Some(path)
    };

    let mut runs = host.runs.lock().expect("run table");
    if let Some(run) = runs.entries.get_mut(&(p.id.clone(), key.clone())) {
        run.poll();
        if matches!(run.state, "running" | "stopping") {
            return Err((
                409,
                "Wait for the active run to finish before switching models".to_string(),
            ));
        }
    }
    set_session_model(&p.dir, session_dir.as_deref(), body)
}

fn set_policy_route(host: &Host, params: &Params, body: &str) -> Result<String, (u16, String)> {
    let p = selected(host, params).map_err(into_api_err)?;
    let key = params
        .get("key")
        .ok_or_else(|| (400, "Missing session key".to_string()))?;
    let (session_dir, session_id) = if key == "new" {
        if params.get("session").map(String::as_str) != Some("new") {
            return Err((400, "Invalid new session".to_string()));
        }
        if p.sessions.contains_key(".") || directory(&p.dir.join("segments")) {
            return Err((
                409,
                "This project uses a direct journal and cannot add a sibling session".to_string(),
            ));
        }
        (None, None)
    } else {
        if params.get("session").is_none() {
            return Err((400, "Missing session id".to_string()));
        }
        let (path, id) = session(&p, params).map_err(into_api_err)?;
        if id.as_str() != "chat" {
            return Err((409, "Read-only journal".to_string()));
        }
        (Some(path), Some(id.clone()))
    };

    let policy = parse_session_policy(body)?;
    // Serialize with submit, poll and stop so the signal and any answer
    // refer to exactly the same owned child.
    let mut runs = host.runs.lock().expect("run table");
    let mut active = policy;
    let mut deferred = false;
    if let Some(run) = runs.entries.get_mut(&(p.id, key.clone())) {
        run.poll();
        if run.child.is_some() {
            if run.state == "stopping" {
                return Err((
                    409,
                    "Wait for the run to stop before changing policy".into(),
                ));
            }
            active = run.active_policy;
            deferred = policy != active || run.desired_policy.is_some();
            if deferred {
                if policy != "allow-explicit" {
                    run.interrupt().map_err(into_api_err)?;
                }
                run.desired_policy = Some(policy);
                if let (Some(path), Some(id)) = (&session_dir, session_id) {
                    if let Some(item) =
                        pending_approvals_in_outbox(path, id.as_str(), run.outbox_offset).pop()
                    {
                        let message = InboxMessage {
                            token: item.qid,
                            session: id.as_str().to_string(),
                            text: if policy == "allow-explicit" { "y" } else { "n" }.into(),
                        };
                        inbox::append_ui_answer(&path.join(UI_ANSWER_FILE), &message).map_err(
                            |_| (500, "Policy queued but approval answer failed".into()),
                        )?;
                    }
                }
            }
        } else if let Some(path) = &session_dir {
            save_session_policy(path, policy)?;
            run.active_policy = policy;
            if run.outcome.category == Some("policy_save") {
                run.outcome.category = None;
            }
        }
    } else if let Some(path) = &session_dir {
        save_session_policy(path, policy)?;
    }
    Ok(format!(
        r#"{{"saved":{},"policy":"{policy}","yolo":{},"active_policy":"{active}","next_policy":{}}}"#,
        !deferred,
        policy == "allow-explicit",
        if deferred {
            json_string(policy)
        } else {
            "null".into()
        }
    ))
}

fn respond(stream: &mut TcpStream, status: u16, mime: &str, body: &[u8]) {
    let reason = match status {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        413 => "Payload Too Large",
        422 => "Unprocessable Content",
        _ => "Error",
    };
    let _=write!(stream,"HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nContent-Type: {mime}\r\nConnection: close\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\nContent-Security-Policy: default-src 'self'; style-src 'self'; script-src 'self'; object-src 'none'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'\r\n\r\n",body.len()).and_then(|()|stream.write_all(body));
}

struct Project {
    id: String,
    dir: PathBuf,
    sessions: BTreeMap<String, SessionId>,
}

fn directory(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|m| m.is_dir())
}

fn children(path: &Path) -> impl Iterator<Item = String> {
    std::fs::read_dir(path)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|entry| entry.file_name().into_string().ok())
}

fn journal(path: &Path) -> Option<SessionId> {
    let segments = path.join("segments");
    if !directory(path) || !directory(&segments) {
        return None;
    }
    for entry in std::fs::read_dir(&segments).ok()? {
        let entry = entry.ok()?;
        if !entry.file_type().ok()?.is_file() {
            return None;
        }
    }
    let (ids, _) = corelib::segments::sessions_in_dir(&segments);
    if ids.len() == 1 {
        ids.into_iter().next()
    } else {
        None
    }
}

fn project(id: String, dir: PathBuf) -> Project {
    let mut sessions = BTreeMap::new();
    if let Some(session) = journal(&dir) {
        sessions.insert(".".into(), session);
    } else {
        for name in children(&dir).filter(|n| n == ".wisp-chat" || n.starts_with(".wisp-chat-")) {
            if let Some(session) = journal(&dir.join(&name)) {
                sessions.insert(name, session);
            }
        }
    }
    Project { id, dir, sessions }
}

fn discover(root: &Path) -> Vec<Project> {
    let here = project(".".into(), root.to_owned());
    if here.sessions.contains_key(".") {
        return vec![here];
    }
    let mut projects = children(root)
        .filter(|name| !name.starts_with('.'))
        .filter_map(|name| {
            let dir = root.join(&name);
            if !directory(&dir.join(".git"))
                && !directory(&dir.join("segments"))
                && !directory(&dir.join(".wisp-chat"))
                && !children(&dir).any(|n| n.starts_with(".wisp-chat-"))
            {
                return None;
            }
            Some(project(name, dir))
        })
        .collect::<Vec<_>>();
    projects.sort_by(|a, b| a.id.cmp(&b.id));
    if projects.is_empty() || !here.sessions.is_empty() || directory(&root.join(".git")) {
        projects.insert(0, here)
    }
    projects
}

fn create_project(host: &Host, name: &str) -> Result<String, Failure> {
    if name.is_empty()
        || name.len() > 80
        || name.starts_with('.')
        || name.trim() != name
        || !name
            .chars()
            .all(|c| c.is_alphanumeric() || " -_.".contains(c))
        || directory(&host.root.join("segments"))
    {
        return Err((400, "Choose a simple folder name in a workspace"));
    }
    let dir = host.root.join(name);
    std::fs::create_dir(&dir).map_err(|_| (409, "Cannot create folder or name already taken"))?;
    std::fs::create_dir(dir.join(".wisp-chat"))
        .map_err(|_| (500, "Folder created but chat setup failed"))?;
    Ok(format!(r#"{{"project":{}}}"#, json_string(name)))
}

fn last_modified(path: &Path) -> u64 {
    std::fs::read_dir(path.join("segments"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            entry
                .metadata()
                .ok()?
                .modified()
                .ok()?
                .duration_since(std::time::UNIX_EPOCH)
                .ok()
        })
        .map(|d| d.as_secs())
        .max()
        .unwrap_or_default()
}

fn workspace(host: &Host) -> String {
    let projects = discover(&host.root)
        .into_iter()
        .map(|p| {
            let stored = load_project_data(&p.dir);
            let trust = project_trust(&p.dir);
            let sessions = p
                .sessions
                .iter()
                .map(|(key, id)| {
                    let path = p.dir.join(key);
                    let cached = corelib::session_state::load(&path)
                        .ok()
                        .flatten()
                        .unwrap_or_default();
                    let title = cached.name.as_deref().unwrap_or_else(|| {
                        if key == "." {
                            id.as_str()
                        } else {
                            key.trim_start_matches(".wisp-")
                        }
                    });
                    let high_water = session_high_water(&path, id);
                    let approval_default = if cached.approval_default.is_empty() {
                        "allow-explicit"
                    } else {
                        cached.approval_default.as_str()
                    };
                    format!(
                        r#"{{"key":{},"id":{},"title":{},"model":{},"provider":{},"approval":{},"modified":{},"high_water":{}}}"#,
                        json_string(key),
                        json_string(id.as_str()),
                        json_string(title),
                        json_string(cached.model.as_deref().unwrap_or_default()),
                        json_string(cached.provider.as_deref().unwrap_or_default()),
                        json_string(approval_default),
                        last_modified(&path),
                        high_water
                            .map(|value| value.to_string())
                            .unwrap_or_else(|| "null".into())
                    )
                })
                .collect::<Vec<_>>()
                .join(",");
            format!(
                r#"{{"id":{},"name":{},"root":{},"trust":{},"sources_count":{},"prefs":{},"session_prefs":{},"files":[{}],"sessions":[{}]}}"#,
                json_string(&p.id),
                json_string(p.dir.file_name().and_then(|s| s.to_str()).unwrap_or("/")),
                json_string(&p.dir.to_string_lossy()),
                json_string(trust),
                stored.sources.len(),
                project_prefs_json(&stored.prefs),
                session_prefs_json(&stored.sessions),
                project_files_json(&p.dir),
                sessions
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    format!(
        r#"{{"root":{},"demo":{},"version":{},"profiles":{},"projects":[{}]}}"#,
        json_string(&host.root.to_string_lossy()),
        host.demo,
        json_string(env!("CARGO_PKG_VERSION")),
        profiles_json(),
        projects
    )
}

fn session_high_water(path: &Path, id: &SessionId) -> Option<u64> {
    let hello = FrontendHello {
        name: "eve-web-workspace".into(),
        kind: FrontendKind::Rpc,
        contract_version: frontend::CONTRACT_VERSION,
        want: vec![Capability::SessionInfo],
    };
    let (reader, _) = Session::handshake(&path.join("segments"), id.clone(), &hello).ok()?;
    reader.info().ok()?.high_water
}

fn board_route(host: &Host, params: &Params) -> Result<String, Failure> {
    let p = selected(host, params)?;
    if params.get("key").map(String::as_str) == Some("new") {
        return Ok(format!(
            r#"{{"project":{},"session":"new","workers":[],"tasks":[],"source":"durable-handoff-journal"}}"#,
            json_string(&p.id)
        ));
    }
    let (root, session_id) = session(&p, params)?;
    let workers =
        read_workers(&root, session_id).map_err(|_| (500, "Worker journal unavailable"))?;
    let rows = workers.into_iter().map(|w| {
        let review = match w.review {
            Some(fanoutlib::WorkerReview::Pending) => "pending".to_string(),
            Some(fanoutlib::WorkerReview::Completed { approved, .. }) => if approved { "approved" } else { "rejected" }.to_string(),
            Some(fanoutlib::WorkerReview::Failed { .. }) => "failed".to_string(),
            None => "none".to_string(),
        };
        format!(r#"{{"child_session":{},"state":{},"summary":{},"reason":{},"output_bytes":{},"review":{}}}"#,
            json_string(&w.child_session), json_string(w.state.token()), json_string(&w.summary),
            json_string(&w.reason), w.output_bytes, json_string(&review))
    }).collect::<Vec<_>>().join(",");
    Ok(format!(
        r#"{{"project":{},"session":{},"workers":[{}],"tasks":[{}],"source":"durable-handoff-journal"}}"#,
        json_string(&p.id),
        json_string(session_id.as_str()),
        rows,
        board::read(&root)?
    ))
}

fn selected(host: &Host, params: &Params) -> Result<Project, Failure> {
    discover(&host.root)
        .into_iter()
        .find(|p| params.get("project") == Some(&p.id))
        .ok_or((404, "Project unavailable"))
}
fn session<'a>(p: &'a Project, params: &Params) -> Result<(PathBuf, &'a SessionId), Failure> {
    let missing = (404, "Session unavailable");
    let key = params.get("key").ok_or(missing)?;
    let id = p.sessions.get(key).ok_or(missing)?;
    if params.get("session").map(String::as_str) != Some(id.as_str()) {
        return Err(missing);
    }
    Ok((p.dir.join(key), id))
}

// Resolve only the selected journal on the poll path. Match discovery's
// direct-journal precedence, single directory components and symlink checks.
fn poll_session(host: &Host, params: &Params) -> Result<(PathBuf, SessionId), Failure> {
    let missing = (404, "Session unavailable");
    let project = params.get("project").ok_or(missing)?;
    let key = params.get("key").ok_or(missing)?;
    let mut dir = host.root.clone();
    if project != "." {
        if project.is_empty()
            || project.starts_with('.')
            || project.contains('/')
            || journal(&dir).is_some()
        {
            return Err(missing);
        }
        dir.push(project);
        if !directory(&dir) {
            return Err(missing);
        }
    }
    if key != "." {
        if !(key == ".wisp-chat" || key.starts_with(".wisp-chat-"))
            || key.contains('/')
            || journal(&dir).is_some()
        {
            return Err(missing);
        }
        dir.push(key);
    }
    let id = journal(&dir).ok_or(missing)?;
    if params.get("session").map(String::as_str) != Some(id.as_str()) {
        return Err(missing);
    }
    Ok((dir, id))
}

#[derive(PartialEq, Eq)]
struct SegmentStamp {
    name: std::ffi::OsString,
    identity: (u64, u64),
    size: u64,
    changed: (i64, i64),
    modified: std::time::SystemTime,
}
struct Tail {
    id: SessionId,
    cursor: u64,
    files: Vec<SegmentStamp>,
}

fn segment_stamps(path: &Path) -> Option<Vec<SegmentStamp>> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(path.join("segments")).ok()? {
        let entry = entry.ok()?;
        let meta = entry.metadata().ok()?;
        if !meta.is_file() || files.len() >= 512 {
            return None;
        }
        #[cfg(unix)]
        let (identity, changed) = {
            use std::os::unix::fs::MetadataExt;
            ((meta.dev(), meta.ino()), (meta.ctime(), meta.ctime_nsec()))
        };
        #[cfg(not(unix))]
        let (identity, changed) = ((0, 0), (0, 0));
        files.push(SegmentStamp {
            name: entry.file_name(),
            identity,
            size: meta.len(),
            changed,
            modified: meta.modified().ok()?,
        });
    }
    files.sort_by(|a, b| a.name.cmp(&b.name));
    Some(files)
}

fn events(host: &Host, params: &Params) -> Result<String, Failure> {
    let (path, id) = poll_session(host, params)?;
    let after = params
        .get("after")
        .map(|s| {
            s.parse()
                .ok()
                .and_then(|n| Sequence::new(n).ok())
                .ok_or((400, "Invalid cursor"))
        })
        .transpose()?;
    let before = segment_stamps(&path);
    if let (Some(cursor), Some(files)) = (after, &before) {
        if host
            .tails
            .lock()
            .expect("journal tails")
            .get(&path)
            .is_some_and(|tail| {
                tail.id == id && tail.cursor == cursor.get() && &tail.files == files
            })
        {
            return Ok(r#"{"events":[],"truncated":false}"#.into());
        }
    }
    let hello = FrontendHello {
        name: "eve-web".into(),
        kind: FrontendKind::Rpc,
        contract_version: frontend::CONTRACT_VERSION,
        want: vec![Capability::History],
    };
    let (reader, _) = Session::handshake(&path.join("segments"), id.clone(), &hello)
        .map_err(|_| (500, "Session unavailable"))?;
    let replay = reader.replay(after).map_err(|e| match e {
        frontend::HostError::RecoveryPending => (503, "Waiting for journal recovery"),
        _ => (500, "Cannot read journal"),
    })?;
    let mut body = String::from(r#"{"events":["#);
    let mut more = replay.truncated;
    for (index, event) in replay.events.iter().enumerate() {
        if body.len() > 1024 * 1024 {
            more = true;
            break;
        }
        if index > 0 {
            body.push(',')
        }
        body.push_str(&event_to_json(event));
    }
    // Cache only a complete, stable replay. Never suppress recovery notices.
    if !more && replay.recovery_notices.is_empty() {
        let cursor = replay
            .events
            .last()
            .map(|e| e.sequence)
            .or_else(|| after.map(|a| a.get()));
        if let (Some(cursor), Some(files)) = (cursor, before) {
            if segment_stamps(&path).as_ref() == Some(&files) {
                let mut tails = host.tails.lock().expect("journal tails");
                if tails.len() >= 128 {
                    tails.clear();
                }
                tails.insert(path, Tail { id, cursor, files });
            }
        }
    }
    Ok(format!(r#"{body}],"truncated":{more}}}"#))
}

fn submit_approval(host: &Host, params: &Params, body: &str) -> Result<String, Failure> {
    let p = selected(host, params)?;
    let (path, id) = session(&p, params)?;
    if id.as_str() != "chat" {
        return Err((409, "Read-only journal"));
    }
    let qid = params
        .get("qid")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_whitespace))
        .ok_or((400, "Missing approval question id"))?;
    let decision = match body.trim() {
        "y" | "yes" => "y",
        "n" | "no" => "n",
        _ => return Err((400, "Approval decision must be y or n")),
    };
    let mut runs = host.runs.lock().expect("run table");
    let run = runs
        .entries
        .get_mut(&(p.id.clone(), params["key"].clone()))
        .ok_or((409, "No active run"))?;
    run.poll();
    if run.state != "running" {
        return Err((409, "Run is no longer accepting approvals"));
    }
    let pending = pending_approvals_in_outbox(&path, id.as_str(), run.outbox_offset);
    if !pending.iter().any(|item| item.qid == qid) {
        return Err((409, "Approval request is no longer pending"));
    }
    let message = InboxMessage {
        token: qid.to_string(),
        session: id.as_str().to_string(),
        text: decision.to_string(),
    };
    inbox::append_ui_answer(&path.join(UI_ANSWER_FILE), &message)
        .map_err(|_| (500, "Cannot record approval decision"))?;
    Ok(format!(
        r#"{{"accepted":true,"qid":{},"decision":"{decision}"}}"#,
        json_string(qid)
    ))
}

fn branch_session(host: &Host, params: &Params) -> Result<String, Failure> {
    let p = selected(host, params)?;
    if p.sessions.contains_key(".") || directory(&p.dir.join("segments")) {
        return Err((
            409,
            "Direct journal projects cannot create sibling branches",
        ));
    }
    let (src_path, id) = session(&p, params)?;
    let upto_raw = params.get("upto").ok_or((400, "Missing upto sequence"))?;
    let upto = upto_raw
        .parse::<u64>()
        .ok()
        .and_then(|n| Sequence::new(n).ok())
        .ok_or((400, "Invalid upto sequence"))?;
    let branch_upto = settle_turn_boundary(&src_path.join("segments"), id, upto)?;

    let _guard = host.runs.lock().expect("run table");
    let mut free = None;
    for i in 1..1000 {
        let name = format!(".wisp-chat-{i}");
        let target = p.dir.join(&name);
        if !target.exists() {
            free = Some((name, target));
            break;
        }
    }
    let (new_key, target_path) = free.ok_or((409, "No free branch slot"))?;
    let frames = crate::session::fork_session_path(&src_path, &target_path, id, Some(branch_upto))
        .map_err(|_| (500, "Branch failed"))?;

    if let Ok(Some(mut state)) = corelib::session_state::load(&src_path) {
        let base_name = state
            .name
            .unwrap_or_else(|| params.get("key").cloned().unwrap_or_else(|| "chat".into()));
        let mut branch_name = format!("{base_name} (branch)");
        branch_name.truncate(branch_name.floor_char_boundary(240));
        state.name = Some(branch_name);
        let _ = corelib::session_state::save(&target_path, &state);
    }

    Ok(format!(
        r#"{{"key":{},"session":{},"frames":{frames},"upto":{}}}"#,
        json_string(&new_key),
        json_string(id.as_str()),
        branch_upto.get()
    ))
}

fn parse_prompt_model_override(
    demo: bool,
    params: &Params,
) -> Result<Option<(String, String)>, Failure> {
    let raw_provider = params.get("provider");
    let raw_model = params.get("model");
    match (raw_provider, raw_model) {
        (None, None) => Ok(None),
        (Some(_), None) | (None, Some(_)) => Err((
            400,
            "Both provider and model query parameters must be supplied together",
        )),
        (Some(p), Some(m)) => {
            let p_trimmed = p.trim();
            if p_trimmed.is_empty() || p_trimmed.starts_with('-') {
                return Err((400, "Invalid provider query parameter"));
            }
            let provider = config::credentials::normalize_provider(p_trimmed)
                .ok_or((400, "Invalid provider query parameter"))?;
            let model = validate_model_id(m).ok_or((400, "Invalid model query parameter"))?;
            if demo {
                return Err((
                    409,
                    "Demo mode (--demo) cannot target a live provider or model",
                ));
            }
            Ok(Some((provider, model)))
        }
    }
}

fn resolve_prompt_model_args(
    host: &Host,
    project_dir: &Path,
    session_dir: Option<&Path>,
    explicit_model: Option<(String, String)>,
) -> Option<(String, String)> {
    if host.demo {
        return None;
    }
    if explicit_model.is_some() {
        return explicit_model;
    }
    if let Some(sdir) = session_dir {
        if let Ok(Some(state)) = corelib::session_state::load(sdir) {
            if let (Some(p), Some(m)) = (state.provider, state.model) {
                let p_trimmed = p.trim();
                if !p_trimmed.is_empty() && !p_trimmed.starts_with('-') {
                    if let (Some(provider), Some(model)) = (
                        config::credentials::normalize_provider(p_trimmed),
                        validate_model_id(&m),
                    ) {
                        return Some((provider, model));
                    }
                }
            }
        }
        if let Some((p, m)) = crate::session::recall_model(sdir) {
            let p_trimmed = p.trim();
            if !p_trimmed.is_empty() && !p_trimmed.starts_with('-') {
                if let (Some(provider), Some(model)) = (
                    config::credentials::normalize_provider(p_trimmed),
                    validate_model_id(&m),
                ) {
                    return Some((provider, model));
                }
            }
        }
    }
    let data = load_project_data(project_dir);
    data.prefs
        .default_model
        .as_deref()
        .and_then(parse_project_default_model)
}

/// Refuse a prompt whose `@` references would fail mid-run.
///
/// The child resolves mentions itself — `session::expand_mentions`
/// backs the terminal and `exec` alike — so this is not a second
/// implementation of the rules, it is the same function run before a
/// process exists. What it buys is the refusal's shape: a message
/// beside the composer naming the reference, and a turn that was never
/// started, instead of a run that fails afterwards under a generic
/// category.
fn preflight_mentions(host: &Host, params: &Params, prompt: &str) -> Result<(), (u16, String)> {
    let prompt = prompt.trim();
    // Slash lines and `!escapes` are not prompts; `launch` refuses
    // them for their own reason and their `@` is not a mention.
    if prompt.is_empty() || prompt.starts_with(['!', '/']) {
        return Ok(());
    }
    let project = selected(host, params).map_err(into_api_err)?;
    crate::session::expand_mentions(&project.dir, prompt)
        .map(|_| ())
        .map_err(|error| (422, error))
}

fn submit(host: &Host, params: &Params, prompt: &str) -> Result<String, Failure> {
    launch(host, params, prompt, None)
}

fn launch(
    host: &Host,
    params: &Params,
    prompt: &str,
    board: Option<Arc<board::Binding>>,
) -> Result<String, Failure> {
    let prompt = prompt.trim();
    if prompt.is_empty() || prompt.starts_with(['!', '/']) || prompt.contains('\0') {
        return Err((400, "Enter a text prompt. Use the CLI for commands."));
    }
    let explicit_model = parse_prompt_model_override(host.demo, params)?;
    let p = selected(host, params)?;
    let mut runs = host.runs.lock().expect("run table");
    if runs.entries.values().filter(|r| r.child.is_some()).count() >= 8 {
        return Err((409, "Eight runs active. Wait for a run to finish."));
    }
    let (key, path) = if let Some(binding) = &board {
        if runs
            .entries
            .iter()
            .any(|((project, _), r)| project == &p.id && r.child.is_some())
        {
            return Err((409, "Project busy"));
        }
        (binding.key.clone(), p.dir.join(&binding.key))
    } else if params.get("key").is_some_and(|s| s == "new") {
        if params.get("session").map(String::as_str) != Some("new") {
            return Err((400, "Invalid new session"));
        }
        if p.sessions.contains_key(".") || directory(&p.dir.join("segments")) {
            return Err((
                409,
                "This project uses a direct journal and cannot add a sibling session",
            ));
        }
        let mut fresh = None;
        for i in 0..1000 {
            let name = if i == 0 {
                ".wisp-chat".to_owned()
            } else {
                format!(".wisp-chat-{i}")
            };
            let path = p.dir.join(&name);
            match std::fs::create_dir(&path) {
                Ok(()) => {
                    fresh = Some((name, path));
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(_) => return Err((500, "Cannot create session")),
            }
        }
        fresh.ok_or((409, "No free session name"))?
    } else {
        let (path, id) = session(&p, params)?;
        if id.as_str() != "chat" {
            return Err((409, "Read-only journal"));
        }
        if params["key"].starts_with(".wisp-chat-board-") {
            return Err((409, "Use board controls"));
        }
        (params["key"].clone(), path)
    };
    if board.is_none()
        && runs
            .entries
            .iter()
            .any(|((project, _), r)| project == &p.id && r.board.is_some())
    {
        return Err((409, "Board worker active"));
    }
    let coordinates = (p.id, key.clone());
    if let Some(run) = runs.entries.get_mut(&coordinates) {
        run.poll();
        if run.child.is_some() {
            return Err((409, "Run already active"));
        }
    }
    let outbox_offset = std::fs::metadata(path.join(UI_FILE))
        .map(|m| m.len())
        .unwrap_or(0);
    if params.get("key").is_some_and(|s| s == "new") {
        if let Some(raw_policy) = params.get("policy") {
            let norm = match raw_policy.trim().to_ascii_lowercase().as_str() {
                "allow-explicit" | "yolo" => Some("allow-explicit"),
                "ask" => Some("ask"),
                "deny" => Some("deny"),
                _ => return Err((400, "Invalid policy query parameter")),
            };
            if let Some(policy_word) = norm {
                let mut state = corelib::session_state::load(&path)
                    .ok()
                    .flatten()
                    .unwrap_or_default();
                state.approval_default = policy_word.to_string();
                corelib::session_state::save(&path, &state)
                    .map_err(|_| (500, "Cannot save initial session policy"))?;
            }
        }
    }
    let existing_session =
        (key != "new" && params.get("key").is_some_and(|s| s != "new")).then_some(path.as_path());
    let model_session = board
        .as_ref()
        .map(|b| b.parent.as_path())
        .or(existing_session);
    let model_override = resolve_prompt_model_args(host, &p.dir, model_session, explicit_model);
    let mut cmd = Command::new(std::env::current_exe().map_err(|_| (500, "Cannot locate Wisp"))?);
    cmd.current_dir(&p.dir)
        .env("WISP_WEB_UI_APPROVAL", "1")
        .env("WISP_UI_ANSWER_WAIT_SECS", "300")
        .args(["exec", "--format", "final-json", "--session-root"])
        .arg(&path);
    if host.demo {
        cmd.arg("--demo");
    } else if let Some((provider, model)) = model_override {
        cmd.args(["--provider", &provider, "--model", &model]);
    }
    let active_policy = stored_policy(&path);
    let mut child = cmd
        .arg("--")
        .arg(prompt)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| (500, "Cannot start Wisp"))?;
    let output = child.stdout.take().expect("piped exec result");
    let (tx, result) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(read_result(output));
    });
    runs.next += 1;
    let id = runs.next;
    runs.entries.insert(
        coordinates,
        Run {
            id,
            board,
            child: Some(child),
            state: "running",
            outbox_offset,
            session_dir: path,
            desired_policy: None,
            active_policy,
            result,
            outcome: FinalResult::default(),
        },
    );
    Ok(format!(
        r#"{{"accepted":true,"run":{id},"key":{}}}"#,
        json_string(&key)
    ))
}
