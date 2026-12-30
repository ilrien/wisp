//! MCP client adapter (EVE-32).
//!
//! Speaks to MCP servers over stdio (absolute-binary subprocess)
//! or streamable HTTP (`http://` POST) and maps negotiated
//! tools/resources/prompts into Wisp's plugin contract: registry
//! contributions, approval descriptors, and a host-driven
//! executor. The adapter holds no provider and no loop handle:
//! server-to-client requests are refused inline (`ping` answered,
//! everything else `-32601`), so no provider/loop authority is
//! reachable through MCP.
//!
//! Exactly-once: each call's bytes are written at most once. Any
//! failure after the write starts settles the call as failed with
//! outcome unknown; calls are never retried and the client never
//! reconnects implicitly.

mod http;
pub mod openapi;
mod sha256;
mod stdio;

use pluginapi::approval::{
    ParamField, ParamKind, ParamSchema, ToolDescriptor, MAX_DESCRIPTION_BYTES,
};
use pluginapi::registry::{Contribution, ContributionKind};
use provider::{esc, JVal};
use std::fmt;
use std::time::Duration;

/// Protocol version this client offers; the server must echo it
/// exactly or negotiation fails closed.
pub const MCP_VERSION: &str = "2025-03-26";
/// Largest accepted inbound line/message (stdio line, HTTP body,
/// SSE event payload accumulation).
pub const MAX_MCP_LINE_BYTES: usize = 256 * 1024;
/// Largest accepted call result after content extraction.
pub const MAX_RESULT_BYTES: usize = 65_536;
/// Cap on server stderr retained for diagnostics (stdio only).
pub const MAX_STDERR_TAIL_BYTES: usize = 8192;
/// Cap on a remote error message kept in diagnostics.
pub const MAX_ERROR_HEAD_CHARS: usize = 1024;
/// Cap on server notifications forwarded per connection; past it
/// further notices are dropped, never queued. The reader thread owns
/// no per-operation signal, so the bound is connection-total, not
/// per-call: a server past 1024 lifetime notices goes quiet on the
/// diagnostic channel while responses keep flowing.
pub const MAX_NOTICES_PER_OP: usize = 1024;
/// Frames buffered between calls. The reader thread is the only producer
/// and the host drains the queue inside a call, so an unbounded channel
/// let a server that outran the host grow host memory without limit — the
/// same uncapped event queue the architecture doc rejects elsewhere. With a
/// bound, a chatty server blocks on its own full stdout pipe instead, and a
/// host that is not calling sees a counter rather than a leak.
pub const MAX_PENDING_FRAMES: usize = 1024;

/// MCP adapter failure. Every variant names the transport, the
/// operation, and the decisive fact (deadline, status, versions,
/// code). Permission denial is NOT here: denial is Wisp-side (the
/// approval gate refuses the mapped tool before `execute` runs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpError {
    Transport(String),
    Timeout(String),
    Negotiate(String),
    Protocol(String),
    Server { code: i64, message: String },
}

impl fmt::Display for McpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            McpError::Transport(detail) => write!(f, "mcp transport: {detail}"),
            McpError::Timeout(detail) => write!(f, "mcp timeout: {detail}"),
            McpError::Negotiate(detail) => write!(f, "mcp negotiate: {detail}"),
            McpError::Protocol(detail) => write!(f, "mcp protocol: {detail}"),
            McpError::Server { code, message } => {
                write!(f, "mcp server error {code}: {message}")
            }
        }
    }
}

impl std::error::Error for McpError {}

/// Deadlines bounding every operation. There is no cancel handle
/// in v0: every wait ends at its deadline (documented limit).
#[derive(Debug, Clone, Copy)]
pub struct McpConfig {
    /// Deadline for `negotiate` (handshake round trip).
    pub handshake_deadline: Duration,
    /// Deadline for each subsequent operation.
    pub op_deadline: Duration,
}

impl Default for McpConfig {
    fn default() -> Self {
        McpConfig {
            handshake_deadline: Duration::from_secs(5),
            op_deadline: Duration::from_secs(15),
        }
    }
}

/// One negotiated MCP tool.
#[derive(Debug, Clone)]
pub struct McpTool {
    /// Bare server-side name (e.g. `read`).
    pub name: String,
    /// Server-provided description (may be empty).
    pub description: String,
    /// Raw `inputSchema` value for host display.
    pub schema: JVal,
}

/// One negotiated MCP resource.
#[derive(Debug, Clone)]
pub struct McpResource {
    pub uri: String,
    pub name: String,
}

/// One negotiated MCP prompt.
#[derive(Debug, Clone)]
pub struct McpPrompt {
    pub name: String,
    pub description: String,
}

