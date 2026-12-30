//! Remote agents (`docs/design/remote-agents-v0.md`).
//!
//! Declaration parsing and validation for `defineRemoteAgent`-style remote
//! agents declared as header-only markdown assets under
//! `.wisp-chat/agents/<name>.md`, discovered beside local briefs. The client,
//! catalog exposure, and authority gate live in this module as well.

use crate::ssrf::{ParsedUrl, Resolver, SystemResolver};
use crate::web_http::{self, ExchangeRequest};
use corelib::ids::PluginId;
use pluginapi::approval::{
    OffloadContent, ParamField, ParamKind, ParamSchema, ToolCatalog, ToolDescriptor, ToolShaping,
};
use pluginapi::registry::{Activator, Contribution, ContributionKind, Disposable, Registry};
use provider::JVal;
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// Suffix of a remote agent's catalog tool name: `<name>__remote`.
pub(crate) const TOOL_SUFFIX: &str = "__remote";
/// Default session-create route appended to the declared base URL.
pub(crate) const DEFAULT_PATH: &str = "/eve/v1/session";
/// Default whole-call deadline in milliseconds.
pub(crate) const DEFAULT_TIMEOUT_MS: u64 = 30_000;
/// Smallest accepted whole-call deadline.
pub(crate) const MIN_TIMEOUT_MS: u64 = 100;
/// Largest accepted whole-call deadline.
pub(crate) const MAX_TIMEOUT_MS: u64 = 300_000;
/// Largest remote agent declaration asset (matches command asset cap).
pub(crate) const MAX_ASSET_BYTES: usize = commands::MAX_ASSET_BYTES as usize;
/// Largest model-facing tool description.
pub(crate) const MAX_DESCRIPTION_BYTES: usize = pluginapi::approval::MAX_DESCRIPTION_BYTES;
/// Largest auth environment variable name.
pub(crate) const MAX_AUTH_ENV_BYTES: usize = 64;
/// Largest session route path.
pub(crate) const MAX_PATH_BYTES: usize = 512;
/// Plugin id owning remote agent tool contributions.
pub(crate) const REMOTE_AGENT_PLUGIN_ID: &str = "remote-agent";
/// Transport-owned User-Agent for remote agent requests.
pub(crate) const USER_AGENT: &str = "wisp remote-agent";
/// Largest number of remote agent declarations loaded per project.
pub(crate) const MAX_REMOTE_AGENTS: usize = 32;
/// Largest remote prompt message in bytes.
pub(crate) const MAX_MESSAGE_BYTES: usize = 8192;
/// Largest session-create response body read in bytes.
pub(crate) const MAX_CREATE_RESPONSE_BYTES: usize = 32 * 1024;
/// Largest one NDJSON stream line in bytes.
pub(crate) const MAX_LINE_BYTES: usize = 512 * 1024;
/// Largest total NDJSON stream body read in bytes.
pub(crate) const MAX_STREAM_BYTES: usize = 2 * 1024 * 1024;
/// Largest final assistant reply returned as the tool result in bytes.
pub(crate) const MAX_REPLY_BYTES: usize = 256 * 1024;
/// Largest non-2xx error body head kept in an error message in bytes.
pub(crate) const MAX_ERROR_BODY_BYTES: usize = 512;

/// One validated remote agent declaration. It holds no credential value:
/// `auth_env` is the name of the variable read at call time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RemoteAgent {
    /// Base URL of the remote deployment, trailing slashes trimmed.
    pub(crate) url: String,
    /// Model-facing description used as the tool description.
    pub(crate) description: String,
    /// Optional environment variable supplying the bearer token.
    pub(crate) auth_env: Option<String>,
    /// Session-create path appended to `url`.
    pub(crate) path: String,
    /// Whole-call deadline in milliseconds.
    pub(crate) timeout_ms: u64,
}

fn agent_err(name: &str, reason: &str) -> String {
    format!("remote agent `{name}`: {reason}")
}

/// Whether raw asset text carries a `@remote` header marker. Any such line
/// routes the file through the strict remote parser so a malformed or
/// conflicting remote declaration is surfaced instead of parsed as a local
/// brief.
pub(crate) fn is_remote_declaration(text: &str) -> bool {
    text.lines()
        .any(|line| line.trim_start().starts_with("> @remote"))
}

fn validate_remote_name(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name.len() > 32
        || !name.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-' || byte == b'_'
        })
    {
        return Err("names use lowercase ASCII letters, digits, `-` or `_` (1..=32 bytes)".into());
    }
    if name == "eve" {
        return Err("name `eve` is reserved for host catalog tools".into());
    }
    if name.contains("__") {
        return Err("name must not contain `__`".into());
    }
    Ok(())
}

fn validate_env_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > MAX_AUTH_ENV_BYTES {
        return Err(format!(
            "auth_env must be an environment variable name of 1..={MAX_AUTH_ENV_BYTES} bytes"
        ));
    }
    let mut bytes = name.bytes();
    let first = bytes.next().unwrap_or(b'0');
    if !(first.is_ascii_alphabetic() || first == b'_')
        || !bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return Err(format!(
            "auth_env must be an environment variable name ([A-Za-z_][A-Za-z0-9_]*, 1..={MAX_AUTH_ENV_BYTES} bytes)"
        ));
    }
    Ok(())
}

fn validate_description(description: &str) -> Result<(), String> {
    if description.is_empty() {
        return Err("description must not be empty".into());
    }
    if description.len() > MAX_DESCRIPTION_BYTES {
        return Err(format!("description exceeds {MAX_DESCRIPTION_BYTES} bytes"));
    }
    if description.chars().any(char::is_control) {
        return Err("description must not contain control characters".into());
    }
    Ok(())
}

fn validate_path(path: &str) -> Result<(), String> {
    if path.is_empty() || path.len() > MAX_PATH_BYTES {
        return Err(format!(
            "path must be 1..={MAX_PATH_BYTES} bytes starting with `/`"
        ));
    }
    if !path.starts_with('/') {
        return Err("path must start with `/`".into());
    }
    if path.ends_with('/') {
        return Err("path must not end with `/`".into());
    }
    if !path.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
        || path.bytes().any(|byte| matches!(byte, b'?' | b'#' | b'\\'))
    {
        return Err("path must be visible ASCII without `?`, `#`, or a backslash".into());
    }
    for segment in path.split('/').skip(1) {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err("path must not contain empty, `.`, or `..` segments".into());
        }
    }
    Ok(())
}

/// Validates one remote declaration under its agent name. The parser calls
/// this after reading the JSON fields, and `AgentIndex::validate` calls it so
/// a manually built definition cannot skip the same rules.
pub(crate) fn validate_remote_agent(name: &str, remote: &RemoteAgent) -> Result<(), String> {
    validate_remote_name(name).map_err(|reason| agent_err(name, &reason))?;
    mcps::openapi::validate_base_url(&remote.url)
        .map_err(|reason| agent_err(name, &format!("url: {reason}")))?;
    validate_description(&remote.description).map_err(|reason| agent_err(name, &reason))?;
    if let Some(env) = &remote.auth_env {
        validate_env_name(env).map_err(|reason| agent_err(name, &reason))?;
    }
    validate_path(&remote.path).map_err(|reason| agent_err(name, &reason))?;
    if remote.timeout_ms < MIN_TIMEOUT_MS || remote.timeout_ms > MAX_TIMEOUT_MS {
        return Err(agent_err(
            name,
            &format!("timeout_ms must be an integer between {MIN_TIMEOUT_MS} and {MAX_TIMEOUT_MS}"),
        ));
    }
    Ok(())
}

fn check_fields(pairs: &[(String, JVal)], allowed: &[&str]) -> Result<(), String> {
    let mut seen = BTreeSet::new();
    for (key, _) in pairs {
        if !seen.insert(key.as_str()) {
            return Err(format!("duplicate field {key:?}"));
        }
        if !allowed.contains(&key.as_str()) {
            return Err(format!("unknown field {key:?}"));
        }
    }
    Ok(())
}

fn field<'a>(pairs: &'a [(String, JVal)], key: &str) -> Option<&'a JVal> {
    pairs
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value)
}

fn required_string(pairs: &[(String, JVal)], key: &str) -> Result<String, String> {
    match field(pairs, key) {
        Some(JVal::Str(value)) => Ok(value.clone()),
        Some(_) => Err(format!("field {key:?} must be a string")),
        None => Err(format!("missing required field {key:?}")),
    }
}

fn optional_string(pairs: &[(String, JVal)], key: &str) -> Result<Option<String>, String> {
    match field(pairs, key) {
        None => Ok(None),
        Some(JVal::Str(value)) => Ok(Some(value.clone())),
        Some(_) => Err(format!("field {key:?} must be a string")),
    }
}

