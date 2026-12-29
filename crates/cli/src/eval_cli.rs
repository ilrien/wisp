//! `wisp eval behavior`: behavioral evals against a real loopback
//! `wisp serve` session server (`docs/design/behavioral-evals-v0.md`).
//!
//! The sibling `wisp eval run` fixture layer replays recorded provider
//! scripts through the loop; this layer creates a session over the v0
//! session HTTP API, optionally installs tool stubs, replays fixed
//! history, sends the case's message, and checks the resulting NDJSON
//! stream segment. Loopback only, judge-free, and offline: the runner
//! makes no provider call and refuses non-loopback URLs.

use crate::web_state::json_string;
use provider::{parse_json, JVal};
use std::collections::{BTreeMap, VecDeque};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub(crate) const USAGE_LINE: &str = "wisp eval behavior <cases-dir> --url <url> [--token <token>] [--repeat <n>] [--max-concurrency <n>] [--json] [--junit <path>]";
pub(crate) const DIFF_USAGE_LINE: &str =
    "wisp eval diff <segments-dir> <session-id> [--turn n] [--json]";

const MAX_CASE_BYTES: usize = 64 * 1024;
const MAX_CASES: usize = 256;
const MAX_ATTEMPTS: usize = 512;
const MAX_HISTORY: usize = 16;
const MAX_STUBS: usize = 32;
const MAX_STUB_OUTPUT_BYTES: usize = 16 * 1024;
const MAX_STUB_TOTAL_BYTES: usize = 32 * 1024;
const MAX_CHECKS: usize = 32;
const MAX_MESSAGE_BYTES: usize = 8192;
const MAX_TOOL_BYTES: usize = 128;
const MAX_DESCRIPTION_BYTES: usize = 200;
const MAX_REPEAT: u32 = 100;
const DEFAULT_CONCURRENCY: u32 = 4;
const MAX_CONCURRENCY: u32 = 16;
const TURN_TIMEOUT: Duration = Duration::from_secs(60);
const POLL_INTERVAL: Duration = Duration::from_millis(25);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_OBSERVED_BYTES: usize = 512;
const TRUNCATED_SUFFIX: &str = "\n…[truncated]";
const TURN_MARKER_SCHEMA: &str = "eve/loop-turn-v0";
const SESSION_PHASE_SCHEMA: &str = "eve/session-phase-v0";
const SESSION_EVENT_SCHEMA: &str = "eve/session-events-v0";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CaseStub {
    tool: String,
    output: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Check {
    AssistantContains(String),
    AssistantEquals(String),
    ToolCalled(String),
    ToolOutputContains(String),
    Outcome(String),
    Turns(u32),
}

impl Check {
    fn kind(&self) -> &'static str {
        match self {
            Self::AssistantContains(_) => "assistant_contains",
            Self::AssistantEquals(_) => "assistant_equals",
            Self::ToolCalled(_) => "tool_called",
            Self::ToolOutputContains(_) => "tool_output_contains",
            Self::Outcome(_) => "outcome",
            Self::Turns(_) => "turns",
        }
    }

    fn expected(&self) -> String {
        match self {
            Self::AssistantContains(value)
            | Self::AssistantEquals(value)
            | Self::ToolCalled(value)
            | Self::ToolOutputContains(value)
            | Self::Outcome(value) => value.clone(),
            Self::Turns(turns) => turns.to_string(),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct BehaviorCase {
    pub(crate) name: String,
    pub(crate) send: String,
    pub(crate) history: Vec<String>,
    pub(crate) stubs: Vec<CaseStub>,
    pub(crate) checks: Vec<Check>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Endpoint {
    pub(crate) host: String,
    pub(crate) port: u16,
    pub(crate) token: String,
}

#[derive(Debug, Clone)]
pub(crate) struct Plan {
    pub(crate) cases_dir: PathBuf,
    pub(crate) endpoint: Endpoint,
    pub(crate) repeat: u32,
    pub(crate) concurrency: u32,
    pub(crate) json: bool,
    pub(crate) junit: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CheckResult {
    kind: &'static str,
    expected: String,
    passed: bool,
    observed: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AttemptResult {
    attempt: u32,
    session: String,
    passed: bool,
    checks: Vec<CheckResult>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CaseResult {
    name: String,
    passed: bool,
    attempts: Vec<AttemptResult>,
}

#[derive(Debug, Clone)]
struct StreamEvent {
    sequence: u64,
    kind: String,
    call: Option<String>,
    payload: Vec<u8>,
}

#[derive(Debug)]
struct HttpResponse {
    status: u16,
    body: Vec<u8>,
}

type AttemptSlot = Option<Result<AttemptResult, String>>;

/// Entry point for `wisp eval behavior ...`.
pub(crate) fn run(args: Vec<String>) -> ! {
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("usage: {USAGE_LINE}");
        std::process::exit(0);
    }
    let plan = match parse_plan(&args) {
        Ok(plan) => plan,
        Err(error) => {
            eprintln!("wisp eval behavior: {error}");
            eprintln!("usage: {USAGE_LINE}");
            std::process::exit(2);
        }
    };
    let results = match run_plan(&plan) {
        Ok(results) => results,
        Err(error) => {
            eprintln!("eval behavior: {error}");
            std::process::exit(2);
        }
    };
    if let Some(path) = &plan.junit {
        let xml = render_junit(&results, plan.repeat);
        if let Err(error) = std::fs::write(path, xml.as_bytes()) {
            eprintln!(
                "eval behavior: cannot write JUnit report {}: {error}",
                path.display()
            );
            std::process::exit(2);
        }
    }
    let output = if plan.json {
        render_json(&results)
    } else {
        render_text(&results, plan.repeat)
    };
    println!("{output}");
    let failed = results
        .iter()
        .flat_map(|result| result.attempts.iter())
        .any(|attempt| !attempt.passed);
    std::process::exit(if failed { 1 } else { 0 });
}

/// Entry point for `wisp eval diff <segments-dir> <session-id>`:
/// replay a recorded session through the current loop and diff the
/// normalized projections (`docs/design/replay-diff-evals-v0.md`).
/// Exit 0 identical, 1 divergence, 2 usage or error.
pub(crate) fn run_diff(args: Vec<String>) -> ! {
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("usage: {DIFF_USAGE_LINE}");
        std::process::exit(0);
    }
    let plan = match parse_diff_plan(&args) {
        Ok(plan) => plan,
        Err(error) => {
            eprintln!("wisp eval diff: {error}");
            eprintln!("usage: {DIFF_USAGE_LINE}");
            std::process::exit(2);
        }
    };
    let scratch = std::env::temp_dir().join(format!(
        "wisp-eval-diff-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|nanos| nanos.as_nanos())
            .unwrap_or(0)
    ));
    let report = eval::replay_diff(&scratch, &plan.segments, &plan.session, plan.turn);
    let _ = std::fs::remove_dir_all(&scratch);
    let report = match report {
        Ok(report) => report,
        Err(error) => {
            eprintln!("wisp eval diff: {error}");
            std::process::exit(2);
        }
    };
    let output = if plan.json {
        eval::render_diff_json(&report)
    } else {
        eval::render_diff_text(&report)
    };
    println!("{output}");
    std::process::exit(if report.identical() { 0 } else { 1 });
}

struct DiffPlan {
    segments: PathBuf,
    session: String,
    turn: Option<u32>,
    json: bool,
}

fn parse_diff_plan(args: &[String]) -> Result<DiffPlan, String> {
    let mut segments: Option<PathBuf> = None;
    let mut session: Option<String> = None;
    let mut turn: Option<u32> = None;
    let mut json = false;
    let mut index = 0usize;
    while index < args.len() {
        let arg = args[index].as_str();
        match arg {
            "--json" => json = true,
            "--turn" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "--turn requires a value".to_string())?;
                let parsed = value
                    .parse::<u32>()
                    .map_err(|_| format!("--turn must be a turn number, got {value:?}"))?;
                if parsed == 0 {
                    return Err("--turn must be at least 1".to_string());
                }
                turn = Some(parsed);
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown flag {other:?}"));
            }
            other => {
                if segments.is_none() {
                    segments = Some(PathBuf::from(other));
                } else if session.is_none() {
                    session = Some(other.to_string());
                } else {
                    return Err("takes a segments directory and a session id".to_string());
                }
            }
        }
        index += 1;
    }
    let segments = segments.ok_or_else(|| "missing <segments-dir>".to_string())?;
    let session = session.ok_or_else(|| "missing <session-id>".to_string())?;
    Ok(DiffPlan {
        segments,
        session,
        turn,
        json,
    })
}

fn parse_plan(args: &[String]) -> Result<Plan, String> {
    let mut cases_dir: Option<PathBuf> = None;
    let mut url: Option<String> = None;
    let mut token: Option<String> = None;
    let mut repeat: u32 = 1;
    let mut concurrency: u32 = DEFAULT_CONCURRENCY;
    let mut json = false;
    let mut junit: Option<PathBuf> = None;
    let mut index = 0usize;
    while index < args.len() {
        let arg = args[index].as_str();
        match arg {
            "--url" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "--url requires a value".to_string())?;
                url = Some(value.clone());
            }
            "--token" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "--token requires a value".to_string())?;
                token = Some(value.clone());
            }
            "--repeat" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "--repeat requires a value".to_string())?;
                repeat = value
                    .parse::<u32>()
                    .map_err(|_| format!("--repeat must be a number, got {value:?}"))?;
                if !(1..=MAX_REPEAT).contains(&repeat) {
                    return Err(format!("--repeat must be 1..={MAX_REPEAT}"));
                }
            }
            "--max-concurrency" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "--max-concurrency requires a value".to_string())?;
                concurrency = value
                    .parse::<u32>()
                    .map_err(|_| format!("--max-concurrency must be a number, got {value:?}"))?;
                if !(1..=MAX_CONCURRENCY).contains(&concurrency) {
                    return Err(format!("--max-concurrency must be 1..={MAX_CONCURRENCY}"));
                }
            }
            "--json" => json = true,
            "--junit" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "--junit requires a path".to_string())?;
                junit = Some(PathBuf::from(value));
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown flag {other:?}"));
            }
            other => {
                if cases_dir.is_some() {
                    return Err("takes one cases directory".to_string());
                }
                cases_dir = Some(PathBuf::from(other));
            }
        }
        index += 1;
    }
    let cases_dir = cases_dir.ok_or_else(|| "missing <cases-dir>".to_string())?;
    let raw_url =
        url.ok_or_else(|| "missing --url <url> (point it at a running `wisp serve`)".to_string())?;
    let endpoint = parse_endpoint(&raw_url, token.as_deref())?;
    Ok(Plan {
        cases_dir,
        endpoint,
        repeat,
        concurrency,
        json,
        junit,
    })
}