/// MCP Skills extension identifier (SEP-2640, `io.modelcontextprotocol/skills`).
pub const SKILLS_EXTENSION: &str = "io.modelcontextprotocol/skills";
/// Largest number of `skills/list` pages one client call follows.
pub const MAX_SKILL_LIST_PAGES: usize = 16;
/// Largest number of skills accepted from one server listing.
pub const MAX_SKILLS_PER_SERVER: usize = 256;

/// One file in a skill's SEP-2640 manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpSkillFile {
    pub uri: String,
    pub digest: String,
    pub size: u64,
}

/// One skill entry from `skills/list` or `skills/get`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpSkill {
    /// Resource URI of the skill's `SKILL.md`.
    pub uri: String,
    /// `name` from the verbatim SKILL.md frontmatter.
    pub name: String,
    /// `description` from the verbatim SKILL.md frontmatter.
    pub description: String,
    /// File manifest, or `None` when the server reported `"dynamic"`.
    pub files: Option<Vec<McpSkillFile>>,
}

/// Which families the server offers (from its `capabilities`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ServerCaps {
    pub tools: bool,
    pub resources: bool,
    pub prompts: bool,
    /// SEP-2640 Skills extension: declared alongside `resources`.
    pub skills: bool,
}

/// Mapped name for one server tool inside Wisp's tool namespace.
pub fn mapped_name(server: &str, tool: &str) -> String {
    format!("mcp/{server}/{tool}")
}

/// Registry contribution for one mapped tool.
pub fn contribution(server: &str, tool: &McpTool) -> Contribution {
    Contribution {
        models: Vec::new(),
        kind: ContributionKind::Tool,
        name: mapped_name(server, &tool.name),
    }
}

/// Approval descriptor for one mapped tool. The schema map is
/// lossy by design: scalar JSON Schema types map to Wisp kinds,
/// required stays required, and objects/arrays/unions pass
/// through as `String` for the server (the authoritative
/// validator) to check. Name-level Allow/Ask/Deny is exact.
pub fn descriptor(server: &str, tool: &McpTool) -> ToolDescriptor {
    let mut required = Vec::new();
    let mut optional = Vec::new();
    let empty = Vec::new();
    let properties = tool
        .schema
        .get("properties")
        .and_then(|props| match props {
            JVal::Obj(pairs) => Some(pairs),
            _ => None,
        })
        .unwrap_or(&empty);
    let required_names: Vec<&str> = tool
        .schema
        .get("required")
        .and_then(|req| match req {
            JVal::Arr(items) => Some(items),
            _ => None,
        })
        .map(|items| items.iter().filter_map(JVal::as_str).collect())
        .unwrap_or_default();
    for (name, field_schema) in properties {
        let kind = match field_schema.get("type").and_then(JVal::as_str) {
            Some("integer") => ParamKind::Integer,
            Some("number") => ParamKind::Number,
            Some("boolean") => ParamKind::Boolean,
            _ => ParamKind::String,
        };
        let field = ParamField {
            name: name.clone(),
            kind,
        };
        if required_names.contains(&name.as_str()) {
            required.push(field);
        } else {
            optional.push(field);
        }
    }
    ToolDescriptor {
        name: mapped_name(server, &tool.name),
        // The MCP spec does not require tools to carry a description, so
        // an empty string is legal at the protocol layer; but the
        // catalog validator refuses an empty description (one byte is
        // the lower bound for a meaningful tool blurb). Synthesize a
        // deterministic fallback keyed by the mapped tool so the
        // catalog stays buildable when a server omits the field.
        description: if tool.description.is_empty() {
            format!("MCP tool {server}/{}", tool.name)
        } else if tool.description.len() > MAX_DESCRIPTION_BYTES {
            // The catalog refuses a description over the cap, and a
            // server that writes a long blurb would otherwise cost
            // the session every other tool. A blurb is a display
            // string: cutting it at the cap keeps the tool.
            //
            // The cap is BYTES (`descriptor_is_valid` checks `.len()`),
            // so taking `chars().take(cap)` was the opposite of the
            // intent: 400 CJK characters (1200 bytes) became 1024
            // CHARS = 3072 bytes, the descriptor failed validation, and
            // the tool was dropped — the exact outcome this branch
            // exists to prevent. Cut on a char boundary inside the
            // byte budget instead.
            let mut cut = MAX_DESCRIPTION_BYTES;
            while cut > 0 && !tool.description.is_char_boundary(cut) {
                cut -= 1;
            }
            tool.description[..cut].to_string()
        } else {
            tool.description.clone()
        },
        params: ParamSchema { required, optional },
        shaping: Default::default(),
    }
}