/// Parses one remote agent declaration asset. The file is header-only:
/// `# <name>`, blank lines, exactly one `> @remote: <JSON object>` line,
/// and optionally a `---` separator followed only by whitespace. Any local
/// description line, `@tools` header, or brief body is refused as a conflict.
pub(crate) fn parse_remote_asset(stem: &str, text: &str) -> Result<RemoteAgent, String> {
    let fail = |reason: String| agent_err(stem, &reason);
    if text.len() > MAX_ASSET_BYTES {
        return Err(fail(format!("declaration exceeds {MAX_ASSET_BYTES} bytes")));
    }
    let mut lines = text.lines();
    let title = lines
        .next()
        .ok_or_else(|| fail("missing `# <name>` header".into()))?;
    let name = title
        .strip_prefix("# ")
        .ok_or_else(|| fail("first line must be `# <name>`".into()))?;
    validate_remote_name(name).map_err(&fail)?;
    if name != stem {
        return Err(fail(format!(
            "header name `{name}` differs from file stem `{stem}`"
        )));
    }
    let mut directive: Option<String> = None;
    for line in lines.by_ref() {
        if line.trim().is_empty() {
            continue;
        }
        if line == "---" {
            if lines.any(|rest| !rest.trim().is_empty()) {
                return Err(fail(
                    "has a local brief body; remote agents have no local brief".into(),
                ));
            }
            break;
        }
        if let Some(json) = line.strip_prefix("> @remote:") {
            if directive.is_some() {
                return Err(fail("repeat @remote header".into()));
            }
            let json = json.trim();
            if json.is_empty() {
                return Err(fail("`@remote` requires a JSON object".into()));
            }
            directive = Some(json.to_string());
            continue;
        }
        if line.trim_start().starts_with("> @remote") {
            return Err(fail("`@remote` header is `> @remote: {json}`".into()));
        }
        return Err(fail(format!(
            "header line conflicts with a remote declaration: {line:?}"
        )));
    }
    let Some(json) = directive else {
        return Err(fail("missing `> @remote: {...}` header".into()));
    };
    let value = provider::parse_json(json.as_bytes())
        .map_err(|error| fail(format!("@remote is not valid JSON: {error}")))?;
    let JVal::Obj(pairs) = &value else {
        return Err(fail("@remote must be a JSON object".into()));
    };
    check_fields(
        pairs,
        &["url", "description", "auth_env", "timeout_ms", "path"],
    )
    .map_err(&fail)?;
    let raw_url = required_string(pairs, "url").map_err(&fail)?;
    mcps::openapi::validate_base_url(&raw_url).map_err(|reason| fail(format!("url: {reason}")))?;
    let url = raw_url.trim_end_matches('/').to_string();
    let raw_description = required_string(pairs, "description").map_err(&fail)?;
    let description = raw_description.trim().to_string();
    let auth_env = optional_string(pairs, "auth_env").map_err(&fail)?;
    let timeout_ms = match field(pairs, "timeout_ms") {
        None => DEFAULT_TIMEOUT_MS,
        Some(JVal::Int(raw)) if *raw >= MIN_TIMEOUT_MS as i64 && *raw <= MAX_TIMEOUT_MS as i64 => {
            *raw as u64
        }
        Some(_) => {
            return Err(fail(format!(
                "timeout_ms must be an integer between {MIN_TIMEOUT_MS} and {MAX_TIMEOUT_MS}"
            )))
        }
    };
    let path = optional_string(pairs, "path")
        .map_err(&fail)?
        .unwrap_or_else(|| DEFAULT_PATH.to_string());
    let remote = RemoteAgent {
        url,
        description,
        auth_env,
        path,
        timeout_ms,
    };
    validate_remote_agent(name, &remote)?;
    Ok(remote)
}

/// Model-facing catalog tool name for one remote agent.
pub(crate) fn mapped_tool_name(name: &str) -> String {
    format!("{}{}", name, TOOL_SUFFIX)
}

/// Activation handle for one remote agent tool contribution: execution lives
/// in the shared [`RemoteAgents`] runtime, so activation commits nothing.
#[derive(Debug)]
struct RemoteAgentHandle {
    name: String,
}

impl Disposable for RemoteAgentHandle {
    fn describe(&self) -> String {
        format!("remote agent tool {}", self.name)
    }

    fn dispose(self: Box<Self>) -> Result<(), String> {
        Ok(())
    }
}

#[derive(Debug)]
struct RemoteEntry {
    name: String,
    mapped: String,
    declaration: RemoteAgent,
}

/// Session-scoped remote agents plus their validated catalog.
#[derive(Debug, Default)]
pub(crate) struct RemoteAgents {
    agents: Vec<RemoteEntry>,
    catalog: ToolCatalog,
}

/// Shared ownership between the session and its executor.
pub(crate) type SharedRemoteAgents = Rc<RefCell<RemoteAgents>>;

impl RemoteAgents {
    pub(crate) fn catalog(&self) -> &ToolCatalog {
        &self.catalog
    }

    pub(crate) fn tool_names(&self) -> Vec<String> {
        self.agents
            .iter()
            .map(|entry| entry.mapped.clone())
            .collect()
    }

    pub(crate) fn owns_tool(&self, mapped: &str) -> bool {
        self.agents.iter().any(|entry| entry.mapped == mapped)
    }

    /// Executes one remote agent tool call. Call only after the approval gate
    /// allows the mapped name; a denied call never reaches here and never
    /// opens a socket.
    pub(crate) fn execute(&self, mapped: &str, args: &[u8]) -> Result<Vec<u8>, String> {
        let Some(entry) = self.agents.iter().find(|entry| entry.mapped == mapped) else {
            return Err(format!("unknown remote agent tool {mapped:?}"));
        };
        let message = parse_message_args(&entry.name, args)?;
        let auth = read_auth(&entry.name, &entry.declaration)?;
        execute_remote(&entry.name, &entry.declaration, &message, auth)
    }
}

/// Builds the remote agent catalog from discovered agent definitions. Invalid
/// declarations, name collisions, and broken catalogs yield notices while
/// valid siblings still load.
pub(crate) fn build_runtime(
    agents: &crate::agents::AgentIndex,
    existing_names: &[String],
) -> (RemoteAgents, Vec<String>) {
    let declared: Vec<&crate::agents::AgentDef> = agents
        .list()
        .into_iter()
        .filter(|def| def.remote.is_some())
        .collect();
    if declared.len() > MAX_REMOTE_AGENTS {
        return (
            RemoteAgents::default(),
            vec![format!(
                "remote agents disabled: more than {MAX_REMOTE_AGENTS} remote declarations"
            )],
        );
    }
    let existing: BTreeSet<&str> = existing_names.iter().map(String::as_str).collect();
    let mut staged: BTreeSet<String> = BTreeSet::new();
    let mut notifications = Vec::new();
    let mut entries: Vec<RemoteEntry> = Vec::new();
    for def in declared {
        let Some(remote) = &def.remote else {
            continue;
        };
        let declaration = match remote {
            Ok(declaration) => declaration,
            Err(error) => {
                notifications.push(error.clone());
                continue;
            }
        };
        if let Err(error) = crate::agents::AgentIndex::validate(def) {
            notifications.push(error);
            continue;
        }
        let mapped = mapped_tool_name(&def.name);
        if existing.contains(mapped.as_str()) || !staged.insert(mapped.clone()) {
            notifications.push(format!(
                "remote agent `{}`: tool {mapped:?} collides with a cataloged tool; not loaded",
                def.name
            ));
            continue;
        }
        entries.push(RemoteEntry {
            name: def.name.clone(),
            mapped,
            declaration: declaration.clone(),
        });
    }
    let catalog = match catalog_for(&entries) {
        Ok(catalog) => catalog,
        Err(error) => {
            return (
                RemoteAgents::default(),
                vec![format!("remote agents disabled: {error}")],
            );
        }
    };
    for entry in &entries {
        notifications.push(format!(
            "remote agents: loaded {} (tool {})",
            entry.name, entry.mapped
        ));
    }
    (
        RemoteAgents {
            agents: entries,
            catalog,
        },
        notifications,
    )
}