pub(crate) fn parse_endpoint(raw_url: &str, token_flag: Option<&str>) -> Result<Endpoint, String> {
    let trimmed = raw_url.trim();
    let rest = trimmed.strip_prefix("http://").ok_or_else(|| {
        format!("--url must be http://127.0.0.1:<port>; got {trimmed:?} (https is not supported)")
    })?;
    let (authority, fragment) = match rest.split_once('#') {
        Some((authority, fragment)) => (
            authority.strip_suffix('/').unwrap_or(authority),
            Some(fragment),
        ),
        None => (rest.strip_suffix('/').unwrap_or(rest), None),
    };
    if authority.contains('/') || authority.contains('?') {
        return Err(format!(
            "--url must name only http://127.0.0.1:<port>; got {trimmed:?}"
        ));
    }
    let (host, port_text) = authority
        .rsplit_once(':')
        .ok_or_else(|| format!("--url is missing the port: {trimmed:?}"))?;
    if host != "127.0.0.1" {
        return Err(format!(
            "--url host must be loopback 127.0.0.1, got {host:?}"
        ));
    }
    let port: u16 = port_text
        .parse()
        .map_err(|_| format!("--url port is not a number: {port_text:?}"))?;
    if port == 0 {
        return Err("--url port must not be 0".to_string());
    }
    let fragment_token = match fragment {
        Some(fragment) => {
            if fragment.is_empty() {
                return Err("--url carries an empty token fragment".to_string());
            }
            if fragment
                .chars()
                .any(|character| character.is_whitespace() || character.is_control())
            {
                return Err(
                    "--url token fragment must not contain whitespace or control characters"
                        .to_string(),
                );
            }
            Some(fragment)
        }
        None => None,
    };
    let token = match (token_flag, fragment_token) {
        (Some(flag), _) => flag.to_string(),
        (None, Some(fragment)) => fragment.to_string(),
        (None, None) => {
            return Err(
                "bearer token required: use the URL printed by `wisp serve` (with #<token>) or pass --token <token>"
                    .to_string(),
            )
        }
    };
    if token.is_empty()
        || token
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
    {
        return Err(
            "bearer token must be non-empty without whitespace or control characters".to_string(),
        );
    }
    Ok(Endpoint {
        host: format!("127.0.0.1:{port}"),
        port,
        token,
    })
}

fn parse_value(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.starts_with('"') {
        let doc = parse_json(trimmed.as_bytes())
            .map_err(|error| format!("invalid double-quoted value: {error}"))?;
        return match doc {
            JVal::Str(text) => Ok(text),
            _ => Err("double-quoted value must be a JSON string".to_string()),
        };
    }
    if let Some(inner) = trimmed.strip_prefix('\'') {
        let Some(body) = inner.strip_suffix('\'') else {
            return Err("unterminated single-quoted value".to_string());
        };
        return Ok(body.replace("''", "'"));
    }
    Ok(trimmed.to_string())
}

fn validate_case_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > 64 {
        return Err("name must be 1..=64 bytes".to_string());
    }
    if !name
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
    {
        return Err(format!(
            "name {name:?} has a character outside [A-Za-z0-9._-]"
        ));
    }
    Ok(())
}