/// Serialize one JSON value (for surfacing schemas to hosts;
/// requests are built with [`esc`]).
pub fn render_json(value: &JVal) -> String {
    let mut out = String::new();
    render_into(value, &mut out);
    out
}

fn render_into(value: &JVal, out: &mut String) {
    match value {
        JVal::Null => out.push_str("null"),
        JVal::Bool(true) => out.push_str("true"),
        JVal::Bool(false) => out.push_str("false"),
        JVal::Int(n) => out.push_str(&n.to_string()),
        // Floats only arise on the opt-in registry path (the
        // strict parser rejects them); rendering is exact for
        // finite values, and non-finite values never parse.
        JVal::Float(f) => out.push_str(&f.to_string()),
        JVal::Str(s) => {
            out.push_str(&esc(s));
        }
        JVal::Arr(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                render_into(item, out);
            }
            out.push(']');
        }
        JVal::Obj(pairs) => {
            out.push('{');
            for (i, (key, val)) in pairs.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&esc(key));
                out.push(':');
                render_into(val, out);
            }
            out.push('}');
        }
    }
}

/// Token-cleaned head of a remote message: first non-blank lines
/// joined, control chars and quotes flattened, capped at
/// [`MAX_ERROR_HEAD_CHARS`]. Mirrors the `wisp-bash` diagnostic
/// pattern: fixed-shape errors, never raw payloads.
pub fn head_line(message: &str) -> String {
    let mut head = String::new();
    for line in message.split(['\n', '\r']) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !head.is_empty() {
            head.push_str(" | ");
        }
        for ch in trimmed.chars() {
            if ch.is_control() {
                head.push(' ');
            } else if ch == '"' {
                head.push('\'');
            } else {
                head.push(ch);
            }
        }
        if head.chars().count() >= MAX_ERROR_HEAD_CHARS {
            break;
        }
    }
    let mut capped: String = head.chars().take(MAX_ERROR_HEAD_CHARS).collect();
    if head.chars().count() > MAX_ERROR_HEAD_CHARS {
        capped.push('…');
    }
    capped
}

/// Build one JSON-RPC 2.0 request line (no trailing newline).
pub fn request_line(id: u64, method: &str, params_json: &str) -> String {
    format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"method\":\"{method}\",\"params\":{params_json}}}")
}

/// MCP client over one transport. IDs are per-client incrementing;
/// a client is single-threaded (`&mut self` everywhere) so IDs and
/// the exactly-once write point cannot race. Manual `Debug`
/// (transports own pipes/threads): server, transport, and
/// negotiation state only, never credentials or payloads.
pub struct McpClient {
    conn: Conn,
    next_id: u64,
    server: String,
    caps: ServerCaps,
    negotiated: bool,
    config: McpConfig,
}

impl std::fmt::Debug for McpClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpClient")
            .field("server", &self.server)
            .field("transport", &self.transport())
            .field("negotiated", &self.negotiated)
            .field("caps", &self.caps)
            .finish_non_exhaustive()
    }
}

enum Conn {
    Stdio(stdio::StdioConn),
    Http(http::HttpConn),
}

impl McpClient {
    /// Spawn a stdio MCP server. `binary` must be absolute; `args`
    /// are passed verbatim (no shell). Returns the client before
    /// negotiation: call [`McpClient::negotiate`] next.
    pub fn spawn_stdio(
        server: &str,
        binary: &str,
        args: &[&str],
        config: McpConfig,
    ) -> Result<Self, McpError> {
        Ok(McpClient {
            conn: Conn::Stdio(stdio::StdioConn::spawn(server, binary, args)?),
            next_id: 1,
            server: server.to_string(),
            caps: ServerCaps::default(),
            negotiated: false,
            config,
        })
    }

    /// Attach to a streamable-HTTP MCP endpoint (`http://` only).
    pub fn connect_http(server: &str, base_url: &str, config: McpConfig) -> Result<Self, McpError> {
        Ok(McpClient {
            conn: Conn::Http(http::HttpConn::new(server, base_url)?),
            next_id: 1,
            server: server.to_string(),
            caps: ServerCaps::default(),
            negotiated: false,
            config,
        })
    }