fn catalog_for(entries: &[RemoteEntry]) -> Result<ToolCatalog, String> {
    let mut contributions = Vec::new();
    let mut descriptors = Vec::new();
    for entry in entries {
        contributions.push(Contribution {
            models: Vec::new(),
            kind: ContributionKind::Tool,
            name: entry.mapped.clone(),
        });
        descriptors.push(ToolDescriptor {
            name: entry.mapped.clone(),
            description: entry.declaration.description.clone(),
            params: ParamSchema {
                required: vec![ParamField {
                    name: "message".to_string(),
                    kind: ParamKind::String,
                }],
                optional: Vec::new(),
            },
            shaping: ToolShaping {
                offload: Some(OffloadContent::default()),
                ..ToolShaping::default()
            },
        });
    }
    if contributions.is_empty() {
        return Ok(ToolCatalog::default());
    }
    let mut registry = Registry::new();
    let id = PluginId::new(REMOTE_AGENT_PLUGIN_ID).expect("static remote-agent plugin id");
    let staged = registry
        .stage(id, contributions)
        .map_err(|error| format!("remote agent tools stage: {error}"))?;
    let activators: Vec<Activator> = staged
        .manifest()
        .contributions
        .iter()
        .map(|contribution| {
            let name = contribution.name.clone();
            let activator: Activator =
                Box::new(move || Ok(Box::new(RemoteAgentHandle { name }) as Box<dyn Disposable>));
            activator
        })
        .collect();
    registry
        .activate(staged, activators)
        .map_err(|error| format!("remote agent tools activate: {error}"))?;
    ToolCatalog::build(&registry, descriptors)
        .map_err(|error| format!("remote agent catalog build: {error}"))
}

fn parse_message_args(agent: &str, args: &[u8]) -> Result<String, String> {
    let value = provider::parse_json(args)
        .map_err(|_| agent_err(agent, "arguments must be a JSON object"))?;
    let JVal::Obj(pairs) = value else {
        return Err(agent_err(agent, "arguments must be a JSON object"));
    };
    let mut message: Option<String> = None;
    for (key, value) in pairs {
        if key != "message" {
            return Err(agent_err(agent, &format!("unknown field {key:?}")));
        }
        if message.is_some() {
            return Err(agent_err(agent, "duplicate field \"message\""));
        }
        match value {
            JVal::Str(text) => message = Some(text),
            _ => return Err(agent_err(agent, "field \"message\" must be a string")),
        }
    }
    let Some(raw) = message else {
        return Err(agent_err(agent, "missing required field \"message\""));
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(agent_err(agent, "message must not be empty"));
    }
    if trimmed.len() > MAX_MESSAGE_BYTES {
        return Err(agent_err(
            agent,
            &format!("message exceeds {MAX_MESSAGE_BYTES} bytes"),
        ));
    }
    if trimmed.contains('\0') {
        return Err(agent_err(agent, "message must not contain a NUL byte"));
    }
    if trimmed.starts_with('/') || trimmed.starts_with('!') {
        return Err(agent_err(
            agent,
            "message starts with '/' or '!': a remote call is a prompt, not a session command",
        ));
    }
    Ok(trimmed.to_string())
}

struct OutboundAuth {
    header: Option<String>,
    secrets: Vec<String>,
}

fn valid_header_value(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte == b'\t' || (0x20..=0x7e).contains(&byte))
}

fn read_auth(agent: &str, remote: &RemoteAgent) -> Result<OutboundAuth, String> {
    let Some(env) = &remote.auth_env else {
        return Ok(OutboundAuth {
            header: None,
            secrets: Vec::new(),
        });
    };
    let value = match std::env::var(env) {
        Ok(value) => value,
        Err(std::env::VarError::NotPresent) => {
            return Err(agent_err(
                agent,
                &format!("auth environment variable {env} is unset"),
            ))
        }
        Err(std::env::VarError::NotUnicode(_)) => {
            return Err(agent_err(
                agent,
                &format!("auth environment variable {env} is not valid UTF-8"),
            ))
        }
    };
    if value.trim().is_empty() {
        return Err(agent_err(
            agent,
            &format!("auth environment variable {env} is unset or empty"),
        ));
    }
    let header = format!("Bearer {value}");
    if !valid_header_value(&header) {
        return Err(agent_err(
            agent,
            &format!("auth environment variable {env} contains header-unsafe characters"),
        ));
    }
    Ok(OutboundAuth {
        header: Some(header),
        secrets: vec![value],
    })
}

fn redact(text: &str, secrets: &[String]) -> String {
    let mut out = text.to_string();
    for secret in secrets {
        if secret.is_empty() {
            continue;
        }
        if out.contains(secret.as_str()) {
            out = out.replace(secret.as_str(), "[redacted]");
        }
    }
    out
}

fn percent_encode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for &byte in raw.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn resolve_endpoint(endpoint: &ParsedUrl, deadline: Instant) -> Result<Vec<SocketAddr>, String> {
    if let Some(ip) = endpoint.literal_ip() {
        return Ok(vec![SocketAddr::new(ip, endpoint.port)]);
    }
    let resolver = SystemResolver;
    resolver.resolve(&endpoint.host, endpoint.port, deadline)
}

fn endpoint_url(agent: &str, remote: &RemoteAgent, suffix: &str) -> Result<ParsedUrl, String> {
    let url = format!("{}{}{}", remote.url, remote.path, suffix);
    ParsedUrl::parse(&url)
        .map_err(|reason| agent_err(agent, &format!("invalid endpoint URL: {reason}")))
}

fn http_response_error(
    agent: &str,
    status: u16,
    reason: &str,
    body: &[u8],
    secrets: &[String],
) -> String {
    let reason_text = mcps::openapi::clean_error_body(redact(reason, secrets).as_bytes(), 128);
    let mut message = format!("HTTP {status}");
    if !reason_text.is_empty() {
        message.push(' ');
        message.push_str(&reason_text);
    }
    if (300..400).contains(&status) {
        message.push_str(" redirect; redirects are not followed");
    } else {
        let raw_body = String::from_utf8_lossy(body);
        let redacted_body = redact(&raw_body, secrets);
        let body_head =
            mcps::openapi::clean_error_body(redacted_body.as_bytes(), MAX_ERROR_BODY_BYTES);
        if !body_head.is_empty() {
            message.push_str(": ");
            message.push_str(&body_head);
        }
    }
    agent_err(agent, &redact(&message, secrets))
}

fn transport_error(
    agent: &str,
    timeout_ms: u64,
    secrets: &[String],
    error: &str,
    session_create: bool,
) -> String {
    let cleaned = redact(error, secrets);
    if cleaned.contains("timed out") {
        return agent_err(agent, &format!("timed out after {timeout_ms}ms"));
    }
    if session_create && cleaned.contains("exceeds the bound") {
        return agent_err(
            agent,
            &format!("session create response exceeds {MAX_CREATE_RESPONSE_BYTES} bytes"),
        );
    }
    let reason = mcps::openapi::clean_error_body(cleaned.as_bytes(), MAX_ERROR_BODY_BYTES);
    agent_err(agent, &format!("unreachable: {reason}"))
}

fn stream_transport_error(agent: &str, timeout_ms: u64, secrets: &[String], error: &str) -> String {
    let cleaned = redact(error, secrets);
    if cleaned.contains("timed out") {
        return agent_err(agent, &format!("timed out after {timeout_ms}ms"));
    }
    if cleaned.contains("response line exceeds the cap") {
        return agent_err(
            agent,
            &format!("stream line exceeds {MAX_LINE_BYTES} bytes"),
        );
    }
    if cleaned.contains("response body exceeds the cap") {
        return agent_err(agent, &format!("stream exceeds {MAX_STREAM_BYTES} bytes"));
    }
    let reason = mcps::openapi::clean_error_body(cleaned.as_bytes(), MAX_ERROR_BODY_BYTES);
    agent_err(agent, &format!("unreachable: {reason}"))
}