fn validate_tool_name(tool: &str) -> Result<(), String> {
    if tool.is_empty() || tool.len() > MAX_TOOL_BYTES {
        return Err(format!("tool name must be 1..={MAX_TOOL_BYTES} bytes"));
    }
    if !tool
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b'/'))
    {
        return Err(format!(
            "tool name {tool:?} has a character outside [A-Za-z0-9._/-]"
        ));
    }
    Ok(())
}

fn validate_outcome(word: &str) -> Result<(), String> {
    match word {
        "completed" | "failed" | "cancelled" | "output-bound" | "quota-halted" => Ok(()),
        other => Err(format!(
            "outcome must be completed, failed, cancelled, output-bound, or quota-halted, got {other:?}"
        )),
    }
}

fn validate_message(raw: &str, what: &str) -> Result<String, String> {
    let message = raw.trim();
    if message.is_empty() {
        return Err(format!("{what} must not be empty"));
    }
    if message.len() > MAX_MESSAGE_BYTES {
        return Err(format!("{what} exceeds the {MAX_MESSAGE_BYTES}-byte limit"));
    }
    if message.contains('\0') {
        return Err(format!("{what} must not contain a NUL byte"));
    }
    if message.starts_with('/') || message.starts_with('!') {
        return Err(format!("{what} must not start with '/' or '!'"));
    }
    Ok(message.to_string())
}

pub(crate) fn parse_case(path: &Path, text: &str) -> Result<BehaviorCase, String> {
    let display = path.display();
    if text.len() > MAX_CASE_BYTES {
        return Err(format!(
            "{display}: case file exceeds {MAX_CASE_BYTES} bytes"
        ));
    }
    let normalized = text.replace("\r\n", "\n");
    let fail = |reason: String| format!("{display}: {reason}");
    if !normalized.starts_with("---\n") {
        return Err(fail("document must start with `---`".to_string()));
    }
    let rest = &normalized[4..];
    let Some(relative_end) = rest.find("\n---") else {
        return Err(fail("missing closing `---`".to_string()));
    };
    let marker = 4 + relative_end;
    let after_marker = marker + 4;
    if normalized
        .as_bytes()
        .get(after_marker)
        .is_some_and(|byte| *byte != b'\n')
    {
        return Err(fail(
            "closing `---` must occupy a complete line".to_string(),
        ));
    }
    let frontmatter = &normalized[4..marker];
    let body_start = if normalized.as_bytes().get(after_marker) == Some(&b'\n') {
        after_marker + 1
    } else {
        after_marker
    };
    let body = &normalized[body_start..];
    let mut fields: BTreeMap<String, String> = BTreeMap::new();
    for line in frontmatter.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            return Err(fail(format!("expected `key: value`, got {trimmed:?}")));
        };
        let key = key.trim().to_string();
        if !matches!(key.as_str(), "name" | "send" | "description") {
            return Err(fail(format!("unknown frontmatter field {key:?}")));
        }
        if fields.contains_key(&key) {
            return Err(fail(format!("duplicate frontmatter field {key:?}")));
        }
        let value = parse_value(value).map_err(&fail)?;
        fields.insert(key, value);
    }
    let name = fields
        .get("name")
        .cloned()
        .ok_or_else(|| fail("missing frontmatter field `name`".to_string()))?;
    validate_case_name(&name).map_err(&fail)?;
    let send_raw = fields
        .get("send")
        .cloned()
        .ok_or_else(|| fail("missing frontmatter field `send`".to_string()))?;
    let send = validate_message(&send_raw, "send").map_err(&fail)?;
    let description = fields.get("description").cloned().unwrap_or_default();
    if description.len() > MAX_DESCRIPTION_BYTES {
        return Err(fail(format!(
            "description must be at most {MAX_DESCRIPTION_BYTES} bytes"
        )));
    }
    let mut history: Vec<String> = Vec::new();
    let mut stubs: Vec<CaseStub> = Vec::new();
    let mut checks: Vec<Check> = Vec::new();
    let mut stub_bytes = 0usize;
    for (offset, line) in body.lines().enumerate() {
        let line_number = offset + 1;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("history:") {
            if history.len() >= MAX_HISTORY {
                return Err(fail(format!(
                    "line {line_number}: at most {MAX_HISTORY} history entries"
                )));
            }
            let raw =
                parse_value(rest).map_err(|error| fail(format!("line {line_number}: {error}")))?;
            let message = validate_message(&raw, "history").map_err(&fail)?;
            history.push(message);
        } else if let Some(rest) = trimmed.strip_prefix("stub ") {
            let Some((tool_raw, value_raw)) = rest.split_once(':') else {
                return Err(fail(format!(
                    "line {line_number}: expected `stub <tool>: <value>`"
                )));
            };
            let tool = tool_raw.trim();
            validate_tool_name(tool).map_err(&fail)?;
            if stubs.iter().any(|stub| stub.tool == tool) {
                return Err(fail(format!(
                    "line {line_number}: stub tool {tool:?} declared twice"
                )));
            }
            if stubs.len() >= MAX_STUBS {
                return Err(fail(format!(
                    "line {line_number}: at most {MAX_STUBS} stubs per case"
                )));
            }
            let output = parse_value(value_raw)
                .map_err(|error| fail(format!("line {line_number}: {error}")))?;
            if output.len() > MAX_STUB_OUTPUT_BYTES {
                return Err(fail(format!(
                    "line {line_number}: stub output exceeds {MAX_STUB_OUTPUT_BYTES} bytes"
                )));
            }
            stub_bytes += output.len();
            if stub_bytes > MAX_STUB_TOTAL_BYTES {
                return Err(fail(format!(
                    "line {line_number}: stub outputs exceed {MAX_STUB_TOTAL_BYTES} bytes total"
                )));
            }
            stubs.push(CaseStub {
                tool: tool.to_string(),
                output,
            });
        } else if let Some(rest) = trimmed.strip_prefix("check ") {
            let Some((kind_raw, value_raw)) = rest.split_once(':') else {
                return Err(fail(format!(
                    "line {line_number}: expected `check <kind>: <value>`"
                )));
            };
            let kind = kind_raw.trim();
            let value = parse_value(value_raw)
                .map_err(|error| fail(format!("line {line_number}: {error}")))?;
            if checks.len() >= MAX_CHECKS {
                return Err(fail(format!(
                    "line {line_number}: at most {MAX_CHECKS} checks per case"
                )));
            }
            let check = match kind {
                "assistant_contains" => Check::AssistantContains(value),
                "assistant_equals" => Check::AssistantEquals(value),
                "tool_called" => {
                    validate_tool_name(&value).map_err(&fail)?;
                    Check::ToolCalled(value)
                }
                "tool_output_contains" => Check::ToolOutputContains(value),
                "outcome" => {
                    validate_outcome(&value).map_err(&fail)?;
                    Check::Outcome(value)
                }
                "turns" => {
                    let turns: u32 = value.parse().map_err(|_| {
                        fail(format!(
                            "line {line_number}: turns must be a non-negative integer, got {value:?}"
                        ))
                    })?;
                    Check::Turns(turns)
                }
                other => {
                    return Err(fail(format!(
                        "line {line_number}: unknown check kind {other:?}"
                    )))
                }
            };
            checks.push(check);
        } else {
            return Err(fail(format!(
                "line {line_number}: unknown directive {trimmed:?}"
            )));
        }
    }
    if checks.is_empty() {
        return Err(fail("case must declare at least one check".to_string()));
    }
    Ok(BehaviorCase {
        name,
        send,
        history,
        stubs,
        checks,
    })
}