    fn transport(&self) -> &'static str {
        match self.conn {
            Conn::Stdio(_) => "stdio",
            Conn::Http(_) => "http",
        }
    }

    /// Handshake: `initialize` + `notifications/initialized`.
    /// The server must echo [`MCP_VERSION`] exactly.
    pub fn negotiate(&mut self) -> Result<ServerCaps, McpError> {
        let params = format!(
            "{{\"protocolVersion\":\"{MCP_VERSION}\",\"capabilities\":{{}},\"clientInfo\":{{\"name\":\"eve-mcp\",\"version\":\"0.1.0\"}}}}"
        );
        let deadline = self.config.handshake_deadline;
        let reply = self.round_trip("initialize", &params, deadline)?;
        let version = reply
            .get("protocolVersion")
            .and_then(JVal::as_str)
            .unwrap_or("");
        if version != MCP_VERSION {
            return Err(McpError::Negotiate(format!(
                "{} initialize: server speaks protocolVersion {version:?}, client requires {MCP_VERSION:?}",
                self.transport()
            )));
        }
        let server_caps = reply.get("capabilities");
        // A capability set to `false` is not offered: `!matches!(v,
        // JVal::Null)` mapped it to true, so a server advertising
        // `"tools": false` still let list_tools/call_tool proceed.
        let offered = |family: &str| {
            server_caps
                .and_then(|c| c.get(family))
                .is_some_and(|v| !matches!(v, JVal::Null | JVal::Bool(false)))
        };
        let resources = offered("resources");
        let skills_extension = server_caps
            .and_then(|c| c.get("extensions"))
            .and_then(|extensions| extensions.get(SKILLS_EXTENSION))
            .is_some_and(|v| !matches!(v, JVal::Null | JVal::Bool(false)));
        self.caps = ServerCaps {
            tools: offered("tools"),
            resources,
            prompts: offered("prompts"),
            skills: resources && skills_extension,
        };
        // Initialized notification: best effort, but a child
        // that dies on it fails the handshake (never report a
        // dead transport as negotiated).
        let note = "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}";
        match &mut self.conn {
            Conn::Stdio(conn) => {
                conn.notify(note);
                if !conn.alive() {
                    return Err(McpError::Negotiate(format!(
                        "stdio {} initialize: child died during handshake{}",
                        self.server,
                        conn.died_because()
                    )));
                }
            }
            Conn::Http(conn) => conn.notify(note, deadline),
        }
        self.negotiated = true;
        Ok(self.caps)
    }

    fn require(&self, op: &str, family: &str, offered: bool) -> Result<(), McpError> {
        if !self.negotiated {
            return Err(McpError::Protocol(format!(
                "{} {op}: negotiate first",
                self.transport()
            )));
        }
        if !offered {
            return Err(McpError::Protocol(format!(
                "{} {op}: server did not offer {family}",
                self.transport()
            )));
        }
        Ok(())
    }

    fn round_trip(
        &mut self,
        method: &str,
        params_json: &str,
        deadline: Duration,
    ) -> Result<JVal, McpError> {
        let id = self.next_id;
        self.next_id += 1;
        let line = request_line(id, method, params_json);
        let transport = self.transport();
        let server = self.server.clone();
        match &mut self.conn {
            Conn::Stdio(conn) => conn.call(&server, id, &line, deadline),
            Conn::Http(conn) => conn.call(&server, id, &line, deadline),
        }
        .map_err(|error| match error {
            McpError::Timeout(detail) => {
                McpError::Timeout(format!("{transport} {method}: {detail}"))
            }
            McpError::Transport(detail) => {
                McpError::Transport(format!("{transport} {method}: {detail}"))
            }
            other => other,
        })
    }

    /// List the server's tools (first page; no cursor chasing v0).
    pub fn list_tools(&mut self) -> Result<Vec<McpTool>, McpError> {
        self.require("tools/list", "tools", self.caps.tools)?;
        let deadline = self.config.op_deadline;
        let reply = self.round_trip("tools/list", "{}", deadline)?;
        let mut tools = Vec::new();
        if let Some(JVal::Arr(items)) = reply.get("tools") {
            for item in items {
                let name = item.get("name").and_then(JVal::as_str).unwrap_or("");
                if name.is_empty() {
                    continue;
                }
                tools.push(McpTool {
                    name: name.to_string(),
                    description: item
                        .get("description")
                        .and_then(JVal::as_str)
                        .unwrap_or("")
                        .to_string(),
                    schema: item
                        .get("inputSchema")
                        .cloned()
                        .unwrap_or(JVal::Obj(Vec::new())),
                });
            }
        }
        Ok(tools)
    }

    /// List the server's resources (first page v0).
    pub fn list_resources(&mut self) -> Result<Vec<McpResource>, McpError> {
        self.require("resources/list", "resources", self.caps.resources)?;
        let deadline = self.config.op_deadline;
        let reply = self.round_trip("resources/list", "{}", deadline)?;
        let mut out = Vec::new();
        if let Some(JVal::Arr(items)) = reply.get("resources") {
            for item in items {
                let uri = item.get("uri").and_then(JVal::as_str).unwrap_or("");
                if uri.is_empty() {
                    continue;
                }
                out.push(McpResource {
                    uri: uri.to_string(),
                    name: item
                        .get("name")
                        .and_then(JVal::as_str)
                        .unwrap_or("")
                        .to_string(),
                });
            }
        }
        Ok(out)
    }

    /// List the server's prompts (first page v0).
    pub fn list_prompts(&mut self) -> Result<Vec<McpPrompt>, McpError> {
        self.require("prompts/list", "prompts", self.caps.prompts)?;
        let deadline = self.config.op_deadline;
        let reply = self.round_trip("prompts/list", "{}", deadline)?;
        let mut out = Vec::new();
        if let Some(JVal::Arr(items)) = reply.get("prompts") {
            for item in items {
                let name = item.get("name").and_then(JVal::as_str).unwrap_or("");
                if name.is_empty() {
                    continue;
                }
                out.push(McpPrompt {
                    name: name.to_string(),
                    description: item
                        .get("description")
                        .and_then(JVal::as_str)
                        .unwrap_or("")
                        .to_string(),
                });
            }
        }
        Ok(out)
    }

    /// Call one tool by bare server-side name. Args must be a JSON
    /// object. The request bytes go out at most once: timeout or
    /// transport death settles the call failed-unknown, never
    /// retried (no replay of non-idempotent calls).
    pub fn call_tool(&mut self, name: &str, args_json: &str) -> Result<Vec<u8>, McpError> {
        self.require("tools/call", "tools", self.caps.tools)?;
        let parsed = provider::parse_json(args_json.as_bytes()).map_err(|error| {
            McpError::Protocol(format!(
                "{} tools/call: args are not a JSON object: {error}",
                self.transport()
            ))
        })?;
        if !matches!(parsed, JVal::Obj(_)) {
            return Err(McpError::Protocol(format!(
                "{} tools/call: args must be a JSON object",
                self.transport()
            )));
        }
        let params = format!("{{\"name\":{},\"arguments\":{args_json}}}", esc(name));
        let deadline = self.config.op_deadline;
        let reply = self.round_trip("tools/call", &params, deadline)?;
        extract_content(&reply, self.transport())
    }

    /// Read one resource by URI.
    pub fn read_resource(&mut self, uri: &str) -> Result<Vec<u8>, McpError> {
        self.require("resources/read", "resources", self.caps.resources)?;
        let params = format!("{{\"uri\":{}}}", esc(uri));
        let deadline = self.config.op_deadline;
        let reply = self.round_trip("resources/read", &params, deadline)?;
        extract_content(&reply, self.transport())
    }

    /// List the server's Agent Skills entries (SEP-2640 `skills/list`).
    ///
    /// Requires the server to declare both `resources` and the
    /// `io.modelcontextprotocol/skills` extension. Follows `nextCursor`
    /// pages up to [`MAX_SKILL_LIST_PAGES`] and keeps at most
    /// [`MAX_SKILLS_PER_SERVER`] valid entries. Nothing is fetched:
    /// listing returns metadata only, never `resources/read`.
    pub fn list_skills(&mut self) -> Result<Vec<McpSkill>, McpError> {
        self.require("skills/list", "skills extension", self.caps.skills)?;
        let deadline = self.config.op_deadline;
        let mut skills = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_SKILL_LIST_PAGES {
            let params = match &cursor {
                Some(value) => format!("{{\"cursor\":{}}}", esc(value)),
                None => "{}".to_string(),
            };
            let reply = self.round_trip("skills/list", &params, deadline)?;
            if let Some(JVal::Arr(items)) = reply.get("skills") {
                for item in items {
                    if skills.len() >= MAX_SKILLS_PER_SERVER {
                        break;
                    }
                    if let Some(skill) = parse_skill_entry(item) {
                        skills.push(skill);
                    }
                }
            }
            match reply.get("nextCursor").and_then(JVal::as_str) {
                Some(next) if !next.is_empty() => cursor = Some(next.to_string()),
                _ => return Ok(skills),
            }
        }
        Err(McpError::Protocol(format!(
            "{} skills/list: more than {MAX_SKILL_LIST_PAGES} pages",
            self.transport()
        )))
    }

    /// Fetch one skill entry by URI (SEP-2640 `skills/get`), including a
    /// skill that did not appear in any listing.
    pub fn get_skill(&mut self, uri: &str) -> Result<McpSkill, McpError> {
        self.require("skills/get", "skills extension", self.caps.skills)?;
        let params = format!("{{\"uri\":{}}}", esc(uri));
        let deadline = self.config.op_deadline;
        let reply = self.round_trip("skills/get", &params, deadline)?;
        reply
            .get("skill")
            .and_then(parse_skill_entry)
            .ok_or_else(|| {
                McpError::Protocol(format!(
                    "{} skills/get: malformed or missing skill entry for {uri:?}",
                    self.transport()
                ))
            })
    }

    /// Read one skill file and verify it against the skill's manifest.
    ///
    /// A URI absent from the manifest is refused before any request; a
    /// dynamic-manifest skill (no digests) is refused in v0. The reply's
    /// raw byte size and SHA-256 digest must match the entry or the
    /// content is refused.
    pub fn read_skill_file(&mut self, skill: &McpSkill, uri: &str) -> Result<Vec<u8>, McpError> {
        self.require("skills/read", "skills extension", self.caps.skills)?;
        let transport = self.transport();
        let Some(files) = skill.files.as_ref() else {
            return Err(McpError::Protocol(format!(
                "{transport} skills/read: {uri:?} belongs to a dynamic skill with no verifiable manifest"
            )));
        };
        let Some(entry) = files.iter().find(|file| file.uri == uri) else {
            return Err(McpError::Protocol(format!(
                "{transport} skills/read: {uri:?} is not in the manifest for {:?}",
                skill.uri
            )));
        };
        let params = format!("{{\"uri\":{}}}", esc(uri));
        let deadline = self.config.op_deadline;
        let reply = self.round_trip("resources/read", &params, deadline)?;
        let bytes = extract_resource_text(&reply, uri, transport)?;
        let Some(expected) = entry.digest.strip_prefix("sha256:") else {
            return Err(McpError::Protocol(format!(
                "{transport} skills/read: {uri:?} manifest digest is not sha256:<hex>"
            )));
        };
        if bytes.len() as u64 != entry.size {
            return Err(McpError::Protocol(format!(
                "{transport} skills/read: {uri:?} size {} does not match manifest {}",
                bytes.len(),
                entry.size
            )));
        }
        let actual = sha256::sha256_hex(&bytes);
        if actual != expected.to_ascii_lowercase() {
            return Err(McpError::Protocol(format!(
                "{transport} skills/read: {uri:?} sha256 mismatch (manifest {expected}, content {actual})"
            )));
        }
        Ok(bytes)
    }

    /// Get one prompt rendered with arguments.
    pub fn get_prompt(&mut self, name: &str, args_json: &str) -> Result<Vec<u8>, McpError> {
        self.require("prompts/get", "prompts", self.caps.prompts)?;
        // The arguments are spliced into the params JSON, so they
        // must be a JSON object first: a malformed or non-object
        // splice would corrupt the request line itself.
        let parsed = provider::parse_json(args_json.as_bytes()).map_err(|error| {
            McpError::Protocol(format!(
                "{} prompts/get: args are not a JSON object: {error}",
                self.transport()
            ))
        })?;
        if !matches!(parsed, JVal::Obj(_)) {
            return Err(McpError::Protocol(format!(
                "{} prompts/get: args must be a JSON object",
                self.transport()
            )));
        }
        let params = format!("{{\"name\":{},\"arguments\":{args_json}}}", esc(name));
        let deadline = self.config.op_deadline;
        let reply = self.round_trip("prompts/get", &params, deadline)?;
        extract_messages(&reply, self.transport())
    }

    /// Host executor body for one *mapped* Wisp tool name
    /// (`mcp/<server>/<tool>`): strips the prefix, verifies it
    /// names this client, and dispatches. Call only after the
    /// approval gate allows the mapped name — denial never
    /// reaches here, so denied tools are never sent.
    pub fn execute(&mut self, mapped: &str, args_json: &str) -> Result<Vec<u8>, McpError> {
        let prefix = format!("mcp/{}/", self.server);
        let bare = mapped.strip_prefix(&prefix).ok_or_else(|| {
            McpError::Protocol(format!(
                "{} execute: {mapped:?} does not name this server {:?}",
                self.transport(),
                self.server
            ))
        })?;
        if bare.is_empty() || bare.contains('/') {
            return Err(McpError::Protocol(format!(
                "{} execute: malformed mapped name {mapped:?}",
                self.transport()
            )));
        }
        self.call_tool(bare, args_json)
    }

    /// Server display name this client is bound to.
    pub fn server(&self) -> &str {
        &self.server
    }

    /// Negotiated capabilities (valid after `negotiate`).
    pub fn caps(&self) -> ServerCaps {
        self.caps
    }

    /// Shut the transport down: stdio closes stdin, SIGKILLs the
    /// group and reaps; HTTP just forgets the session id.
    pub fn shutdown(mut self) {
        match &mut self.conn {
            Conn::Stdio(conn) => conn.shutdown(),
            Conn::Http(conn) => conn.shutdown(),
        }
    }
}