fn parse_create_response(agent: &str, body: &[u8]) -> Result<String, String> {
    let value = provider::parse_json(body).map_err(|_| {
        agent_err(
            agent,
            "invalid session create response: body is not valid JSON",
        )
    })?;
    let JVal::Obj(pairs) = &value else {
        return Err(agent_err(
            agent,
            "invalid session create response: body must be a JSON object",
        ));
    };
    let mut session: Option<String> = None;
    for (key, value) in pairs {
        if key != "sessionId" {
            continue;
        }
        if session.is_some() {
            return Err(agent_err(
                agent,
                "invalid session create response: duplicate sessionId",
            ));
        }
        match value {
            JVal::Str(text) => session = Some(text.clone()),
            _ => {
                return Err(agent_err(
                    agent,
                    "invalid session create response: sessionId must be a string",
                ))
            }
        }
    }
    let Some(session_id) = session else {
        return Err(agent_err(
            agent,
            "invalid session create response: missing sessionId",
        ));
    };
    if !corelib::ids::is_valid_id_syntax(&session_id) {
        return Err(agent_err(
            agent,
            "invalid session create response: sessionId is not a valid session id",
        ));
    }
    Ok(session_id)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RemotePhaseOutcome {
    Done,
    Failed,
}

struct StreamCollector {
    agent: String,
    outcome: Option<RemotePhaseOutcome>,
    current: String,
    last_line: Option<String>,
    last_nonblank: Option<String>,
}

impl StreamCollector {
    fn new(agent: &str) -> Self {
        Self {
            agent: agent.to_string(),
            outcome: None,
            current: String::new(),
            last_line: None,
            last_nonblank: None,
        }
    }

    fn flush(&mut self) {
        if self.current.is_empty() {
            return;
        }
        let line = std::mem::take(&mut self.current);
        if !line.trim().is_empty() {
            self.last_nonblank = Some(line.clone());
        }
        self.last_line = Some(line);
    }

    fn on_line(&mut self, line: &[u8]) -> Result<bool, String> {
        let error = |reason: &str| agent_err(&self.agent, reason);
        let Ok(text) = std::str::from_utf8(line) else {
            return Err(error("malformed NDJSON line: not UTF-8"));
        };
        if text.trim().is_empty() {
            return Ok(false);
        }
        let value =
            provider::parse_json(text.as_bytes()).map_err(|_| error("malformed NDJSON line"))?;
        let JVal::Obj(pairs) = &value else {
            return Err(error("malformed NDJSON line"));
        };
        let get = |key: &str| {
            pairs
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value)
        };
        match get("schema") {
            Some(JVal::Str(schema)) if schema == frontend::events_json::SESSION_EVENT_SCHEMA => {}
            _ => return Ok(false),
        }
        let Some(_sequence) = get("sequence").and_then(JVal::as_u64) else {
            return Err(error(
                "malformed stream event: sequence must be a non-negative integer",
            ));
        };
        let Some(kind) = get("kind").and_then(JVal::as_str) else {
            return Err(error("malformed stream event: kind must be a string"));
        };
        let call = match get("call") {
            Some(JVal::Null) => None,
            Some(JVal::Str(call)) => Some(call.as_str()),
            _ => {
                return Err(error(
                    "malformed stream event: call must be null or a string",
                ))
            }
        };
        let Some(payload_text) = get("payload").and_then(JVal::as_str) else {
            return Err(error(
                "malformed stream event: payload must be a base64 string",
            ));
        };
        let Some(payload) = corelib::envelope::b64_decode(payload_text) else {
            return Err(error("malformed stream event: payload is not base64"));
        };
        if kind == "message" && call.is_none() {
            let text = String::from_utf8(payload)
                .map_err(|_| error("malformed stream event: assistant message is not UTF-8"))?;
            self.current.push_str(&text);
            return Ok(false);
        }
        self.flush();
        if kind == "custom" {
            if let Some(phase) = looplib::SessionPhase::parse_payload(&payload) {
                match phase {
                    looplib::SessionPhase::Done => {
                        self.outcome = Some(RemotePhaseOutcome::Done);
                        return Ok(true);
                    }
                    looplib::SessionPhase::Failed => {
                        self.outcome = Some(RemotePhaseOutcome::Failed);
                        return Ok(true);
                    }
                    looplib::SessionPhase::Running | looplib::SessionPhase::WaitingForHuman => {}
                }
            }
        }
        Ok(false)
    }

    fn reply(mut self) -> Option<String> {
        self.flush();
        self.last_nonblank.or(self.last_line)
    }
}