pub(crate) fn discover_cases(dir: &Path) -> Result<Vec<BehaviorCase>, String> {
    let entries = std::fs::read_dir(dir)
        .map_err(|error| format!("cases directory {} unreadable: {error}", dir.display()))?;
    let mut paths: Vec<PathBuf> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| format!("cases entry unreadable: {error}"))?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name.starts_with('.') || !name.ends_with(".md") {
            continue;
        }
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        paths.push(path);
    }
    paths.sort();
    if paths.is_empty() {
        return Err(format!(
            "found no behavioral cases (*.md) in {}",
            dir.display()
        ));
    }
    if paths.len() > MAX_CASES {
        return Err(format!(
            "{} cases exceed the {MAX_CASES}-case limit",
            paths.len()
        ));
    }
    let mut cases: Vec<BehaviorCase> = Vec::with_capacity(paths.len());
    let mut errors: Vec<String> = Vec::new();
    let mut seen: BTreeMap<String, PathBuf> = BTreeMap::new();
    for path in paths {
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) => {
                errors.push(format!("{}: unreadable: {error}", path.display()));
                continue;
            }
        };
        match parse_case(&path, &text) {
            Ok(case) => {
                if let Some(first) = seen.get(&case.name) {
                    errors.push(format!(
                        "case name {:?} declared twice: {} and {}",
                        case.name,
                        first.display(),
                        path.display()
                    ));
                    continue;
                }
                seen.insert(case.name.clone(), path);
                cases.push(case);
            }
            Err(error) => errors.push(error),
        }
    }
    if !errors.is_empty() {
        return Err(errors.join("\n"));
    }
    Ok(cases)
}

fn http_request(
    endpoint: &Endpoint,
    method: &str,
    target: &str,
    body: Option<&str>,
    timeout: Duration,
) -> Result<HttpResponse, String> {
    let address = SocketAddr::from(([127, 0, 0, 1], endpoint.port));
    let mut stream = TcpStream::connect_timeout(&address, CONNECT_TIMEOUT)
        .map_err(|error| format!("cannot connect to http://{}: {error}", endpoint.host))?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(REQUEST_TIMEOUT));
    let payload = body.unwrap_or("");
    let mut request = format!(
        "{method} {target} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nConnection: close\r\nContent-Length: {}\r\n",
        endpoint.host,
        endpoint.token,
        payload.len()
    );
    if body.is_some() {
        request.push_str("Content-Type: application/json\r\n");
    }
    request.push_str("\r\n");
    request.push_str(payload);
    stream
        .write_all(request.as_bytes())
        .map_err(|error| format!("request write failed: {error}"))?;
    let _ = stream.flush();
    let mut raw = Vec::new();
    stream
        .read_to_end(&mut raw)
        .map_err(|error| format!("response read failed: {error}"))?;
    parse_http_response(&raw)
}

fn parse_http_response(raw: &[u8]) -> Result<HttpResponse, String> {
    let Some(split) = raw.windows(4).position(|window| window == b"\r\n\r\n") else {
        return Err("HTTP response has no header terminator".to_string());
    };
    let head = std::str::from_utf8(&raw[..split])
        .map_err(|_| "HTTP response head is not UTF-8".to_string())?;
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| "HTTP response has no status code".to_string())?;
    Ok(HttpResponse {
        status,
        body: raw[split + 4..].to_vec(),
    })
}

fn parse_json_body(response: &HttpResponse, what: &str) -> Result<JVal, String> {
    parse_json(response.body.trim_ascii())
        .map_err(|error| format!("{what}: response is not JSON: {error}"))
}

fn bool_at(value: &JVal, key: &str) -> Option<bool> {
    match value.get(key) {
        Some(JVal::Bool(flag)) => Some(*flag),
        _ => None,
    }
}

fn preflight(endpoint: &Endpoint) -> Result<(), String> {
    let health = http_request(endpoint, "GET", "/eve/v1/health", None, REQUEST_TIMEOUT)?;
    if health.status != 200 {
        return Err(format!("health check failed with HTTP {}", health.status));
    }
    let health_json = parse_json_body(&health, "health")?;
    if bool_at(&health_json, "ok") != Some(true) {
        return Err("health response was not ok".to_string());
    }
    let info = http_request(endpoint, "GET", "/eve/v1/info", None, REQUEST_TIMEOUT)?;
    if info.status == 401 || info.status == 403 {
        return Err(format!(
            "server refused the bearer token (HTTP {})",
            info.status
        ));
    }
    if info.status != 200 {
        return Err(format!("info request failed with HTTP {}", info.status));
    }
    let info_json = parse_json_body(&info, "info")?;
    if info_json.get("agent").and_then(JVal::as_str) != Some("wisp") {
        return Err("server is not a wisp session server (`agent` is not \"wisp\")".to_string());
    }
    if info_json.get("infoVersion").and_then(JVal::as_u64) != Some(1) {
        return Err("unsupported session server infoVersion (expected 1)".to_string());
    }
    Ok(())
}

fn api_post(endpoint: &Endpoint, target: &str, body: &str, what: &str) -> Result<JVal, String> {
    let response = http_request(endpoint, "POST", target, Some(body), REQUEST_TIMEOUT)?;
    let doc = parse_json_body(&response, what)?;
    if !(200..300).contains(&response.status) {
        let code = doc.get("code").and_then(JVal::as_str).unwrap_or("error");
        let error = doc
            .get("error")
            .and_then(JVal::as_str)
            .unwrap_or("request failed");
        return Err(format!(
            "{what} failed with HTTP {} ({code}): {error}",
            response.status
        ));
    }
    if bool_at(&doc, "ok") != Some(true) {
        return Err(format!("{what} response was not ok"));
    }
    Ok(doc)
}