/// Parse one SEP-2640 skill entry: `uri`, verbatim frontmatter
/// `name`/`description`, and its complete file manifest (or
/// `"dynamic"`). An entry missing any required field is skipped.
fn parse_skill_entry(value: &JVal) -> Option<McpSkill> {
    let uri = value.get("uri").and_then(JVal::as_str)?;
    if uri.is_empty() {
        return None;
    }
    let frontmatter = value.get("frontmatter")?;
    let name = frontmatter.get("name").and_then(JVal::as_str).unwrap_or("");
    let description = frontmatter
        .get("description")
        .and_then(JVal::as_str)
        .unwrap_or("");
    if name.is_empty() || description.is_empty() {
        return None;
    }
    let files = match value.get("resources") {
        Some(JVal::Str(kind)) if kind == "dynamic" => None,
        Some(JVal::Arr(items)) => {
            let mut files = Vec::new();
            for item in items {
                let file_uri = item.get("uri").and_then(JVal::as_str)?;
                let digest = item.get("digest").and_then(JVal::as_str)?;
                let size = item.get("size").and_then(JVal::as_u64)?;
                files.push(McpSkillFile {
                    uri: file_uri.to_string(),
                    digest: digest.to_string(),
                    size,
                });
            }
            if !files.iter().any(|file| file.uri == uri) {
                return None;
            }
            Some(files)
        }
        _ => return None,
    };
    Some(McpSkill {
        uri: uri.to_string(),
        name: name.to_string(),
        description: description.to_string(),
        files,
    })
}