fn execute_remote(
    agent: &str,
    remote: &RemoteAgent,
    message: &str,
    auth: OutboundAuth,
) -> Result<Vec<u8>, String> {
    let OutboundAuth { header, secrets } = auth;
    let create_endpoint = endpoint_url(agent, remote, "")?;
    let deadline = Instant::now() + Duration::from_millis(remote.timeout_ms);
    let addrs = resolve_endpoint(&create_endpoint, deadline)
        .map_err(|reason| transport_error(agent, remote.timeout_ms, &secrets, &reason, false))?;
    let host_header = create_endpoint.host_header();
    let body = format!("{{\"message\":{}}}", provider::esc(message));
    let mut create_headers: Vec<(&str, &str)> = vec![
        ("Accept", "application/json"),
        ("Accept-Encoding", "identity"),
    ];
    if let Some(value) = header.as_deref() {
        create_headers.push(("Authorization", value));
    }
    let created = web_http::exchange(&ExchangeRequest {
        method: "POST",
        scheme: &create_endpoint.scheme,
        tls_name: &create_endpoint.host,
        host_header: &host_header,
        path: &create_endpoint.path,
        user_agent: USER_AGENT,
        addrs: &addrs,
        headers: &create_headers,
        body: Some(body.as_bytes()),
        content_type: None,
        max_body: MAX_CREATE_RESPONSE_BYTES,
        truncate_body: false,
        deadline,
    })
    .map_err(|reason| transport_error(agent, remote.timeout_ms, &secrets, &reason, true))?;
    if !(200..300).contains(&created.head.status) {
        return Err(http_response_error(
            agent,
            created.head.status,
            &created.head.reason,
            &created.body,
            &secrets,
        ));
    }
    let session_id = parse_create_response(agent, &created.body)?;
    let suffix = format!("/{}/stream?follow=true", percent_encode(&session_id));
    let stream_endpoint = endpoint_url(agent, remote, &suffix)?;
    let stream_host_header = stream_endpoint.host_header();
    let mut stream_headers: Vec<(&str, &str)> = vec![
        ("Accept", "application/x-ndjson"),
        ("Accept-Encoding", "identity"),
    ];
    if let Some(value) = header.as_deref() {
        stream_headers.push(("Authorization", value));
    }
    let mut collector = StreamCollector::new(agent);
    let exchange = web_http::exchange_lines(
        &ExchangeRequest {
            method: "GET",
            scheme: &stream_endpoint.scheme,
            tls_name: &stream_endpoint.host,
            host_header: &stream_host_header,
            path: &stream_endpoint.path,
            user_agent: USER_AGENT,
            addrs: &addrs,
            headers: &stream_headers,
            body: None,
            content_type: None,
            max_body: MAX_CREATE_RESPONSE_BYTES,
            truncate_body: false,
            deadline,
        },
        MAX_LINE_BYTES,
        MAX_STREAM_BYTES,
        MAX_ERROR_BODY_BYTES,
        &mut |line| collector.on_line(line),
    );
    let (head, error_body) = match exchange {
        Ok(response) => response,
        Err(error) => {
            let prefix = format!("remote agent `{agent}`:");
            if error.starts_with(&prefix) {
                return Err(error);
            }
            return Err(stream_transport_error(
                agent,
                remote.timeout_ms,
                &secrets,
                &error,
            ));
        }
    };
    if !(200..300).contains(&head.status) {
        return Err(http_response_error(
            agent,
            head.status,
            &head.reason,
            &error_body,
            &secrets,
        ));
    }
    let outcome = collector.outcome;
    match outcome {
        None => Err(agent_err(agent, "stream ended without a terminal phase")),
        Some(RemotePhaseOutcome::Failed) => Err(agent_err(agent, "remote turn failed")),
        Some(RemotePhaseOutcome::Done) => {
            let Some(reply) = collector.reply() else {
                return Err(agent_err(
                    agent,
                    "remote turn completed without assistant text",
                ));
            };
            if reply.len() > MAX_REPLY_BYTES {
                return Err(agent_err(
                    agent,
                    &format!("reply exceeds {MAX_REPLY_BYTES} bytes"),
                ));
            }
            Ok(reply.into_bytes())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn directive(extra: &str) -> String {
        format!(
            "# weather\n> @remote: {{\"url\":\"https://weather-agent.example.com\",\"description\":\"Answers weather questions.\"{extra}}}\n"
        )
    }

    #[test]
    fn parses_a_valid_remote_declaration_and_defaults() {
        let remote = parse_remote_asset("weather", &directive("")).expect("valid declaration");
        assert_eq!(remote.url, "https://weather-agent.example.com");
        assert_eq!(remote.description, "Answers weather questions.");
        assert_eq!(remote.auth_env, None);
        assert_eq!(remote.path, "/eve/v1/session");
        assert_eq!(remote.timeout_ms, DEFAULT_TIMEOUT_MS);
    }

    #[test]
    fn parses_optional_auth_timeout_path_and_empty_separator() {
        let text = "# weather\n> @remote: {\"url\":\"http://127.0.0.1:8080/base/\",\"description\":\" Answers weather. \",\"auth_env\":\"WEATHER_TOKEN\",\"timeout_ms\":100,\"path\":\"/v1/session\"}\n\n---\n   \n";
        let remote = parse_remote_asset("weather", text).expect("valid declaration");
        assert_eq!(remote.url, "http://127.0.0.1:8080/base");
        assert_eq!(remote.description, "Answers weather.");
        assert_eq!(remote.auth_env.as_deref(), Some("WEATHER_TOKEN"));
        assert_eq!(remote.timeout_ms, 100);
        assert_eq!(remote.path, "/v1/session");
    }

    #[test]
    fn refuses_missing_url_and_description_and_unknown_fields() {
        for (body, reason) in [
            (r#"{"description":"d"}"#, "missing required field \"url\""),
            (
                r#"{"url":"https://example.com"}"#,
                "missing required field \"description\"",
            ),
            (
                r#"{"url":"https://example.com","description":"d","bogus":1}"#,
                "unknown field \"bogus\"",
            ),
            (
                r#"{"url":"https://example.com","url":"https://example.com","description":"d"}"#,
                "duplicate field",
            ),
            (
                r#"{"url":42,"description":"d"}"#,
                "field \"url\" must be a string",
            ),
            (
                r#"{"url":"https://example.com","description":"   "}"#,
                "description must not be empty",
            ),
            (
                r#"{"url":"https://example.com","description":"bad\nline"}"#,
                "control characters",
            ),
        ] {
            let text = format!("# weather\n> @remote: {body}\n");
            let error = parse_remote_asset("weather", &text).expect_err("refused");
            assert!(error.contains(reason), "{reason}: {error}");
        }
    }

    #[test]
    fn refuses_bad_url_schemes_and_non_loopback_http() {
        for (url, reason) in [
            ("ftp://example.com", "url scheme"),
            ("http://example.com", "loopback"),
            ("https://user:pass@example.com", "userinfo"),
            ("https://example.com/?q=1", "query"),
            ("https://example.com/#frag", "fragment"),
            ("https://example.com/with space", "whitespace"),
        ] {
            let text = directive("").replace("https://weather-agent.example.com", url);
            let error = parse_remote_asset("weather", &text).expect_err("refused");
            assert!(error.contains(reason), "{url}: {error}");
        }
        assert!(parse_remote_asset(
            "weather",
            "# weather\n> @remote: {\"url\":\"http://localhost:9\",\"description\":\"d\"}\n"
        )
        .is_ok());
        assert!(parse_remote_asset(
            "weather",
            "# weather\n> @remote: {\"url\":\"http://[::1]:9\",\"description\":\"d\"}\n"
        )
        .is_ok());
    }

    #[test]
    fn refuses_bad_auth_env_timeout_and_path() {
        for (extra, reason) in [
            (r#","auth_env":"1BAD""#, "auth_env"),
            (r#","auth_env":"bad name""#, "auth_env"),
            (r#","auth_env":42"#, "field \"auth_env\""),
            (r#","timeout_ms":99"#, "timeout_ms"),
            (r#","timeout_ms":300001"#, "timeout_ms"),
            (r#","timeout_ms":"1000""#, "timeout_ms"),
            (r#","path":"eve/v1/session""#, "path must start"),
            (r#","path":"/eve/v1/session/""#, "must not end"),
            (r#","path":"/eve//session""#, "empty"),
            (r#","path":"/eve/../session""#, "`..`"),
            (r#","path":"/eve/session?x=1""#, "`?`"),
        ] {
            let text = directive(extra);
            let error = parse_remote_asset("weather", &text).expect_err("refused");
            assert!(error.contains(reason), "{extra}: {error}");
        }
    }

    #[test]
    fn refuses_local_briefs_extra_headers_and_bad_names() {
        let with_body = format!("{}---\nlocal brief body\n", directive(""));
        let error = parse_remote_asset("weather", &with_body).expect_err("refused");
        assert!(error.contains("local brief"), "{error}");

        let with_description =
            directive("").replace("# weather\n", "# weather\n> local description line\n");
        let error = parse_remote_asset("weather", &with_description).expect_err("refused");
        assert!(error.contains("conflicts"), "{error}");

        let with_tools =
            directive("").replace("# weather\n", "# weather\n> @tools: [\"fs/read\"]\n");
        let error = parse_remote_asset("weather", &with_tools).expect_err("refused");
        assert!(error.contains("conflicts"), "{error}");

        let repeated = format!("{}> @remote: {{}}\n", directive(""));
        let error = parse_remote_asset("weather", &repeated).expect_err("refused");
        assert!(error.contains("repeat @remote"), "{error}");

        let mismatch = directive("").replace("# weather", "# other");
        let error = parse_remote_asset("weather", &mismatch).expect_err("refused");
        assert!(error.contains("file stem"), "{error}");

        for name in ["eve", "has__double", "Bad", "a b", ""] {
            let text = directive("").replace("# weather", &format!("# {name}"));
            let error = parse_remote_asset(name, &text).expect_err("refused");
            assert!(
                error.contains("name") || error.contains("header"),
                "{name:?}: {error}"
            );
        }
        let long_name = "a".repeat(33);
        let text = directive("").replace("# weather", &format!("# {long_name}"));
        let error = parse_remote_asset(&long_name, &text).expect_err("refused");
        assert!(error.contains("32"), "{error}");
    }

    #[test]
    fn discovery_distinguishes_local_and_remote_agents() {
        let root = testsupport::scratch::scratch("wisp-remote-discovery");
        let dir = root.as_path().join("agents");
        std::fs::create_dir_all(&dir).expect("agents dir");
        std::fs::write(
            dir.join("reviewer.md"),
            "# reviewer\n> Reviews diffs.\n---\nRead the diff carefully.\n",
        )
        .expect("local writes");
        std::fs::write(
            dir.join("weather.md"),
            directive(r#","auth_env":"WEATHER_TOKEN""#),
        )
        .expect("remote writes");
        std::fs::write(
            dir.join("broken.md"),
            "# broken\n> @remote: {\"url\":\"ftp://x\",\"description\":\"d\"}\n",
        )
        .expect("broken writes");
        let index = crate::agents::AgentIndex::from_directory(&dir);
        let local = index.get("reviewer").expect("local discovered");
        assert!(local.remote.is_none());
        assert!(crate::agents::AgentIndex::validate(local).is_ok());
        let remote = index.get("weather").expect("remote discovered");
        assert!(matches!(&remote.remote, Some(Ok(_))));
        assert!(crate::agents::AgentIndex::validate(remote).is_ok());
        let broken = index.get("broken").expect("invalid remote stays listed");
        let error = crate::agents::AgentIndex::validate(broken).expect_err("refused");
        assert!(
            error.contains("scheme") || error.contains("http"),
            "{error}"
        );
    }

    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpListener, TcpStream};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread::{self, JoinHandle};

    struct EnvGuard {
        name: &'static str,
        previous: Option<std::ffi::OsString>,
    }

    impl EnvGuard {
        fn set(name: &'static str, value: &str) -> Self {
            let previous = std::env::var_os(name);
            std::env::set_var(name, value);
            Self { name, previous }
        }

        fn remove(name: &'static str) -> Self {
            let previous = std::env::var_os(name);
            std::env::remove_var(name);
            Self { name, previous }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match &self.previous {
                Some(value) => std::env::set_var(self.name, value),
                None => std::env::remove_var(self.name),
            }
        }
    }

    fn write_remote_agent(project: &std::path::Path, name: &str, url: &str, extra: &str) {
        let dir = project.join(".wisp-chat").join("agents");
        std::fs::create_dir_all(&dir).expect("agents dir");
        std::fs::write(
            dir.join(format!("{name}.md")),
            format!(
                "# {name}\n> @remote: {{\"url\":{},\"description\":\"Answers weather questions.\"{extra}}}\n",
                provider::esc(url)
            ),
        )
        .expect("remote agent writes");
    }

    fn runtime_for(project: &std::path::Path) -> (RemoteAgents, Vec<String>) {
        let index =
            crate::agents::AgentIndex::from_directory(&project.join(".wisp-chat").join("agents"));
        build_runtime(&index, &[])
    }

    struct FixtureServer {
        addr: SocketAddr,
        requests: Arc<Mutex<Vec<String>>>,
        stop: Arc<AtomicBool>,
        handle: Option<JoinHandle<()>>,
    }

    impl FixtureServer {
        fn start<F>(handler: F) -> Self
        where
            F: Fn(&str, &mut TcpStream) + Send + Sync + 'static,
        {
            let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind loopback fixture");
            let addr = listener.local_addr().expect("listener address");
            listener
                .set_nonblocking(true)
                .expect("nonblocking listener");
            let requests: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
            let stop = Arc::new(AtomicBool::new(false));
            let thread_requests = Arc::clone(&requests);
            let thread_stop = Arc::clone(&stop);
            let handler = Arc::new(handler);
            let handle = thread::spawn(move || {
                while !thread_stop.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let requests = Arc::clone(&thread_requests);
                            let handler = Arc::clone(&handler);
                            thread::spawn(move || {
                                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                                let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                                let request = read_fixture_request(&mut stream);
                                {
                                    let mut recorded =
                                        requests.lock().expect("fixture requests lock");
                                    recorded.push(request.clone());
                                }
                                handler(&request, &mut stream);
                            });
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(2));
                        }
                        Err(_) => break,
                    }
                }
            });
            Self {
                addr,
                requests,
                stop,
                handle: Some(handle),
            }
        }

        fn addr(&self) -> SocketAddr {
            self.addr
        }

        fn requests(&self) -> Vec<String> {
            self.requests.lock().expect("fixture requests lock").clone()
        }
    }

    impl Drop for FixtureServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    fn read_fixture_request(stream: &mut TcpStream) -> String {
        let mut request = Vec::new();
        let mut buffer = [0u8; 4096];
        loop {
            match stream.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => {
                    request.extend_from_slice(&buffer[..count]);
                    if let Some(split) = request.windows(4).position(|window| window == b"\r\n\r\n")
                    {
                        let head_end = split + 4;
                        let head = String::from_utf8_lossy(&request[..head_end]).into_owned();
                        let length = head
                            .lines()
                            .find_map(|line| {
                                line.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .and_then(|value| value.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        while request.len() < head_end + length {
                            match stream.read(&mut buffer) {
                                Ok(0) => break,
                                Ok(count) => request.extend_from_slice(&buffer[..count]),
                                Err(_) => break,
                            }
                        }
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        String::from_utf8_lossy(&request).into_owned()
    }

    fn write_response(stream: &mut TcpStream, status: &str, body: &[u8]) {
        let head = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(body);
        let _ = stream.flush();
    }

    fn write_ndjson(stream: &mut TcpStream, lines: &[String]) {
        let _ = stream.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nConnection: close\r\n\r\n",
        );
        for line in lines {
            if stream.write_all(line.as_bytes()).is_err() {
                return;
            }
        }
        let _ = stream.flush();
    }

    fn write_ndjson_chunked(stream: &mut TcpStream, lines: &[String]) {
        let _ = stream.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
        );
        for line in lines {
            let _ = write!(stream, "{:x}\r\n{}\r\n", line.len(), line);
        }
        let _ = stream.write_all(b"0\r\n\r\n");
        let _ = stream.flush();
    }

    fn event_line(sequence: u64, kind: &str, call: Option<&str>, payload: &[u8]) -> String {
        let call_json = match call {
            Some(call) => provider::esc(call),
            None => "null".to_string(),
        };
        format!(
            "{{\"schema\":\"eve/session-events-v0\",\"sequence\":{sequence},\"kind\":{},\"call\":{call_json},\"payload\":{}}}\n",
            provider::esc(kind),
            provider::esc(&corelib::b64_encode(payload)),
        )
    }

    fn phase_payload(phase: &str) -> Vec<u8> {
        format!("eve/session-phase-v0\n{{\"v\":1,\"phase\":\"{phase}\"}}").into_bytes()
    }

    fn success_lines(reply: &str) -> Vec<String> {
        vec![
            event_line(1, "custom", None, b"eve/chat-user-v0\nhello remote"),
            event_line(2, "message", None, b"draft answer"),
            event_line(3, "call-admitted", Some("c-1"), b"tool=fs/read"),
            event_line(4, "message", Some("c-1"), b"tool output"),
            event_line(5, "call-settled", Some("c-1"), &[0, 0, 0, 0]),
            event_line(
                6,
                "custom",
                None,
                b"eve/loop-turn-v0\nturn=1 outcome=completed parent=root",
            ),
            event_line(7, "message", None, b"final "),
            event_line(8, "message", None, reply.as_bytes()),
            event_line(9, "custom", None, &phase_payload("DONE")),
        ]
    }

    fn respond_create_ok(stream: &mut TcpStream, session_id: &str) {
        write_response(
            stream,
            "202 Accepted",
            format!(
                "{{\"ok\":true,\"sessionId\":{}}}",
                provider::esc(session_id)
            )
            .as_bytes(),
        );
    }

    fn standard_server(lines: Vec<String>) -> FixtureServer {
        let lines = Arc::new(lines);
        FixtureServer::start(move |request, stream| {
            let first = request.lines().next().unwrap_or("");
            if first.starts_with("POST /eve/v1/session ") {
                respond_create_ok(stream, "chat");
            } else if first.starts_with("GET /eve/v1/session/chat/stream?follow=true ") {
                write_ndjson(stream, &lines);
            } else {
                write_response(stream, "404 Not Found", b"missing");
            }
        })
    }

    #[test]
    fn successful_call_creates_a_session_and_extracts_the_last_assistant_line() {
        let server = standard_server(success_lines("answer"));
        let root = testsupport::scratch::scratch("wisp-remote-ok");
        let project = root.as_path();
        write_remote_agent(project, "weather", &format!("http://{}", server.addr()), "");
        let (runtime, notices) = runtime_for(project);
        assert!(
            notices
                .iter()
                .any(|notice| notice.contains("loaded weather")),
            "{notices:?}"
        );
        let output = runtime
            .execute("weather__remote", br#"{"message":"  hello remote  "}"#)
            .expect("remote call succeeds");
        assert_eq!(String::from_utf8(output).unwrap(), "final answer");
        let requests = server.requests();
        assert_eq!(requests.len(), 2, "one create and one stream: {requests:?}");
        assert!(
            requests[0].starts_with("POST /eve/v1/session HTTP/1.1\r\n"),
            "{}",
            requests[0]
        );
        assert!(
            requests[0].ends_with("\r\n\r\n{\"message\":\"hello remote\"}"),
            "trimmed message body: {}",
            requests[0]
        );
        assert!(
            requests[1].starts_with("GET /eve/v1/session/chat/stream?follow=true HTTP/1.1\r\n"),
            "{}",
            requests[1]
        );
        assert!(requests[1].contains("Accept: application/x-ndjson\r\n"));
    }

    #[test]
    fn chunked_stream_and_percent_encoded_session_id_work() {
        let lines = success_lines("chunked answer");
        let server = FixtureServer::start(move |request, stream| {
            let first = request.lines().next().unwrap_or("");
            if first.starts_with("POST /eve/v1/session ") {
                respond_create_ok(stream, "chat 1");
            } else if first.starts_with("GET /eve/v1/session/chat%201/stream?follow=true ") {
                write_ndjson_chunked(stream, &lines);
            } else {
                write_response(stream, "404 Not Found", b"missing");
            }
        });
        let root = testsupport::scratch::scratch("wisp-remote-chunked");
        let project = root.as_path();
        write_remote_agent(project, "weather", &format!("http://{}", server.addr()), "");
        let (runtime, _) = runtime_for(project);
        let output = runtime
            .execute("weather__remote", br#"{"message":"hi"}"#)
            .expect("chunked stream succeeds");
        assert_eq!(String::from_utf8(output).unwrap(), "final chunked answer");
    }

    #[test]
    fn auth_is_read_from_the_named_env_at_call_time_and_never_logged() {
        let server = standard_server(success_lines("ok"));
        let root = testsupport::scratch::scratch("wisp-remote-auth");
        let project = root.as_path();
        write_remote_agent(
            project,
            "weather",
            &format!("http://{}", server.addr()),
            r#","auth_env":"WISP_TEST_REMOTE_AUTH""#,
        );
        let _removed = EnvGuard::remove("WISP_TEST_REMOTE_AUTH");
        let (runtime, notices) = runtime_for(project);
        assert!(!notices.iter().any(|notice| notice.contains("cred")));
        let error = runtime
            .execute("weather__remote", br#"{"message":"hi"}"#)
            .expect_err("unset env fails before any socket");
        assert!(
            error.contains("WISP_TEST_REMOTE_AUTH") && error.contains("unset"),
            "{error}"
        );
        assert!(server.requests().is_empty());

        let _first = EnvGuard::set("WISP_TEST_REMOTE_AUTH", "first-cred");
        runtime
            .execute("weather__remote", br#"{"message":"first"}"#)
            .expect("first credential works");
        let requests = server.requests();
        assert!(
            requests
                .iter()
                .all(|request| request.contains("Authorization: Bearer first-cred\r\n")),
            "{requests:?}"
        );

        std::env::set_var("WISP_TEST_REMOTE_AUTH", "second-cred");
        let before = server.requests().len();
        runtime
            .execute("weather__remote", br#"{"message":"second"}"#)
            .expect("second credential works");
        let after = server.requests();
        assert!(
            after[before..]
                .iter()
                .all(|request| request.contains("Authorization: Bearer second-cred\r\n")),
            "env read per call: {after:?}"
        );
        let count = after.len();
        std::env::set_var("WISP_TEST_REMOTE_AUTH", "bad\ncredential");
        let error = runtime
            .execute("weather__remote", br#"{"message":"third"}"#)
            .expect_err("header-unsafe env refused");
        assert!(
            error.contains("WISP_TEST_REMOTE_AUTH")
                && !error.contains("bad")
                && !error.contains("credential"),
            "{error}"
        );
        assert_eq!(server.requests().len(), count, "no socket for unsafe env");
        let debug = format!("{runtime:?}");
        assert!(
            !debug.contains("first-cred") && !debug.contains("second-cred"),
            "Debug never carries the credential"
        );
    }

    #[test]
    fn echoed_tokens_are_redacted_from_http_errors() {
        let server = FixtureServer::start(|_request, stream| {
            write_response(
                stream,
                "401 Unauthorized",
                b"{\"ok\":false,\"code\":\"unauthorized\",\"error\":\"bad token local-secret-value\"}",
            );
        });
        let root = testsupport::scratch::scratch("wisp-remote-redact");
        let project = root.as_path();
        write_remote_agent(
            project,
            "weather",
            &format!("http://{}", server.addr()),
            r#","auth_env":"WISP_TEST_REMOTE_REDACT""#,
        );
        let _token = EnvGuard::set("WISP_TEST_REMOTE_REDACT", "local-secret-value");
        let (runtime, _) = runtime_for(project);
        let error = runtime
            .execute("weather__remote", br#"{"message":"hi"}"#)
            .expect_err("non-2xx fails");
        assert!(error.contains("HTTP 401"), "{error}");
        assert!(error.contains("[redacted]"), "{error}");
        assert!(
            !error.contains("local-secret-value"),
            "token leaked: {error}"
        );
    }

    #[test]
    fn message_argument_validation_refuses_before_any_socket() {
        let server = standard_server(success_lines("ok"));
        let root = testsupport::scratch::scratch("wisp-remote-args");
        let project = root.as_path();
        write_remote_agent(project, "weather", &format!("http://{}", server.addr()), "");
        let (runtime, _) = runtime_for(project);
        let too_long = format!("{{\"message\":\"{}\"}}", "x".repeat(MAX_MESSAGE_BYTES + 1));
        for (args, reason) in [
            (b"not json".as_slice(), "JSON object"),
            (b"[]".as_slice(), "JSON object"),
            (br#"{"bogus":1}"#.as_slice(), "unknown field"),
            (br#"{}"#.as_slice(), "missing required field"),
            (br#"{"message":42}"#.as_slice(), "must be a string"),
            (br#"{"message":"   "}"#.as_slice(), "must not be empty"),
            (
                br#"{"message":"hi","message":"again"}"#.as_slice(),
                "duplicate field",
            ),
            (br#"{"message":"/compact"}"#.as_slice(), "starts with"),
            (br#"{"message":"!ls"}"#.as_slice(), "starts with"),
            (br#"{"message":"a\u0000b"}"#.as_slice(), "NUL"),
            (too_long.as_bytes(), "exceeds 8192 bytes"),
        ] {
            let error = runtime
                .execute("weather__remote", args)
                .expect_err("invalid args refused");
            assert!(error.contains(reason), "{reason}: {error}");
        }
        assert!(
            server.requests().is_empty(),
            "argument refusals never open a socket"
        );
    }

    #[test]
    fn error_mapping_covers_non_2xx_redirect_startup_timeout_and_stream_errors() {
        let root = testsupport::scratch::scratch("wisp-remote-errors");
        let project = root.as_path();

        let server = FixtureServer::start(|_request, stream| {
            write_response(stream, "503 Service Unavailable", b"upstream down");
        });
        write_remote_agent(project, "weather", &format!("http://{}", server.addr()), "");
        let (runtime, _) = runtime_for(project);
        let error = runtime
            .execute("weather__remote", br#"{"message":"hi"}"#)
            .expect_err("503 fails");
        assert!(
            error.contains("remote agent `weather`:")
                && error.contains("HTTP 503")
                && error.contains("upstream down"),
            "{error}"
        );

        let server = FixtureServer::start(|_request, stream| {
            write_response(stream, "302 Found", b"");
        });
        write_remote_agent(project, "weather", &format!("http://{}", server.addr()), "");
        let (runtime, _) = runtime_for(project);
        let error = runtime
            .execute("weather__remote", br#"{"message":"hi"}"#)
            .expect_err("redirect fails");
        assert!(
            error.contains("HTTP 302") && error.contains("redirects are not followed"),
            "{error}"
        );

        let server = FixtureServer::start(|_request, stream| {
            write_response(stream, "202 Accepted", b"{\"ok\":true}");
        });
        write_remote_agent(project, "weather", &format!("http://{}", server.addr()), "");
        let (runtime, _) = runtime_for(project);
        let error = runtime
            .execute("weather__remote", br#"{"message":"hi"}"#)
            .expect_err("missing sessionId fails");
        assert!(
            error.contains("invalid session create response") && error.contains("sessionId"),
            "{error}"
        );

        let server = FixtureServer::start(|_request, stream| {
            write_response(
                stream,
                "202 Accepted",
                &vec![b' '; MAX_CREATE_RESPONSE_BYTES + 10],
            );
        });
        write_remote_agent(project, "weather", &format!("http://{}", server.addr()), "");
        let (runtime, _) = runtime_for(project);
        let error = runtime
            .execute("weather__remote", br#"{"message":"hi"}"#)
            .expect_err("oversized create body fails");
        assert!(
            error.contains("session create response exceeds 32768 bytes"),
            "{error}"
        );

        let server = FixtureServer::start(|_request, stream| {
            thread::sleep(Duration::from_millis(400));
            write_response(stream, "202 Accepted", b"{\"sessionId\":\"chat\"}");
        });
        write_remote_agent(
            project,
            "weather",
            &format!("http://{}", server.addr()),
            r#","timeout_ms":100"#,
        );
        let (runtime, _) = runtime_for(project);
        let started = std::time::Instant::now();
        let error = runtime
            .execute("weather__remote", br#"{"message":"hi"}"#)
            .expect_err("slow create times out");
        assert!(error.contains("timed out after 100ms"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(3));

        let lines = vec![event_line(1, "message", None, b"partial")];
        let server = standard_server(lines);
        write_remote_agent(project, "weather", &format!("http://{}", server.addr()), "");
        let (runtime, _) = runtime_for(project);
        let error = runtime
            .execute("weather__remote", br#"{"message":"hi"}"#)
            .expect_err("stream without terminal fails");
        assert!(
            error.contains("stream ended without a terminal phase"),
            "{error}"
        );

        let lines = vec![event_line(1, "custom", None, &phase_payload("FAILED"))];
        let server = standard_server(lines);
        write_remote_agent(project, "weather", &format!("http://{}", server.addr()), "");
        let (runtime, _) = runtime_for(project);
        let error = runtime
            .execute("weather__remote", br#"{"message":"hi"}"#)
            .expect_err("failed phase fails");
        assert!(error.contains("remote turn failed"), "{error}");

        let lines = vec![event_line(1, "custom", None, &phase_payload("DONE"))];
        let server = standard_server(lines);
        write_remote_agent(project, "weather", &format!("http://{}", server.addr()), "");
        let (runtime, _) = runtime_for(project);
        let error = runtime
            .execute("weather__remote", br#"{"message":"hi"}"#)
            .expect_err("missing reply fails");
        assert!(
            error.contains("remote turn completed without assistant text"),
            "{error}"
        );
    }

    #[test]
    fn stream_timeout_malformed_and_oversize_caps_are_enforced() {
        let root = testsupport::scratch::scratch("wisp-remote-caps");
        let project = root.as_path();

        let server = FixtureServer::start(|request, stream| {
            let first = request.lines().next().unwrap_or("");
            if first.starts_with("POST /eve/v1/session ") {
                respond_create_ok(stream, "chat");
            } else {
                thread::sleep(Duration::from_millis(400));
                write_ndjson(stream, &[event_line(1, "message", None, b"late")]);
            }
        });
        write_remote_agent(
            project,
            "weather",
            &format!("http://{}", server.addr()),
            r#","timeout_ms":100"#,
        );
        let (runtime, _) = runtime_for(project);
        let error = runtime
            .execute("weather__remote", br#"{"message":"hi"}"#)
            .expect_err("slow stream times out");
        assert!(error.contains("timed out after 100ms"), "{error}");

        let server = FixtureServer::start(|request, stream| {
            let first = request.lines().next().unwrap_or("");
            if first.starts_with("POST /eve/v1/session ") {
                respond_create_ok(stream, "chat");
            } else {
                write_ndjson(stream, &["not json\n".to_string()]);
            }
        });
        write_remote_agent(project, "weather", &format!("http://{}", server.addr()), "");
        let (runtime, _) = runtime_for(project);
        let error = runtime
            .execute("weather__remote", br#"{"message":"hi"}"#)
            .expect_err("malformed line fails");
        assert!(error.contains("malformed NDJSON line"), "{error}");

        let server = FixtureServer::start(|request, stream| {
            let first = request.lines().next().unwrap_or("");
            if first.starts_with("POST /eve/v1/session ") {
                respond_create_ok(stream, "chat");
            } else {
                write_ndjson(
                    stream,
                    &[
                        event_line(1, "message", None, b"bad"),
                        "not-json\n".to_string(),
                    ],
                );
            }
        });
        write_remote_agent(project, "weather", &format!("http://{}", server.addr()), "");
        let (runtime, _) = runtime_for(project);
        let error = runtime
            .execute("weather__remote", br#"{"message":"hi"}"#)
            .expect_err("bad second line fails");
        assert!(error.contains("malformed NDJSON line"), "{error}");

        let server = FixtureServer::start(|request, stream| {
            let first = request.lines().next().unwrap_or("");
            if first.starts_with("POST /eve/v1/session ") {
                respond_create_ok(stream, "chat");
            } else {
                let bad_event =
                    "{\"schema\":\"eve/session-events-v0\",\"sequence\":1,\"kind\":\"message\",\"call\":null,\"payload\":\"!!!\"}\n"
                        .to_string();
                write_ndjson(stream, &[bad_event]);
            }
        });
        write_remote_agent(project, "weather", &format!("http://{}", server.addr()), "");
        let (runtime, _) = runtime_for(project);
        let error = runtime
            .execute("weather__remote", br#"{"message":"hi"}"#)
            .expect_err("bad base64 fails");
        assert!(error.contains("malformed stream event"), "{error}");

        let server = FixtureServer::start(|request, stream| {
            let first = request.lines().next().unwrap_or("");
            if first.starts_with("POST /eve/v1/session ") {
                respond_create_ok(stream, "chat");
            } else {
                let big = format!("{}\n", "x".repeat(MAX_LINE_BYTES + 100));
                write_ndjson(stream, &[big]);
            }
        });
        write_remote_agent(project, "weather", &format!("http://{}", server.addr()), "");
        let (runtime, _) = runtime_for(project);
        let error = runtime
            .execute("weather__remote", br#"{"message":"hi"}"#)
            .expect_err("oversized line fails");
        assert!(
            error.contains("stream line exceeds 524288 bytes"),
            "{error}"
        );

        let server = FixtureServer::start(|request, stream| {
            let first = request.lines().next().unwrap_or("");
            if first.starts_with("POST /eve/v1/session ") {
                respond_create_ok(stream, "chat");
            } else {
                let payload = vec![b'a'; 300 * 1024];
                let line = event_line(1, "message", None, &payload);
                let mut lines = Vec::new();
                for _ in 0..7 {
                    lines.push(line.clone());
                }
                write_ndjson(stream, &lines);
            }
        });
        write_remote_agent(project, "weather", &format!("http://{}", server.addr()), "");
        let (runtime, _) = runtime_for(project);
        let error = runtime
            .execute("weather__remote", br#"{"message":"hi"}"#)
            .expect_err("oversized stream fails");
        assert!(error.contains("stream exceeds 2097152 bytes"), "{error}");

        let server = FixtureServer::start(|request, stream| {
            let first = request.lines().next().unwrap_or("");
            if first.starts_with("POST /eve/v1/session ") {
                respond_create_ok(stream, "chat");
            } else {
                let payload = vec![b'a'; MAX_REPLY_BYTES + 1];
                write_ndjson(
                    stream,
                    &[
                        event_line(1, "message", None, &payload),
                        event_line(2, "custom", None, &phase_payload("DONE")),
                    ],
                );
            }
        });
        write_remote_agent(project, "weather", &format!("http://{}", server.addr()), "");
        let (runtime, _) = runtime_for(project);
        let error = runtime
            .execute("weather__remote", br#"{"message":"hi"}"#)
            .expect_err("oversized reply fails");
        assert!(error.contains("reply exceeds 262144 bytes"), "{error}");
    }

    #[test]
    fn unreachable_endpoint_maps_to_unreachable() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("reserve port");
        let addr = listener.local_addr().expect("addr");
        drop(listener);
        let root = testsupport::scratch::scratch("wisp-remote-unreachable");
        let project = root.as_path();
        write_remote_agent(
            project,
            "weather",
            &format!("http://{addr}"),
            r#","timeout_ms":500"#,
        );
        let (runtime, _) = runtime_for(project);
        let error = runtime
            .execute("weather__remote", br#"{"message":"hi"}"#)
            .expect_err("closed port fails");
        assert!(
            error.contains("remote agent `weather`:")
                && error.contains("unreachable:")
                && !error.contains("local-secret"),
            "{error}"
        );
    }

    #[test]
    fn catalog_exposure_trust_gate_and_approval_gate_apply_like_any_tool() {
        let root = testsupport::scratch::scratch("wisp-remote-gate");
        let project = root.as_path();
        write_remote_agent(project, "weather", "http://127.0.0.1:9", "");
        let (runtime, _notices) = runtime_for(project);
        let catalog = crate::authority::chat_catalog_with_builtins(
            false, false, false, false, false, false, false, false, false,
        )
        .merge(runtime.catalog())
        .expect("catalog merges");
        let descriptor = catalog
            .get("weather__remote")
            .expect("remote tool staged")
            .descriptor
            .clone();
        assert_eq!(descriptor.description, "Answers weather questions.");
        assert_eq!(descriptor.params.required.len(), 1);
        assert_eq!(descriptor.params.required[0].name, "message");
        assert!(descriptor.params.optional.is_empty());
        assert_eq!(
            pluginapi::approval::destructive_class("weather__remote"),
            Some(pluginapi::approval::DestructiveClass::Network)
        );

        let (empty_runtime, empty_notices) =
            build_runtime(&crate::agents::AgentIndex::default(), &[]);
        assert!(empty_runtime.tool_names().is_empty());
        assert!(empty_notices.is_empty(), "trust never loads no notices");

        let (colliding, notices) = build_runtime(
            &crate::agents::AgentIndex::from_directory(&project.join(".wisp-chat").join("agents")),
            &["weather__remote".to_string()],
        );
        assert!(colliding.tool_names().is_empty());
        assert!(notices.iter().any(|notice| notice.contains("collides")));

        let config_path = project.join("config");
        std::fs::write(&config_path, "policy.deny_tools = weather__remote\n")
            .expect("config writes");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&config_path, std::fs::Permissions::from_mode(0o600))
                .expect("config owner-only");
        }
        let (denies, notice) = crate::authority::hard_deny_tools_from_files(
            &config_path,
            &project.join("missing-project-config"),
        )
        .expect("deny_tools config reads");
        assert!(notice.is_none(), "{notice:?}");
        assert!(denies.contains("weather__remote"));
        let mut gate = pluginapi::approval::ApprovalGate::headless(
            catalog.clone(),
            pluginapi::approval::ApprovalPolicy::new(pluginapi::approval::PolicyRule::Allow),
        );
        gate.add_hard_denies(denies);
        let error = gate
            .check("weather__remote", br#"{"message":"hi"}"#)
            .expect_err("deny_tools blocks remote tool");
        assert!(
            matches!(
                error,
                pluginapi::approval::ApprovalError::Denied {
                    decision: pluginapi::approval::ApprovalDecision::DeniedByHardDeny,
                    ..
                }
            ),
            "{error:?}"
        );

        let policy =
            pluginapi::approval::ApprovalPolicy::new(pluginapi::approval::PolicyRule::Allow)
                .with_destructive_gate(true);
        assert_eq!(
            policy.rule_for("weather__remote"),
            pluginapi::approval::PolicyRule::Ask
        );
        let mut gate = pluginapi::approval::ApprovalGate::headless(catalog.clone(), policy);
        let error = gate
            .check("weather__remote", br#"{"message":"hi"}"#)
            .expect_err("destructive gate asks without an approver");
        assert!(
            matches!(
                error,
                pluginapi::approval::ApprovalError::Denied {
                    decision: pluginapi::approval::ApprovalDecision::DeniedHeadless,
                    ..
                }
            ),
            "{error:?}"
        );

        let policy =
            pluginapi::approval::ApprovalPolicy::new(pluginapi::approval::PolicyRule::Allow)
                .with_rule(
                    "weather__remote".to_string(),
                    pluginapi::approval::PolicyRule::Ask,
                );
        let mut gate = pluginapi::approval::ApprovalGate::headless(catalog, policy);
        let error = gate
            .check("weather__remote", br#"{"message":"hi"}"#)
            .expect_err("per-tool ask fails closed headless");
        assert!(
            matches!(
                error,
                pluginapi::approval::ApprovalError::Denied {
                    decision: pluginapi::approval::ApprovalDecision::DeniedHeadless,
                    ..
                }
            ),
            "{error:?}"
        );
    }
}