fn encode_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn send_message(endpoint: &Endpoint, sid: &str, message: &str) -> Result<(), String> {
    let body = format!(r#"{{"message":{}}}"#, json_string(message));
    let target = format!("/eve/v1/session/{}", encode_segment(sid));
    let doc = api_post(endpoint, &target, &body, "send")?;
    let delivery = doc.get("delivery").and_then(JVal::as_str).unwrap_or("");
    if delivery != "started" {
        return Err(format!("send was not started (delivery: {delivery:?})"));
    }
    Ok(())
}

fn session_stream_after(
    endpoint: &Endpoint,
    sid: &str,
    after: u64,
) -> Result<Vec<StreamEvent>, String> {
    let target = format!(
        "/eve/v1/session/{}/stream?after={after}&follow=false",
        encode_segment(sid)
    );
    let response = http_request(endpoint, "GET", &target, None, REQUEST_TIMEOUT)?;
    if response.status != 200 {
        return Err(format!("stream read failed with HTTP {}", response.status));
    }
    let text =
        std::str::from_utf8(&response.body).map_err(|_| "stream body is not UTF-8".to_string())?;
    let mut events = Vec::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let doc = parse_json(line.as_bytes())
            .map_err(|error| format!("stream line is not JSON: {error}"))?;
        if doc.get("schema").and_then(JVal::as_str) != Some(SESSION_EVENT_SCHEMA) {
            continue;
        }
        let sequence = doc
            .get("sequence")
            .and_then(JVal::as_u64)
            .ok_or_else(|| "stream line has no sequence".to_string())?;
        let kind = doc
            .get("kind")
            .and_then(JVal::as_str)
            .ok_or_else(|| "stream line has no kind".to_string())?
            .to_string();
        let call = match doc.get("call") {
            Some(JVal::Str(call)) => Some(call.clone()),
            _ => None,
        };
        let payload_text = doc
            .get("payload")
            .and_then(JVal::as_str)
            .ok_or_else(|| "stream line has no payload".to_string())?;
        let payload = corelib::envelope::b64_decode(payload_text)
            .ok_or_else(|| "stream payload is not base64".to_string())?;
        events.push(StreamEvent {
            sequence,
            kind,
            call,
            payload,
        });
    }
    Ok(events)
}

fn wait_for_settle(
    endpoint: &Endpoint,
    sid: &str,
    cursor: &mut u64,
) -> Result<Vec<StreamEvent>, String> {
    let deadline = Instant::now() + TURN_TIMEOUT;
    let mut collected = Vec::new();
    loop {
        let events = session_stream_after(endpoint, sid, *cursor)?;
        for event in events {
            if event.sequence <= *cursor {
                continue;
            }
            *cursor = event.sequence;
            let terminal = is_terminal_phase(&event);
            collected.push(event);
            if terminal {
                return Ok(collected);
            }
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "timed out after {}s waiting for session {sid} to settle",
                TURN_TIMEOUT.as_secs()
            ));
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

fn run_attempt(
    endpoint: &Endpoint,
    case: &BehaviorCase,
    attempt: u32,
) -> Result<AttemptResult, String> {
    let create = api_post(endpoint, "/eve/v1/session", "{}", "session create")?;
    let session = create
        .get("sessionId")
        .and_then(JVal::as_str)
        .ok_or_else(|| "session create response has no sessionId".to_string())?
        .to_string();
    if !case.stubs.is_empty() {
        let stubs: Vec<String> = case
            .stubs
            .iter()
            .map(|stub| {
                format!(
                    r#"{{"tool":{},"output":{}}}"#,
                    json_string(&stub.tool),
                    json_string(&stub.output)
                )
            })
            .collect();
        let body = format!(r#"{{"stubs":[{}]}}"#, stubs.join(","));
        let target = format!("/eve/v1/session/{}/stubs", encode_segment(&session));
        api_post(endpoint, &target, &body, "install stubs")?;
    }
    let mut cursor = 0u64;
    for message in &case.history {
        send_message(endpoint, &session, message)?;
        wait_for_settle(endpoint, &session, &mut cursor)?;
    }
    send_message(endpoint, &session, &case.send)?;
    let events = wait_for_settle(endpoint, &session, &mut cursor)?;
    let checks: Vec<CheckResult> = case
        .checks
        .iter()
        .map(|check| evaluate(check, &events))
        .collect();
    let passed = checks.iter().all(|check| check.passed);
    Ok(AttemptResult {
        attempt,
        session,
        passed,
        checks,
    })
}

fn run_plan(plan: &Plan) -> Result<Vec<CaseResult>, String> {
    let cases = discover_cases(&plan.cases_dir)?;
    let attempts_total = cases.len() * plan.repeat as usize;
    if attempts_total > MAX_ATTEMPTS {
        return Err(format!(
            "{attempts_total} attempts exceed the {MAX_ATTEMPTS}-attempt limit"
        ));
    }
    preflight(&plan.endpoint)?;
    let mut tasks: Vec<(usize, u32)> = Vec::with_capacity(attempts_total);
    for case_index in 0..cases.len() {
        for attempt in 1..=plan.repeat {
            tasks.push((case_index, attempt));
        }
    }
    let queue: Mutex<VecDeque<usize>> = Mutex::new((0..tasks.len()).collect());
    let slots: Mutex<Vec<AttemptSlot>> = Mutex::new((0..tasks.len()).map(|_| None).collect());
    let workers = attempts_total.min(plan.concurrency as usize).max(1);
    let endpoint = &plan.endpoint;
    let queue_ref = &queue;
    let slots_ref = &slots;
    let tasks_ref = &tasks;
    let cases_ref = &cases;
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(move || loop {
                let index = {
                    let mut queue = queue_ref.lock().expect("eval task queue");
                    queue.pop_front()
                };
                let Some(index) = index else {
                    break;
                };
                let (case_index, attempt) = tasks_ref[index];
                let result = run_attempt(endpoint, &cases_ref[case_index], attempt);
                slots_ref.lock().expect("eval results")[index] = Some(result);
            });
        }
    });
    let slots = slots.into_inner().expect("eval results");
    let mut attempts_by_case: Vec<Vec<AttemptResult>> = (0..cases.len())
        .map(|_| Vec::with_capacity(plan.repeat as usize))
        .collect();
    let mut errors: Vec<String> = Vec::new();
    for (index, slot) in slots.into_iter().enumerate() {
        let (case_index, _) = tasks[index];
        match slot {
            Some(Ok(attempt)) => attempts_by_case[case_index].push(attempt),
            Some(Err(error)) => errors.push(error),
            None => errors.push(format!(
                "attempt {} of case {} did not run",
                index + 1,
                cases[case_index].name
            )),
        }
    }
    if let Some(error) = errors.into_iter().next() {
        return Err(error);
    }
    let results = cases
        .iter()
        .zip(attempts_by_case)
        .map(|(case, attempts)| {
            let passed = attempts.iter().all(|attempt| attempt.passed);
            CaseResult {
                name: case.name.clone(),
                passed,
                attempts,
            }
        })
        .collect();
    Ok(results)
}

fn payload_starts(event: &StreamEvent, schema: &str) -> bool {
    event
        .payload
        .strip_prefix(schema.as_bytes())
        .and_then(|rest| rest.strip_prefix(b"\n"))
        .is_some()
}

fn is_turn_marker(event: &StreamEvent) -> bool {
    event.kind == "custom" && payload_starts(event, TURN_MARKER_SCHEMA)
}

fn is_terminal_phase(event: &StreamEvent) -> bool {
    if event.kind != "custom" || !payload_starts(event, SESSION_PHASE_SCHEMA) {
        return false;
    }
    let text = String::from_utf8_lossy(&event.payload);
    text.contains("\"phase\":\"DONE\"") || text.contains("\"phase\":\"FAILED\"")
}