/// Extract the text of one resource from a `resources/read` reply's
/// `contents` array. Non-text resources are refused rather than guessed.
fn extract_resource_text(reply: &JVal, uri: &str, transport: &str) -> Result<Vec<u8>, McpError> {
    let Some(JVal::Arr(contents)) = reply.get("contents") else {
        return Err(McpError::Protocol(format!(
            "{transport} resources/read: reply has no contents"
        )));
    };
    for item in contents {
        let item_uri = item.get("uri").and_then(JVal::as_str).unwrap_or("");
        if !item_uri.is_empty() && item_uri != uri {
            continue;
        }
        if let Some(text) = item.get("text").and_then(JVal::as_str) {
            let bytes = text.as_bytes().to_vec();
            if bytes.len() > MAX_RESULT_BYTES {
                return Err(McpError::Protocol(format!(
                    "{transport} resources/read: result is {} bytes, limit is {MAX_RESULT_BYTES}",
                    bytes.len()
                )));
            }
            return Ok(bytes);
        }
        return Err(McpError::Protocol(format!(
            "{transport} resources/read: resource {uri:?} is not text"
        )));
    }
    Err(McpError::Protocol(format!(
        "{transport} resources/read: reply does not contain {uri:?}"
    )))
}

/// Extract MCP `content` blocks as bytes: text concatenated, a
/// trailing note counting dropped non-text blocks. Caps the total
/// at [`MAX_RESULT_BYTES`].
fn extract_content(reply: &JVal, transport: &str) -> Result<Vec<u8>, McpError> {
    let mut out = Vec::new();
    let mut dropped = 0u32;
    if let Some(JVal::Arr(blocks)) = reply.get("content") {
        for block in blocks {
            let kind = block.get("type").and_then(JVal::as_str).unwrap_or("");
            if kind == "text" {
                if let Some(text) = block.get("text").and_then(JVal::as_str) {
                    out.extend_from_slice(text.as_bytes());
                }
            } else if !kind.is_empty() {
                dropped += 1;
            }
        }
    }
    if dropped > 0 {
        out.extend_from_slice(
            format!("\n[wisp-mcp: {dropped} non-text content block(s) omitted]\n").as_bytes(),
        );
    }
    if out.len() > MAX_RESULT_BYTES {
        return Err(McpError::Protocol(format!(
            "{transport} tools/call: result is {} bytes, limit is {MAX_RESULT_BYTES}",
            out.len()
        )));
    }
    Ok(out)
}