fn assistant_text(events: &[StreamEvent]) -> String {
    let mut text = String::new();
    for event in events {
        if event.kind == "message" && event.call.is_none() {
            text.push_str(&String::from_utf8_lossy(&event.payload));
        }
    }
    text
}

fn admitted_tools(events: &[StreamEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| {
            if event.kind != "call-admitted" {
                return None;
            }
            let text = String::from_utf8_lossy(&event.payload);
            text.lines()
                .next()
                .and_then(|line| line.strip_prefix("tool="))
                .map(|tool| tool.to_string())
        })
        .collect()
}

fn tool_outputs(events: &[StreamEvent]) -> Vec<String> {
    events
        .iter()
        .filter(|event| event.kind == "message" && event.call.is_some())
        .map(|event| String::from_utf8_lossy(&event.payload).into_owned())
        .collect()
}

fn last_turn_outcome(events: &[StreamEvent]) -> Option<String> {
    events.iter().rev().find_map(|event| {
        if !is_turn_marker(event) {
            return None;
        }
        let text = String::from_utf8_lossy(&event.payload);
        let body = text.strip_prefix(TURN_MARKER_SCHEMA)?.strip_prefix('\n')?;
        body.split(' ')
            .find_map(|field| field.strip_prefix("outcome="))
            .map(|word| word.to_string())
    })
}

fn bound_observed(mut text: String) -> String {
    if text.len() <= MAX_OBSERVED_BYTES {
        return text;
    }
    let mut end = MAX_OBSERVED_BYTES - TRUNCATED_SUFFIX.len();
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    text.push_str(TRUNCATED_SUFFIX);
    text
}

fn make_result(
    kind: &'static str,
    expected: String,
    passed: bool,
    observed: String,
) -> CheckResult {
    CheckResult {
        kind,
        expected,
        passed,
        observed: if passed {
            None
        } else {
            Some(bound_observed(observed))
        },
    }
}

fn evaluate(check: &Check, events: &[StreamEvent]) -> CheckResult {
    let expected = check.expected();
    let kind = check.kind();
    let passed = match check {
        Check::AssistantContains(text) => assistant_text(events).contains(text.as_str()),
        Check::AssistantEquals(text) => assistant_text(events).as_str() == text.as_str(),
        Check::ToolCalled(name) => admitted_tools(events).iter().any(|tool| tool == name),
        Check::ToolOutputContains(text) => tool_outputs(events)
            .iter()
            .any(|output| output.contains(text.as_str())),
        Check::Outcome(word) => last_turn_outcome(events).as_deref() == Some(word.as_str()),
        Check::Turns(turns) => {
            let count = events.iter().filter(|event| is_turn_marker(event)).count();
            count == *turns as usize
        }
    };
    let observed = match check {
        Check::AssistantContains(_) | Check::AssistantEquals(_) => assistant_text(events),
        Check::ToolCalled(_) => admitted_tools(events).join(", "),
        Check::ToolOutputContains(_) => tool_outputs(events).join("\n"),
        Check::Outcome(_) => {
            last_turn_outcome(events).unwrap_or_else(|| "no turn marker".to_string())
        }
        Check::Turns(_) => events
            .iter()
            .filter(|event| is_turn_marker(event))
            .count()
            .to_string(),
    };
    make_result(kind, expected, passed, observed)
}

fn attempt_label(name: &str, attempt: u32, repeat: u32) -> String {
    if repeat == 1 {
        name.to_string()
    } else {
        format!("{name}#{attempt}")
    }
}

pub(crate) fn render_text(results: &[CaseResult], repeat: u32) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut passed = 0usize;
    let mut failed = 0usize;
    let mut attempts = 0usize;
    for result in results {
        for attempt in &result.attempts {
            attempts += 1;
            let label = attempt_label(&result.name, attempt.attempt, repeat);
            if attempt.passed {
                passed += 1;
                lines.push(format!("PASS {label}"));
            } else {
                failed += 1;
                lines.push(format!("FAIL {label}"));
                for check in &attempt.checks {
                    if check.passed {
                        continue;
                    }
                    lines.push(format!(
                        "  {} expected={} observed={}",
                        check.kind,
                        json_string(&check.expected),
                        json_string(check.observed.as_deref().unwrap_or(""))
                    ));
                }
            }
        }
    }
    lines.push(format!(
        "eval behavior: {passed} passed, {failed} failed ({} cases, {attempts} attempts)",
        results.len()
    ));
    lines.join("\n")
}

pub(crate) fn render_json(results: &[CaseResult]) -> String {
    let mut cases_count = 0usize;
    let mut total_attempts = 0usize;
    let mut passed_attempts = 0usize;
    let mut failed_attempts = 0usize;
    let mut results_json: Vec<String> = Vec::new();
    for result in results {
        cases_count += 1;
        let mut attempts_json: Vec<String> = Vec::new();
        for attempt in &result.attempts {
            total_attempts += 1;
            if attempt.passed {
                passed_attempts += 1;
            } else {
                failed_attempts += 1;
            }
            let mut checks_json: Vec<String> = Vec::new();
            for check in &attempt.checks {
                let item = match &check.observed {
                    Some(observed) => format!(
                        r#"{{"kind":{},"expected":{},"passed":{},"observed":{}}}"#,
                        json_string(check.kind),
                        json_string(&check.expected),
                        check.passed,
                        json_string(observed)
                    ),
                    None => format!(
                        r#"{{"kind":{},"expected":{},"passed":{}}}"#,
                        json_string(check.kind),
                        json_string(&check.expected),
                        check.passed
                    ),
                };
                checks_json.push(item);
            }
            attempts_json.push(format!(
                r#"{{"attempt":{},"session":{},"passed":{},"checks":[{}]}}"#,
                attempt.attempt,
                json_string(&attempt.session),
                attempt.passed,
                checks_json.join(",")
            ));
        }
        results_json.push(format!(
            r#"{{"name":{},"passed":{},"attempts":[{}]}}"#,
            json_string(&result.name),
            result.passed,
            attempts_json.join(",")
        ));
    }
    format!(
        r#"{{"ok":{},"summary":{{"cases":{},"attempts":{},"passed":{},"failed":{}}},"results":[{}]}}"#,
        failed_attempts == 0 && total_attempts > 0,
        cases_count,
        total_attempts,
        passed_attempts,
        failed_attempts,
        results_json.join(",")
    )
}

fn xml_char(character: char, attribute: bool) -> String {
    match character {
        '&' => "&amp;".to_string(),
        '<' => "&lt;".to_string(),
        '>' => "&gt;".to_string(),
        '"' if attribute => "&quot;".to_string(),
        '\n' if attribute => "&#10;".to_string(),
        '\t' if attribute => "&#9;".to_string(),
        '\r' if attribute => "&#13;".to_string(),
        c if c.is_control() && !matches!(c, '\n' | '\t' | '\r') => " ".to_string(),
        c => c.to_string(),
    }
}

fn xml_escape_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        out.push_str(&xml_char(character, false));
    }
    out
}