/// Extract prompt `messages` as `role: text` lines.
fn extract_messages(reply: &JVal, transport: &str) -> Result<Vec<u8>, McpError> {
    let mut out = Vec::new();
    if let Some(JVal::Arr(messages)) = reply.get("messages") {
        for message in messages {
            let role = message.get("role").and_then(JVal::as_str).unwrap_or("?");
            let mut text = String::new();
            if let Some(JVal::Arr(blocks)) = message.get("content") {
                for block in blocks {
                    if let Some(chunk) = block.get("text").and_then(JVal::as_str) {
                        text.push_str(chunk);
                    }
                }
            } else if let Some(single) = message.get("content").and_then(JVal::as_str) {
                text.push_str(single);
            }
            out.extend_from_slice(format!("{role}: {text}\n").as_bytes());
        }
    }
    if out.len() > MAX_RESULT_BYTES {
        return Err(McpError::Protocol(format!(
            "{transport} prompts/get: result is {} bytes, limit is {MAX_RESULT_BYTES}",
            out.len()
        )));
    }
    Ok(out)
}

/// Answer one server→client request without touching the host:
/// `ping` gets `{}`, everything that could reach provider/loop
/// authority (`sampling/*`, `roots/*`, `elicitation/*`, …) gets
/// `-32601`. Returns the full response line (no newline).
pub fn refuse_line(id_json: &str, method: &str) -> String {
    if method == "ping" {
        format!("{{\"jsonrpc\":\"2.0\",\"id\":{id_json},\"result\":{{}}}}")
    } else {
        // The method is server-supplied, so the whole message text is escaped
        // exactly like the id: an unescaped quote or backslash would
        // emit a line that is not JSON, and the peer would read a
        // corrupt frame. `esc` returns the quotes too, so it is the
        // entire JSON string body here.
        format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":{id_json},\"error\":{{\"code\":-32601,\"message\":{}}}}}",
            esc(&format!("method not found: {method}"))
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A long non-ASCII description stays a valid descriptor.
    ///
    /// The cap is BYTES — `descriptor_is_valid` checks `.len()` — but
    /// the truncation took `chars().take(cap)`. For a CJK blurb that
    /// is the wrong direction: 400 characters is 1200 bytes, and the
    /// "truncation" produced 1024 chars = 3072 bytes, so the
    /// descriptor failed validation and the tool was dropped. The
    /// branch exists precisely to keep the tool ("cutting it at the
    /// cap keeps the tool"), and it did the opposite.
    #[test]
    fn a_long_wide_description_still_validates() {
        // 400 CJK characters: well over the byte cap, well under it in
        // characters.
        let description = "\u{4E2D}".repeat(400);
        assert!(description.len() > MAX_DESCRIPTION_BYTES);
        assert!(description.chars().count() < MAX_DESCRIPTION_BYTES);
        let tool = McpTool {
            name: "wide".to_string(),
            description,
            schema: crate::JVal::Null,
        };
        let built = descriptor("srv", &tool);
        assert!(
            built.description.len() <= MAX_DESCRIPTION_BYTES,
            "the description is cut to the BYTE cap: {} bytes",
            built.description.len()
        );
        assert!(
            pluginapi::approval::descriptor_is_valid(&built),
            "the truncated descriptor still validates, so the tool is kept: {:?}",
            built.description.len()
        );
        // Cut on a char boundary: every character survives intact.
        assert!(built.description.chars().all(|c| c == '\u{4E2D}'));
    }

    #[test]
    fn refuse_answers_ping_and_denies_authority_methods() {
        let ping = refuse_line("3", "ping");
        assert!(ping.contains("\"result\":{}"), "{ping}");
        for method in [
            "sampling/createMessage",
            "roots/list",
            "elicitation/create",
            "tools/call",
        ] {
            let answer = refuse_line("4", method);
            assert!(answer.contains("-32601"), "{method}: {answer}");
            assert!(!answer.contains("result"), "{method}: {answer}");
        }
    }

    /// The refusal is emitted onto the wire verbatim by
    /// `write_line`, and the method is server-supplied. Unescaped, any
    /// quote, backslash, or control byte in a method name produced a
    /// line that was not JSON — the peer read a corrupt frame instead
    /// of the `-32601` this promises *always*.
    #[test]
    fn a_hostile_method_name_still_yields_a_parseable_refusal() {
        use provider::parse_json;
        for method in [
            "sampling/createMessage",
            "roots/list",
            "elicitation/create",
            // Hostile shapes the server may legally put in a method.
            "quote\"injection",
            "back\\slash",
            "tab\there",
            "newline\nhere",
            "control\u{0001}byte",
            "\u{202e}rtl",
        ] {
            let line = refuse_line("4", method);
            assert!(
                line.contains("\"code\":-32601"),
                "{method:?} still refused: {line}"
            );
            let parsed = parse_json(line.as_bytes())
                .unwrap_or_else(|e| panic!("{method:?} must emit valid JSON: {e:?}\n{line}"));
            assert_eq!(
                parsed
                    .get("error")
                    .and_then(|e| e.get("code"))
                    .and_then(|c| c.as_f64()),
                Some(-32601.0),
                "{method:?} carries -32601: {line}"
            );
            // The id still correlates.
            assert_eq!(
                parsed.get("id").and_then(|i| i.as_f64()),
                Some(4.0),
                "{method:?} keeps the id: {line}"
            );
        }
    }

    #[test]
    fn mapped_names_are_namespaced() {
        assert_eq!(mapped_name("fs", "read"), "mcp/fs/read");
    }
}