fn xml_escape_attr(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        out.push_str(&xml_char(character, true));
    }
    out
}

pub(crate) fn render_junit(results: &[CaseResult], repeat: u32) -> String {
    let mut total = 0usize;
    let mut failures = 0usize;
    let mut cases_xml: Vec<String> = Vec::new();
    for result in results {
        for attempt in &result.attempts {
            total += 1;
            let label = attempt_label(&result.name, attempt.attempt, repeat);
            if attempt.passed {
                cases_xml.push(format!(
                    "    <testcase classname=\"wisp.eval\" name=\"{}\"/>",
                    xml_escape_attr(&label)
                ));
            } else {
                failures += 1;
                let failed_checks: Vec<&CheckResult> = attempt
                    .checks
                    .iter()
                    .filter(|check| !check.passed)
                    .collect();
                let message = match failed_checks.first() {
                    Some(check) => format!(
                        "{}: expected {} observed {}",
                        check.kind,
                        json_string(&check.expected),
                        json_string(check.observed.as_deref().unwrap_or(""))
                    ),
                    None => "assertion failed".to_string(),
                };
                let body = failed_checks
                    .iter()
                    .map(|check| {
                        format!(
                            "{} expected={} observed={}",
                            check.kind,
                            json_string(&check.expected),
                            json_string(check.observed.as_deref().unwrap_or(""))
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                cases_xml.push(format!(
                    "    <testcase classname=\"wisp.eval\" name=\"{}\">\n      <failure message=\"{}\">{}</failure>\n    </testcase>",
                    xml_escape_attr(&label),
                    xml_escape_attr(&message),
                    xml_escape_text(&body)
                ));
            }
        }
    }
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<testsuites name=\"wisp-eval\" tests=\"{total}\" failures=\"{failures}\" errors=\"0\">\n  <testsuite name=\"wisp-behavioral-evals\" tests=\"{total}\" failures=\"{failures}\" errors=\"0\">\n{}\n  </testsuite>\n</testsuites>\n",
        cases_xml.join("\n")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid(text: &str) -> BehaviorCase {
        parse_case(Path::new("case.md"), text).expect("case parses")
    }

    #[test]
    fn a_case_parses_frontmatter_and_body_directives() {
        let case = valid(
            "---\nname: demo-echo\nsend: \"hello\\nthere\"\ndescription: Demo\n---\n\n# note\nhistory: \"first\"\nhistory: second\nstub fs/read: \"STUBBED\\n\"\ncheck assistant_contains: \"hello\"\ncheck assistant_equals: 'it''s exact'\ncheck tool_called: fs/read\ncheck tool_output_contains: \"STUBBED\"\ncheck outcome: completed\ncheck turns: 1\n",
        );
        assert_eq!(case.name, "demo-echo");
        assert_eq!(case.send, "hello\nthere");
        assert_eq!(
            case.history,
            vec!["first".to_string(), "second".to_string()]
        );
        assert_eq!(
            case.stubs,
            vec![CaseStub {
                tool: "fs/read".to_string(),
                output: "STUBBED\n".to_string(),
            }]
        );
        assert_eq!(
            case.checks,
            vec![
                Check::AssistantContains("hello".to_string()),
                Check::AssistantEquals("it's exact".to_string()),
                Check::ToolCalled("fs/read".to_string()),
                Check::ToolOutputContains("STUBBED".to_string()),
                Check::Outcome("completed".to_string()),
                Check::Turns(1),
            ]
        );
    }

    #[test]
    fn unknown_fields_directives_and_empty_checks_refuse() {
        let unknown_field = "---\nname: x\nsend: hi\nbogus: 1\n---\ncheck outcome: completed\n";
        assert!(parse_case(Path::new("c.md"), unknown_field)
            .expect_err("unknown field")
            .contains("unknown frontmatter field"));
        let unknown_check = "---\nname: x\nsend: hi\n---\ncheck made_up: thing\n";
        assert!(parse_case(Path::new("c.md"), unknown_check)
            .expect_err("unknown check")
            .contains("unknown check kind"));
        let no_checks = "---\nname: x\nsend: hi\n---\n# nothing\n";
        assert!(parse_case(Path::new("c.md"), no_checks)
            .expect_err("no checks")
            .contains("at least one check"));
        let bad_directive = "---\nname: x\nsend: hi\n---\nrun something\n";
        assert!(parse_case(Path::new("c.md"), bad_directive)
            .expect_err("unknown directive")
            .contains("unknown directive"));
        let bad_outcome = "---\nname: x\nsend: hi\n---\ncheck outcome: maybe\n";
        assert!(parse_case(Path::new("c.md"), bad_outcome)
            .expect_err("bad outcome")
            .contains("outcome must be"));
        let slash_send = "---\nname: x\nsend: \"/clear\"\n---\ncheck turns: 1\n";
        assert!(parse_case(Path::new("c.md"), slash_send)
            .expect_err("slash send")
            .contains("must not start"));
    }

    #[test]
    fn endpoint_accepts_the_serve_startup_url_and_refuses_non_loopback() {
        let endpoint = parse_endpoint("http://127.0.0.1:4321/#tok+en=", None).expect("endpoint");
        assert_eq!(endpoint.host, "127.0.0.1:4321");
        assert_eq!(endpoint.port, 4321);
        assert_eq!(endpoint.token, "tok+en=");
        let bare = parse_endpoint("http://127.0.0.1:9", Some("abc")).expect("bare + token");
        assert_eq!(bare.token, "abc");
        let slash = parse_endpoint("http://127.0.0.1:9/", Some("abc")).expect("trailing slash");
        assert_eq!(slash.host, "127.0.0.1:9");
        for bad in [
            "https://127.0.0.1:1/#t",
            "http://example.com:1/#t",
            "http://127.0.0.1:0/#t",
            "http://127.0.0.1:1/path#t",
            "ftp://127.0.0.1:1/#t",
        ] {
            assert!(
                parse_endpoint(bad, Some("token")).is_err(),
                "{bad:?} must refuse"
            );
        }
        assert!(parse_endpoint("http://127.0.0.1:1", None).is_err());
        assert!(parse_endpoint("http://127.0.0.1:1/#", None).is_err());
    }

    #[test]
    fn plan_parses_flags_and_bounds() {
        let args =
            |words: &[&str]| -> Vec<String> { words.iter().map(|word| word.to_string()).collect() };
        let plan = parse_plan(&args(&[
            "cases",
            "--url",
            "http://127.0.0.1:1/#t",
            "--repeat",
            "3",
            "--max-concurrency",
            "2",
            "--json",
            "--junit",
            "out.xml",
        ]))
        .expect("plan");
        assert_eq!(plan.cases_dir, PathBuf::from("cases"));
        assert_eq!(plan.repeat, 3);
        assert_eq!(plan.concurrency, 2);
        assert!(plan.json);
        assert_eq!(plan.junit, Some(PathBuf::from("out.xml")));
        assert!(parse_plan(&args(&[
            "cases",
            "--url",
            "http://127.0.0.1:1/#t",
            "--repeat",
            "0"
        ]))
        .is_err());
        assert!(parse_plan(&args(&[
            "cases",
            "--url",
            "http://127.0.0.1:1/#t",
            "--max-concurrency",
            "17"
        ]))
        .is_err());
        assert!(parse_plan(&args(&["cases"])).is_err());
        assert!(parse_plan(&args(&["--url", "http://127.0.0.1:1/#t"])).is_err());
        assert!(parse_plan(&args(&["a", "b", "--url", "http://127.0.0.1:1/#t"])).is_err());
        assert!(parse_plan(&args(&[
            "cases",
            "--url",
            "http://127.0.0.1:1/#t",
            "--bogus"
        ]))
        .is_err());
    }

    fn sample_attempt(passed: bool) -> AttemptResult {
        AttemptResult {
            attempt: 1,
            session: "chat".to_string(),
            passed,
            checks: vec![
                CheckResult {
                    kind: "turns",
                    expected: "1".to_string(),
                    passed,
                    observed: if passed { None } else { Some("0".to_string()) },
                },
                CheckResult {
                    kind: "outcome",
                    expected: "completed".to_string(),
                    passed: true,
                    observed: None,
                },
            ],
        }
    }

    fn sample_results(passed: bool) -> Vec<CaseResult> {
        vec![CaseResult {
            name: "demo-echo".to_string(),
            passed,
            attempts: vec![sample_attempt(passed)],
        }]
    }

    #[test]
    fn json_and_text_reports_have_the_documented_shape() {
        let passed = render_json(&sample_results(true));
        assert!(passed.contains(r#""ok":true"#), "{passed}");
        assert!(
            passed.contains(r#""summary":{"cases":1,"attempts":1,"passed":1,"failed":0}"#),
            "{passed}"
        );
        assert!(passed.contains(r#""name":"demo-echo""#), "{passed}");
        assert!(
            passed.contains(r#""kind":"turns","expected":"1","passed":true"#),
            "{passed}"
        );
        assert!(!passed.contains("observed"), "{passed}");

        let failed = render_json(&sample_results(false));
        assert!(failed.contains(r#""ok":false"#), "{failed}");
        assert!(
            failed.contains(r#""summary":{"cases":1,"attempts":1,"passed":0,"failed":1}"#),
            "{failed}"
        );
        assert!(
            failed.contains(r#""kind":"turns","expected":"1","passed":false,"observed":"0""#),
            "{failed}"
        );

        let text = render_text(&sample_results(false), 1);
        assert!(text.contains("FAIL demo-echo"), "{text}");
        assert!(
            text.contains("turns expected=\"1\" observed=\"0\""),
            "{text}"
        );
        assert!(
            text.contains("eval behavior: 0 passed, 1 failed (1 cases, 1 attempts)"),
            "{text}"
        );

        let text = render_text(&sample_results(true), 1);
        assert!(text.contains("PASS demo-echo"), "{text}");
        let repeated = render_text(&sample_results(true), 2);
        assert!(repeated.contains("PASS demo-echo#1"), "{repeated}");
    }

    #[test]
    fn junit_report_marks_failures_and_escapes_xml() {
        let passed = render_junit(&sample_results(true), 1);
        assert!(
            passed.contains(
                "<testsuites name=\"wisp-eval\" tests=\"1\" failures=\"0\" errors=\"0\">"
            ),
            "{passed}"
        );
        assert!(
            passed.contains("<testcase classname=\"wisp.eval\" name=\"demo-echo\"/>"),
            "{passed}"
        );
        assert!(!passed.contains("<failure"), "{passed}");

        let failed = render_junit(&sample_results(false), 1);
        assert!(
            failed.contains("tests=\"1\" failures=\"1\" errors=\"0\""),
            "{failed}"
        );
        assert!(
            failed.contains("<failure message=\"turns: expected &quot;1&quot;"),
            "{failed}"
        );
        assert!(
            failed.contains("turns expected=\"1\" observed=\"0\""),
            "{failed}"
        );
        let escaped = render_junit(
            &[CaseResult {
                name: "a<b&c".to_string(),
                passed: false,
                attempts: vec![AttemptResult {
                    attempt: 1,
                    session: "chat".to_string(),
                    passed: false,
                    checks: vec![CheckResult {
                        kind: "assistant_contains",
                        expected: "x<y&z".to_string(),
                        passed: false,
                        observed: Some("bad\nline".to_string()),
                    }],
                }],
            }],
            1,
        );
        assert!(escaped.contains("name=\"a&lt;b&amp;c\""), "{escaped}");
        assert!(escaped.contains("x&lt;y&amp;z"), "{escaped}");
    }

    #[test]
    fn checks_evaluate_stream_facts() {
        fn event(sequence: u64, kind: &str, call: Option<&str>, payload: &[u8]) -> StreamEvent {
            StreamEvent {
                sequence,
                kind: kind.to_string(),
                call: call.map(str::to_string),
                payload: payload.to_vec(),
            }
        }
        let events = vec![
            event(1, "message", None, b"hello "),
            event(2, "message", None, b"world"),
            event(
                3,
                "call-admitted",
                Some("c1"),
                b"tool=fs/read\n{\"path\":\"a\"}",
            ),
            event(4, "message", Some("c1"), b"STUBBED BODY"),
            event(5, "call-settled", Some("c1"), &[0, 0, 0, 0]),
            event(
                6,
                "custom",
                None,
                b"eve/loop-turn-v0\nturn=1 outcome=completed parent=root",
            ),
            event(
                7,
                "custom",
                None,
                b"eve/session-phase-v0\n{\"v\":1,\"phase\":\"DONE\"}",
            ),
        ];
        assert!(evaluate(&Check::AssistantContains("hello world".into()), &events).passed);
        assert!(!evaluate(&Check::AssistantContains("helloworld".into()), &events).passed);
        assert!(evaluate(&Check::AssistantEquals("hello world".into()), &events).passed);
        assert!(evaluate(&Check::ToolCalled("fs/read".into()), &events).passed);
        assert!(!evaluate(&Check::ToolCalled("fs/write".into()), &events).passed);
        assert!(evaluate(&Check::ToolOutputContains("STUBBED".into()), &events).passed);
        assert!(evaluate(&Check::Outcome("completed".into()), &events).passed);
        assert!(!evaluate(&Check::Outcome("failed".into()), &events).passed);
        assert!(evaluate(&Check::Turns(1), &events).passed);
        assert!(!evaluate(&Check::Turns(2), &events).passed);
        let no_marker = vec![event(1, "message", None, b"x")];
        let outcome = evaluate(&Check::Outcome("completed".into()), &no_marker);
        assert!(!outcome.passed);
        assert_eq!(outcome.observed.as_deref(), Some("no turn marker"));
        assert!(is_terminal_phase(&events[6]));
        assert!(!is_terminal_phase(&event(
            0,
            "custom",
            None,
            b"eve/session-phase-v0\n{\"v\":1,\"phase\":\"RUNNING\"}"
        )));
    }
}
