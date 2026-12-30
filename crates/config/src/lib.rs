//! Layered configuration and secret handling (EVE-31).
//!
//! Config files hold non-secret settings only: `section.key = value`
//! lines merged across default, user, project and session layers.
//! Credentials live in the environment and are referenced by name,
//! so library code never holds key material. Nothing in any layer
//! can cause a plugin binary to execute: repo-suggested plugins
//! resolve to disabled unless the user layer allowlists them, and
//! the plugin binary directory always comes from the user layer.

pub mod credentials;
pub mod discover;
pub mod share_trust;
pub mod trust;

/// Env override for the user config file location.
pub const CONFIG_FILE_ENV: &str = "WISP_CONFIG_FILE";

/// Resolves the user config file: explicit env override, else
/// `$HOME/.config/wisp/config`. A missing file means defaults;
/// callers treat anything else unreadable as fail-closed defaults
/// with a notice, never a refusal to start.
pub fn default_config_path() -> PathBuf {
    if let Some(path) = std::env::var_os(CONFIG_FILE_ENV) {
        return PathBuf::from(path);
    }
    match std::env::var_os("HOME") {
        Some(home) => Path::new(&home).join(".config").join("wisp").join("config"),
        None => PathBuf::from("~/.config/wisp/config"),
    }
}

/// Env override for the project config file location.
pub const PROJECT_CONFIG_ENV: &str = "WISP_PROJECT_CONFIG_FILE";

/// Optional built-in capability names accepted by `tools.builtins`.
/// Keeping the set here lets config validation and the host agree.
pub const BUILTIN_DIAGNOSTICS: &str = "diagnostics";
/// The opt-in `ask_question` tool (eve parity: not in the default loadout).
pub const BUILTIN_ASK_QUESTION: &str = "ask_question";
/// The opt-in `web_fetch` tool (SSRF-guarded HTTP fetch).
pub const BUILTIN_WEB_FETCH: &str = "web_fetch";
/// The opt-in `web_search` tool (operator-configured provider seam).
pub const BUILTIN_WEB_SEARCH: &str = "web_search";
/// The opt-in `schedule` tool (dynamic creator-owned schedules).
pub const BUILTIN_SCHEDULE: &str = "schedule";
/// The opt-in `agent` tool (delegation to a declared subagent specialist).
pub const BUILTIN_AGENT: &str = "agent";
/// The opt-in `sleep` tool (durable bounded timer wait).
pub const BUILTIN_SLEEP: &str = "sleep";
/// The opt-in `code` tool (host-executed tool-composition script).
pub const BUILTIN_CODE: &str = "code";
/// The opt-in `state` tool (durable per-session state slots).
pub const BUILTIN_STATE: &str = "state";
/// Default maximum for one `tool/sleep` wait, in seconds.
pub const DEFAULT_SLEEP_MAX_SECONDS: u64 = 300;
/// Hard ceiling for a configured `tool/sleep` wait, in seconds.
pub const SLEEP_MAX_SECONDS_CEILING: u64 = 3600;

/// Resolves the project config file: explicit env override, else
/// `<cwd>/.wisp/config`. The project layer is checked into repos
/// and may be attacker-controlled, so the trust machinery in
/// `docs/design/config-secrets-v0.md` ("No automatic execution
/// of repo-suggested plugins") treats it as untrusted:
/// `plugins.allow` entries from this layer take effect only when
/// each name is ALSO present in the user layer's `plugins.allow`,
/// and `plugins.dir` from this layer is ignored unless the user
/// layer also sets it. A missing file is an empty layer (the same
/// fail-closed default as the user layer), so callers treat a
/// missing project file as "no project config" without erroring.
pub fn default_project_config_path() -> PathBuf {
    if let Some(path) = std::env::var_os(PROJECT_CONFIG_ENV) {
        return PathBuf::from(path);
    }
    match std::env::current_dir() {
        Ok(cwd) => cwd.join(".wisp").join("config"),
        Err(_) => PathBuf::from(".wisp/config"),
    }
}

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::path::{Path, PathBuf};

/// Files larger than this are refused before parsing.
pub const MAX_CONFIG_BYTES: u64 = 32768;
/// Loopback placeholder: never a real endpoint by accident.
pub const DEFAULT_BASE_URL: &str = "http://127.0.0.1:1/";
/// Default connect/send deadline in milliseconds.
pub const DEFAULT_CONNECT_TIMEOUT_MS: u64 = 10_000;
/// Default idle-read deadline in milliseconds.
pub const DEFAULT_IDLE_TIMEOUT_MS: u64 = 30_000;
/// Upper bound for the idle-read deadline (mirrors `provider`).
pub const MAX_IDLE_TIMEOUT_MS: u64 = 300_000;
/// Upper bound for the connect/send deadline in milliseconds.
pub const MAX_CONNECT_TIMEOUT_MS: u64 = 300_000;
/// Default per-session storage budget: 1 GiB.
pub const DEFAULT_QUOTA_BYTES: u64 = 1_073_741_824;
/// Smallest accepted per-session storage budget: 1 MiB.
pub const MIN_QUOTA_BYTES: u64 = 1_048_576;

/// Precedence of one configuration layer, lowest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LayerKind {
    Default,
    User,
    Project,
    Session,
}

/// One parsed `section.key = value` line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Dotted key, e.g. `provider.model`.
    pub key: String,
    /// Raw value with surrounding whitespace trimmed.
    pub value: String,
    /// 1-based line number in the source file (0 for session sets).
    pub line: u32,
}

/// Configuration failure. Every variant renders with the file path
/// (and line, when the failure is line-specific) so a broken file
/// is actionable without a second tool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    Io {
        path: PathBuf,
        message: String,
    },
    TooLarge {
        path: PathBuf,
        bytes: u64,
    },
    MalformedLine {
        path: PathBuf,
        line: u32,
    },
    DuplicateKey {
        path: PathBuf,
        key: String,
        line: u32,
    },
    UnknownKey {
        path: PathBuf,
        key: String,
        line: u32,
    },
    InvalidValue {
        path: PathBuf,
        key: String,
        /// 1-based source line when the value came from a file layer.
        line: Option<u32>,
        reason: String,
    },
    MissingCredential {
        key: String,
        var: String,
    },
    UnsafePermissions {
        path: PathBuf,
        mode: u32,
    },
    PluginDisabled {
        name: String,
    },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::Io { path, message } => {
                write!(f, "config {}: io error: {}", path.display(), message)
            }
            ConfigError::TooLarge { path, bytes } => write!(
                f,
                "config {}: file is {} bytes, limit is {}",
                path.display(),
                bytes,
                MAX_CONFIG_BYTES
            ),
            ConfigError::MalformedLine { path, line } => write!(
                f,
                "config {}:{}: expected `section.key = value`, `#` comment, or blank line",
                path.display(),
                line
            ),
            ConfigError::DuplicateKey { path, key, line } => write!(
                f,
                "config {}:{}: duplicate key `{}`",
                path.display(),
                line,
                key
            ),
            ConfigError::UnknownKey { path, key, line } => {
                let hint = if is_secret_like(key) {
                    ". secrets are never stored in config files; use the `<name>_env` form to reference an environment variable"
                } else {
                    ""
                };
                write!(
                    f,
                    "config {}:{}: unknown key `{}`{}",
                    path.display(),
                    line,
                    key,
                    hint
                )
            }
            ConfigError::InvalidValue { path, key, line, reason } => match line {
                Some(line) => write!(
                    f,
                    "config {}:{}: invalid value for `{}`: {}",
                    path.display(),
                    line,
                    key,
                    reason
                ),
                None => write!(
                    f,
                    "config {}: invalid value for `{}`: {}",
                    path.display(),
                    key,
                    reason
                ),
            },
            ConfigError::MissingCredential { key, var } => write!(
                f,
                "config: `{}` references environment variable `${}`, which is unset or empty",
                key, var
            ),
            ConfigError::UnsafePermissions { path, mode } => write!(
                f,
                "config {}: permissions {:o} are too open; config files must not be group/other-readable or writable",
                path.display(),
                mode
            ),
            ConfigError::PluginDisabled { name } => write!(
                f,
                "plugin `{}` is suggested by a project/session layer but not allowlisted in the user layer; add it to the user `plugins.allow` to enable",
                name
            ),
        }
    }
}

impl std::error::Error for ConfigError {}

/// Keys ending in one of these segments can never appear in a
/// config file; they are rejected as unknown with a hint. The
/// `<name>_env` reference forms are the legitimate way to name
/// credentials and are always allowed.
fn is_secret_like(key: &str) -> bool {
    let last = key.rsplit('.').next().unwrap_or(key);
    if last.ends_with("_env") {
        return false;
    }
    ["api_key", "secret", "token", "password"]
        .iter()
        .any(|suffix| last == *suffix || last.ends_with(&format!("_{suffix}")))
}

/// The documented key set. Anything else is [`ConfigError::UnknownKey`].
fn is_known_key(key: &str) -> bool {
    matches!(
        key,
        "provider.base_url"
            | "provider.model"
            | "provider.api_key_env"
            | "provider.connect_timeout_ms"
            | "provider.idle_timeout_ms"
            | "plugins.allow"
            | "plugins.dir"
            | "tools.builtins"
            | "tools.surface"
            | "tools.sleep_max_seconds"
            | "policy.deny_tools"
            | "policy.approval"
            | "policy.destructive_ask" // legacy no-op; retained so old configs do not block startup
            | "session.quota_bytes"
            | "ui.completion_rows"
            | "web.url_policy"
            | "web.search_endpoint"
            | "web.search_api_key_env"
    ) || is_virtual_key(key)
        || is_hook_key(key)
        || approval_tool_name(key).is_some()
}

/// The tool name in a `policy.approval.<tool>` key, when the key has
/// that shape and the tool name is a valid protocol name.
fn approval_tool_name(key: &str) -> Option<&str> {
    let name = key.strip_prefix("policy.approval.")?;
    (!name.is_empty() && corelib::ids::is_valid_id_syntax(name)).then_some(name)
}

/// Whether the key is a well-shaped virtual-model key:
/// `virtual.<name>.routes|policy` with a lowercase `[a-z0-9-_]`
/// name. Malformed virtual keys are unknown keys — loud at load,
/// with the line named — while well-shaped keys with bad values
/// fail later as invalid values, where the reason can name the
/// value.
fn is_virtual_key(key: &str) -> bool {
    let Some(rest) = key.strip_prefix("virtual.") else {
        return false;
    };
    let Some((name, field)) = rest.rsplit_once('.') else {
        return false;
    };
    if !matches!(field, "routes" | "policy") {
        return false;
    }
    !name.is_empty()
        && name.len() <= 64
        && name.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-' || byte == b'_'
        })
}

/// Whether the key configures a hook subscription: `hooks.<name>`
/// with a registry-valid name. Everything after the prefix is the
/// name, so dotted names are unambiguous, and names the registry
/// would reject are unknown keys — loud at load, with the line
/// named — while well-shaped keys with bad classes fail later as
/// invalid values, where the reason can name the value.
fn is_hook_key(key: &str) -> bool {
    hook_name(key).is_some()
}

fn hook_name(key: &str) -> Option<String> {
    let name = key.strip_prefix("hooks.")?;
    if name.is_empty() || name.len() > 128 {
        return None;
    }
    if !corelib::ids::is_valid_id_syntax(name) {
        return None;
    }
    Some(name.to_string())
}

/// Basic syntax gate for `web.search_endpoint`: absolute `http://` or
/// `https://`, non-empty host, no userinfo, no fragment, no whitespace,
/// control bytes, or backslash, ≤ 2048 bytes. The fetch-side URL parser
/// repeats the full checks on use.
fn validate_web_endpoint(value: &str) -> Result<(), String> {
    if value.len() > 2048 {
        return Err(format!(
            "web.search_endpoint exceeds 2048 bytes ({})",
            value.len()
        ));
    }
    if !value.is_ascii()
        || value.bytes().any(|byte| byte <= 0x20 || byte == 0x7f)
        || value.contains('#')
        || value.contains('\\')
    {
        return Err(
            "web.search_endpoint must be ASCII without whitespace, control bytes, backslash, or fragment"
                .to_string(),
        );
    }
    let rest = value
        .strip_prefix("http://")
        .or_else(|| value.strip_prefix("https://"))
        .ok_or_else(|| "web.search_endpoint must start with http:// or https://".to_string())?;
    let authority_end = rest.find(['/', '?']).unwrap_or(rest.len());
    let authority = rest.get(..authority_end).unwrap_or("");
    if authority.is_empty() {
        return Err("web.search_endpoint has no host".to_string());
    }
    if authority.contains('@') {
        return Err("web.search_endpoint must not carry userinfo".to_string());
    }
    Ok(())
}

/// Environment variable name shape for `web.search_api_key_env`.
fn valid_env_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.bytes().enumerate().all(|(index, byte)| {
            if index == 0 {
                byte.is_ascii_alphabetic() || byte == b'_'
            } else {
                byte.is_ascii_alphanumeric() || byte == b'_'
            }
        })
}

/// Strictly parse one layer's text. Unknown keys, duplicates and
/// malformed lines are errors carrying the 1-based line number.
pub fn parse_layer(text: &str, path: &Path) -> Result<Vec<Entry>, ConfigError> {
    let mut entries = Vec::new();
    for (index, raw_line) in text.lines().enumerate() {
        let line = (index + 1) as u32;
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some(eq) = trimmed.find('=') else {
            return Err(ConfigError::MalformedLine {
                path: path.to_path_buf(),
                line,
            });
        };
        let key = trimmed[..eq].trim().to_string();
        let value = trimmed[eq + 1..].trim().to_string();
        if key.is_empty() || key.contains(char::is_whitespace) {
            return Err(ConfigError::MalformedLine {
                path: path.to_path_buf(),
                line,
            });
        }
        if !is_known_key(&key) || is_secret_like(&key) {
            return Err(ConfigError::UnknownKey {
                path: path.to_path_buf(),
                key,
                line,
            });
        }
        if entries.iter().any(|entry: &Entry| entry.key == key) {
            return Err(ConfigError::DuplicateKey {
                path: path.to_path_buf(),
                key,
                line,
            });
        }
        entries.push(Entry { key, value, line });
    }
    Ok(entries)
}

/// Merged multi-layer configuration. Per-key merge: a higher layer
/// replaces the whole value; layers never delete keys.
/// User-layer-only plugin settings. This deliberately does not call
/// [`Config::resolve`], so a missing provider model or credential
/// cannot prevent an inert local-plugin discovery/status command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginSettings {
    /// Absolute install-store directory from the user layer, if set.
    pub dir: Option<PathBuf>,
    /// Plugin names explicitly trusted by the user layer.
    pub allow: Vec<String>,
}

/// Validated user-layer approval shapes: the agent-wide default and
/// per-tool declarations. `None` default means the shape is omitted
/// (`never()`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ApprovalShapes {
    pub default: Option<pluginapi::approval::ApprovalShape>,
    pub tools: BTreeMap<String, pluginapi::approval::ApprovalShape>,
}

/// URL admission policy for the optional `web_fetch` built-in
/// (`web.url_policy`). The SSRF guard applies under both values; this
/// policy only adds the seen-URL restriction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WebUrlPolicy {
    /// Admit any URL that passes the SSRF guard (default).
    #[default]
    Any,
    /// Admit only URLs seen in direct user messages or structured
    /// `web_search` results in this session.
    SeenOnly,
}

/// Validated user-layer web-tool settings (`web.*` keys). Web tools
/// open outbound sockets, so these keys read the user layer only and a
/// project-layer suggestion is reported as ignored, never applied.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WebSettings {
    /// Fetch URL admission policy.
    pub url_policy: WebUrlPolicy,
    /// Operator-configured `web_search` endpoint; `None` refuses the
    /// call cleanly because no provider is configured.
    pub search_endpoint: Option<String>,
    /// Environment variable holding the search endpoint's bearer token.
    pub search_api_key_env: Option<String>,
}

/// One virtual model from the user layer: a selectable name that
/// picks a physical `(provider, model)` pair per turn. See
/// `docs/design/virtual-models-v0.md`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VirtualModel {
    /// The declared name, as selected (`/model virtual <name>`).
    pub name: String,
    /// Physical pairs in priority order (1–16).
    pub routes: Vec<VirtualRoute>,
    /// How a turn picks its route.
    pub policy: VirtualPolicy,
}

/// One physical pair a virtual model can land on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VirtualRoute {
    /// Provider name as declared (endpoint or contributed plugin).
    pub provider: String,
    /// Model id as declared.
    pub model: String,
}

/// How a virtual model picks its route for a turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VirtualPolicy {
    /// The first route whose source builds. Deterministic.
    Fallback,
    /// `counter % routes.len()`, advancing past unbuildable routes.
    RoundRobin,
}

#[derive(Debug, Clone)]
pub struct Config {
    values: HashMap<String, (String, LayerKind, u32)>,
    /// Path the user layer was loaded from, for error context.
    user_path: Option<PathBuf>,
    /// Path the project layer was loaded from, for error context.
    project_path: Option<PathBuf>,
    /// Snapshot of the user layer's `plugins.allow`: per-key merge
    /// would let a project layer overwrite this evidence, so the
    /// trust decision always reads the snapshot, never the merge.
    /// The 1-based file line of the `plugins.allow` entry is
    /// tracked alongside the names so a `ConfigError::InvalidValue`
    /// raised against a user-layer value can name the user file
    /// and line, not the merged (possibly project) value's path.
    user_allow: (Vec<String>, u32),
    /// Snapshot of the user layer's `plugins.dir`, same reason.
    /// The 1-based line of the entry is tracked so the absolute-path
    /// check can report the user file's own path/line, not the
    /// merged (possibly project) value's path.
    user_dir: Option<(String, u32)>,
    /// Additive exact tool-name denies from each loaded layer. Unlike
    /// ordinary per-key values, a higher layer can only add names; it
    /// cannot remove a lower-layer or built-in deny.
    deny_tool_entries: Vec<(String, LayerKind, u32)>,
    /// Raw user-layer `virtual.*` entries: (key, value, 1-based
    /// line). Virtual models route turns, so they read the user
    /// layer only — a project config can never reroute the
    /// operator — and the snapshot keeps that trust fact the way
    /// `user_allow` does for plugins.
    user_virtual: Vec<(String, String, u32)>,
    /// Raw user-layer `hooks.*` entries: (hook name, declared
    /// class, 1-based line), in file order. Hooks answer tool
    /// admission and observe tool traffic, so they read the user
    /// layer only — a project config can neither arm a veto over
    /// the operator's session nor attach an observer to it — and
    /// file order is chain order.
    user_hooks: Vec<(String, String, u32)>,
    /// Raw user-layer `tools.builtins` entry: optional built-ins
    /// expand the host's tool catalog, so they read the user layer
    /// only. A project config cannot turn an optional capability on
    /// for the operator; its raw value is retained only to report
    /// that the suggestion was ignored.
    user_builtins: Option<(String, u32)>,
    project_builtins: Option<String>,
    /// Raw user-layer `tools.sleep_max_seconds` entry: the timer wait
    /// bound is operator configuration, so the project layer can only
    /// suggest it (ignored with a notice).
    user_sleep_max: Option<(String, u32)>,
    project_sleep_max_seen: bool,
    /// Raw user-layer `tools.surface` entry: exact tool names the
    /// operator surfaces from deferred tools, so they read the user
    /// layer only. A project config cannot surface a tool for the
    /// operator; its raw value is retained only to report that the
    /// suggestion was ignored.
    user_surface: Option<(String, u32)>,
    project_surface: Option<String>,
    /// Raw user-layer approval-shape entries: `(tool or "", value,
    /// 1-based line)`. Shapes set the operator's approval posture, so
    /// they read the user layer only; a project-layer suggestion is
    /// ignored and reported.
    user_approval: Vec<(String, String, u32)>,
    project_approval_seen: bool,
    /// Raw user-layer `web.*` entries: (key, value, 1-based line).
    /// Web tools open outbound sockets, so they read the user layer
    /// only; a project-layer value is retained only to report that
    /// the suggestion was ignored.
    user_web: Vec<(String, String, u32)>,
    project_web_seen: bool,
}

impl Default for Config {
    fn default() -> Self {
        let mut config = Config {
            values: HashMap::new(),
            user_path: None,
            project_path: None,
            user_allow: (Vec::new(), 0),
            user_dir: None,
            deny_tool_entries: Vec::new(),
            user_virtual: Vec::new(),
            user_hooks: Vec::new(),
            user_builtins: None,
            project_builtins: None,
            user_sleep_max: None,
            project_sleep_max_seen: false,
            user_surface: None,
            project_surface: None,
            user_approval: Vec::new(),
            project_approval_seen: false,
            user_web: Vec::new(),
            project_web_seen: false,
        };
        config.values.insert(
            "provider.base_url".to_string(),
            (DEFAULT_BASE_URL.to_string(), LayerKind::Default, 0),
        );
        config.values.insert(
            "provider.model".to_string(),
            (String::new(), LayerKind::Default, 0),
        );
        config.values.insert(
            "provider.api_key_env".to_string(),
            (String::new(), LayerKind::Default, 0),
        );
        config.values.insert(
            "provider.connect_timeout_ms".to_string(),
            (
                DEFAULT_CONNECT_TIMEOUT_MS.to_string(),
                LayerKind::Default,
                0,
            ),
        );
        config.values.insert(
            "provider.idle_timeout_ms".to_string(),
            (DEFAULT_IDLE_TIMEOUT_MS.to_string(), LayerKind::Default, 0),
        );
        config.values.insert(
            "plugins.allow".to_string(),
            (String::new(), LayerKind::Default, 0),
        );
        config.values.insert(
            "plugins.dir".to_string(),
            (String::new(), LayerKind::Default, 0),
        );
        config.values.insert(
            "session.quota_bytes".to_string(),
            (DEFAULT_QUOTA_BYTES.to_string(), LayerKind::Default, 0),
        );
        config.values.insert(
            "policy.deny_tools".to_string(),
            (String::new(), LayerKind::Default, 0),
        );
        config
    }
}

impl Config {
    /// Merge one parsed layer. Entries must come from
    /// [`parse_layer`] so every key is known; callers pass the
    /// layer kind explicitly so precedence is visible.
    pub fn apply_layer(&mut self, entries: Vec<Entry>, kind: LayerKind) {
        for entry in entries {
            if entry.key == "policy.deny_tools" {
                self.deny_tool_entries
                    .push((entry.value.clone(), kind, entry.line));
            }
            if entry.key == "policy.approval" || approval_tool_name(&entry.key).is_some() {
                match kind {
                    LayerKind::User => {
                        let tool = approval_tool_name(&entry.key).unwrap_or("").to_string();
                        self.user_approval
                            .push((tool, entry.value.clone(), entry.line));
                    }
                    LayerKind::Project => self.project_approval_seen = true,
                    _ => {}
                }
            }
            match (kind, entry.key.as_str()) {
                (LayerKind::User, "tools.builtins") => {
                    self.user_builtins = Some((entry.value.clone(), entry.line));
                }
                (LayerKind::Project, "tools.builtins") => {
                    self.project_builtins = Some(entry.value.clone());
                }
                (LayerKind::User, "tools.sleep_max_seconds") => {
                    self.user_sleep_max = Some((entry.value.clone(), entry.line));
                }
                (LayerKind::Project, "tools.sleep_max_seconds") => {
                    self.project_sleep_max_seen = true;
                }
                (LayerKind::User, "tools.surface") => {
                    self.user_surface = Some((entry.value.clone(), entry.line));
                }
                (LayerKind::Project, "tools.surface") => {
                    self.project_surface = Some(entry.value.clone());
                }
                _ => {}
            }
            if entry.key.starts_with("web.") {
                match kind {
                    LayerKind::User => {
                        self.user_web
                            .push((entry.key.clone(), entry.value.clone(), entry.line))
                    }
                    LayerKind::Project => self.project_web_seen = true,
                    _ => {}
                }
            }
            if kind == LayerKind::User {
                match entry.key.as_str() {
                    "plugins.allow" => {
                        self.user_allow = (split_names(&entry.value), entry.line);
                    }
                    "plugins.dir" if !entry.value.is_empty() => {
                        self.user_dir = Some((entry.value.clone(), entry.line));
                    }
                    "plugins.dir" => self.user_dir = None,
                    _ => {}
                }
                if is_virtual_key(&entry.key) {
                    self.user_virtual
                        .push((entry.key.clone(), entry.value.clone(), entry.line));
                }
                if let Some(name) = hook_name(&entry.key) {
                    self.user_hooks
                        .push((name, entry.value.clone(), entry.line));
                }
            }
            self.values
                .insert(entry.key, (entry.value, kind, entry.line));
        }
    }

    /// Session-layer override for one run. The key must be known;
    /// the value is validated at [`Config::resolve`].
    pub fn set_session(&mut self, key: &str, value: &str) -> Result<(), ConfigError> {
        if !is_known_key(key) || is_secret_like(key) {
            return Err(ConfigError::UnknownKey {
                path: PathBuf::from("<session>"),
                key: key.to_string(),
                line: 0,
            });
        }
        if key == "policy.deny_tools" {
            self.deny_tool_entries
                .push((value.to_string(), LayerKind::Session, 0));
        }
        self.values
            .insert(key.to_string(), (value.to_string(), LayerKind::Session, 0));
        Ok(())
    }

    /// Raw merged value for one known key, with its source layer.
    pub fn get(&self, key: &str) -> Option<(&str, LayerKind)> {
        self.values
            .get(key)
            .map(|(value, kind, _)| (value.as_str(), *kind))
    }

    /// Load one file layer. A missing file means an empty layer;
    /// anything else unreadable, oversize, mis-permissioned or
    /// malformed is an error. The metadata gate (size, then Unix
    /// group/other bits) runs before the content is ever read; a
    /// post-read size recheck covers growth between stat and read.
    pub fn load(&mut self, path: &Path, kind: LayerKind) -> Result<(), ConfigError> {
        let metadata = match std::fs::metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(());
            }
            Err(error) => {
                return Err(ConfigError::Io {
                    path: path.to_path_buf(),
                    message: error.to_string(),
                });
            }
        };
        if metadata.len() > MAX_CONFIG_BYTES {
            return Err(ConfigError::TooLarge {
                path: path.to_path_buf(),
                bytes: metadata.len(),
            });
        }
        // The content gates apply to a regular file. Anything else —
        // a directory, a fifo, a device — is refused: reading a fifo
        // blocks until a writer appears, so the historical "read it
        // and fail with `Io`" never actually happened, and a fifo at
        // the config path hung the host at startup with no deadline
        // on it.
        if !metadata.is_file() {
            return Err(ConfigError::Io {
                path: path.to_path_buf(),
                message: "config path is not a regular file".to_string(),
            });
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = metadata.permissions().mode() & 0o777;
            if mode & 0o077 != 0 {
                return Err(ConfigError::UnsafePermissions {
                    path: path.to_path_buf(),
                    mode,
                });
            }
        }
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(());
            }
            Err(error) => {
                return Err(ConfigError::Io {
                    path: path.to_path_buf(),
                    message: error.to_string(),
                });
            }
        };
        if (bytes.len() as u64) > MAX_CONFIG_BYTES {
            return Err(ConfigError::TooLarge {
                path: path.to_path_buf(),
                bytes: bytes.len() as u64,
            });
        }
        let text = String::from_utf8(bytes).map_err(|error| ConfigError::InvalidValue {
            path: path.to_path_buf(),
            key: "<file>".to_string(),
            line: None,
            reason: format!("file is not valid UTF-8: {error}"),
        })?;
        let entries = parse_layer(&text, path)?;
        match kind {
            LayerKind::User => self.user_path = Some(path.to_path_buf()),
            LayerKind::Project => self.project_path = Some(path.to_path_buf()),
            _ => {}
        }
        self.apply_layer(entries, kind);
        Ok(())
    }

    fn err_path(&self, kind: LayerKind) -> PathBuf {
        match kind {
            LayerKind::User => self
                .user_path
                .clone()
                .unwrap_or_else(|| PathBuf::from("<user>")),
            LayerKind::Project => self
                .project_path
                .clone()
                .unwrap_or_else(|| PathBuf::from("<project>")),
            LayerKind::Session => PathBuf::from("<session>"),
            LayerKind::Default => PathBuf::from("<default>"),
        }
    }

    fn raw(&self, key: &str) -> (String, LayerKind) {
        let (value, kind, _) = self.triple(key);
        (value, kind)
    }

    fn triple(&self, key: &str) -> (String, LayerKind, u32) {
        match self.values.get(key) {
            Some((value, kind, line)) => (value.clone(), *kind, *line),
            None => (String::new(), LayerKind::Default, 0),
        }
    }

    /// `InvalidValue` for one known key, carrying the source path
    /// and 1-based file line when the value came from a file layer
    /// (line 0 means default or session layer: no line rendered).
    fn invalid(&self, key: &str, reason: String) -> ConfigError {
        let (_, kind, line) = self.triple(key);
        ConfigError::InvalidValue {
            path: self.err_path(kind),
            key: key.to_string(),
            line: if line == 0 { None } else { Some(line) },
            reason,
        }
    }

    /// Resolve the additive exact-name deny lists from loaded layers.
    /// Names are matched literally; `*` and `?` have no pattern
    /// semantics. Invalid lists fail closed at the caller.
    pub fn denied_tools(&self) -> Result<Vec<String>, ConfigError> {
        let mut names = BTreeSet::new();
        for (raw, kind, line) in &self.deny_tool_entries {
            if raw.trim().is_empty() {
                continue;
            }
            let path = self.err_path(*kind);
            for item in raw.split(',') {
                let name = item.trim();
                if name.is_empty() || !corelib::ids::is_valid_id_syntax(name) {
                    return Err(ConfigError::InvalidValue {
                        path: path.clone(),
                        key: "policy.deny_tools".to_string(),
                        line: if *line == 0 { None } else { Some(*line) },
                        reason: format!(
                            "expected comma-separated exact tool names; {name:?} is not a valid protocol name"
                        ),
                    });
                }
                names.insert(name.to_string());
            }
        }
        Ok(names.into_iter().collect())
    }

    fn parse_u64(&self, key: &str) -> Result<(u64, LayerKind), ConfigError> {
        let (text, kind) = self.raw(key);
        text.parse::<u64>().map(|n| (n, kind)).map_err(|_| {
            let reason = format!("expected a non-negative integer, got `{text}`");
            self.invalid(key, reason)
        })
    }

    /// Validate every value and resolve cross-layer rules. Returns
    /// the effective configuration with republication-safe types.
    /// The resolved value holds the credential's environment
    /// variable *name*, never the secret itself.
    pub fn resolve(&self) -> Result<EffectiveConfig, ConfigError> {
        let (base_url, _) = self.raw("provider.base_url");
        if let Err(reason) = check_base_url(&base_url) {
            return Err(self.invalid("provider.base_url", reason));
        }
        let (model, _) = self.raw("provider.model");
        if model.is_empty() {
            return Err(self.invalid(
                "provider.model",
                "must be set before a provider can be resolved".to_string(),
            ));
        }
        let (connect_timeout_ms, _) = self.parse_u64("provider.connect_timeout_ms")?;
        if connect_timeout_ms == 0 || connect_timeout_ms > MAX_CONNECT_TIMEOUT_MS {
            return Err(self.invalid(
                "provider.connect_timeout_ms",
                format!("must be within 1..={MAX_CONNECT_TIMEOUT_MS}"),
            ));
        }
        let (idle_timeout_ms, _) = self.parse_u64("provider.idle_timeout_ms")?;
        if idle_timeout_ms == 0 || idle_timeout_ms > MAX_IDLE_TIMEOUT_MS {
            return Err(self.invalid(
                "provider.idle_timeout_ms",
                format!("must be within 1..={MAX_IDLE_TIMEOUT_MS}"),
            ));
        }
        let (quota_bytes, _) = self.parse_u64("session.quota_bytes")?;
        if quota_bytes < MIN_QUOTA_BYTES {
            return Err(self.invalid(
                "session.quota_bytes",
                format!("must be at least {MIN_QUOTA_BYTES}"),
            ));
        }
        // The absolute-path check has two paths:
        //  - When the user layer sets `plugins.dir` (captured in
        //    `self.user_dir`), the error must name the user file's
        //    own path and line — NOT the merged (possibly project)
        //    value's path/line. If the project layer is loaded with
        //    a valid `plugins.dir`, the merged triple would
        //    otherwise misattribute a user-file violation to
        //    `<project>/.wisp/config`.
        //  - When only the project or session layer sets
        //    `plugins.dir` (so `self.user_dir` is `None`), the
        //    merged triple is correct: the violation really is in
        //    the project/session file (and the no-auto-exec rule
        //    then drops the value from the effective config, but
        //    the parse-time check still reports the violation).
        if let Some((ref dir, line)) = self.user_dir {
            if !Path::new(dir).is_absolute() {
                return Err(ConfigError::InvalidValue {
                    path: self
                        .user_path
                        .clone()
                        .unwrap_or_else(|| PathBuf::from("<user>")),
                    key: "plugins.dir".to_string(),
                    line: if line == 0 { None } else { Some(line) },
                    reason: "must be an absolute path".to_string(),
                });
            }
        } else {
            let (dir, _) = self.raw("plugins.dir");
            if !dir.is_empty() && !Path::new(&dir).is_absolute() {
                return Err(self.invalid("plugins.dir", "must be an absolute path".to_string()));
            }
        }
        let (api_key_env, _) = self.raw("provider.api_key_env");
        if api_key_env.is_empty() {
            return Err(ConfigError::MissingCredential {
                key: "provider.api_key_env".to_string(),
                var: "<unset>".to_string(),
            });
        }
        // No-auto-exec: the effective binary directory always comes
        // from the user-layer snapshot; project/session suggestions
        // are dropped even though they win the per-key merge.
        let plugins_dir = self.user_dir.as_ref().map(|(d, _)| d.clone());
        // No-auto-exec: project/session allowlist entries count only
        // when the user-layer snapshot allowlists the same name.
        let (user_allow_names, _) = &self.user_allow;
        let (merged_allow, _) = self.raw("plugins.allow");
        let mut plugins_allow = Vec::new();
        for name in split_names(&merged_allow) {
            if user_allow_names.iter().any(|allowed| allowed == &name)
                && !plugins_allow.contains(&name)
            {
                plugins_allow.push(name);
            }
        }
        let deny_tools = self.denied_tools()?;
        Ok(EffectiveConfig {
            base_url,
            model,
            api_key_env,
            connect_timeout_ms,
            idle_timeout_ms,
            plugins_allow,
            plugins_dir,
            quota_bytes,
            deny_tools,
        })
    }

    /// Read only the user-layer plugin directory and allowlist.
    /// Provider settings are intentionally not resolved here. Project
    /// and session suggestions cannot change either trust fact.
    pub fn user_plugin_settings(&self) -> Result<PluginSettings, ConfigError> {
        // The absolute-path check is on the user-layer value, so the
        // error must name the user file's own path and line — not
        // the merged (possibly project) value's path/line. If the
        // project layer is loaded with a valid `plugins.dir`, the
        // merged triple would otherwise misattribute a user-file
        // violation to `<project>/.wisp/config`.
        let (allow, _allow_line) = self.user_allow.clone();
        let dir = self
            .user_dir
            .clone()
            .map(|(path, line)| {
                if Path::new(&path).is_absolute() {
                    Ok(PathBuf::from(path))
                } else {
                    Err(ConfigError::InvalidValue {
                        path: self
                            .user_path
                            .clone()
                            .unwrap_or_else(|| PathBuf::from("<user>")),
                        key: "plugins.dir".to_string(),
                        line: if line == 0 { None } else { Some(line) },
                        reason: "must be an absolute path".to_string(),
                    })
                }
            })
            .transpose()?;
        Ok(PluginSettings { dir, allow })
    }

    /// Virtual models declared in the user layer, keyed by name.
    ///
    /// Each `virtual.<name>` needs `.routes` (1–16 `provider/model`
    /// pairs in priority order); `.policy` defaults to fallback.
    /// A route naming another virtual is refused, and so is an
    /// exact-duplicate pair (a repeated route would silently weight
    /// round-robin). Errors name the user file and line.
    pub fn virtual_models(&self) -> Result<BTreeMap<String, VirtualModel>, ConfigError> {
        let path = self
            .user_path
            .clone()
            .unwrap_or_else(|| PathBuf::from("<user>"));
        let invalid = |key: &str, line: u32, reason: String| ConfigError::InvalidValue {
            path: path.clone(),
            key: key.to_string(),
            line: if line == 0 { None } else { Some(line) },
            reason,
        };
        let mut grouped: BTreeMap<String, BTreeMap<String, (String, u32)>> = BTreeMap::new();
        for (key, value, line) in &self.user_virtual {
            let rest = key.strip_prefix("virtual.").unwrap_or_default();
            let Some((name, field)) = rest.rsplit_once('.') else {
                continue;
            };
            grouped
                .entry(name.to_string())
                .or_default()
                .insert(field.to_string(), (value.clone(), *line));
        }
        let mut models = BTreeMap::new();
        for (name, fields) in grouped {
            let (routes_value, routes_line) = fields.get("routes").ok_or_else(|| {
                invalid(
                    &format!("virtual.{name}.routes"),
                    fields.values().map(|(_, line)| *line).min().unwrap_or(0),
                    format!("virtual.{name} needs routes: nothing to route to"),
                )
            })?;
            let mut routes = Vec::new();
            let mut seen = BTreeSet::new();
            for pair in routes_value.split(',') {
                let pair = pair.trim();
                let Some((provider, model)) = pair.split_once('/') else {
                    return Err(invalid(
                        &format!("virtual.{name}.routes"),
                        *routes_line,
                        format!("route {pair:?} is not provider/model"),
                    ));
                };
                let provider = provider.trim();
                let model = model.trim();
                if crate::credentials::normalize_provider(provider).is_none() {
                    return Err(invalid(
                        &format!("virtual.{name}.routes"),
                        *routes_line,
                        format!("route {pair:?} names an invalid provider"),
                    ));
                }
                if model.is_empty()
                    || model.len() > 256
                    || model.bytes().any(|byte| {
                        byte == 0 || byte.is_ascii_control() || byte.is_ascii_whitespace()
                    })
                {
                    return Err(invalid(
                        &format!("virtual.{name}.routes"),
                        *routes_line,
                        format!("route {pair:?} names an invalid model"),
                    ));
                }
                if provider == "virtual" {
                    return Err(invalid(
                        &format!("virtual.{name}.routes"),
                        *routes_line,
                        "a virtual model cannot route to another virtual model".to_string(),
                    ));
                }
                if !seen.insert((provider.to_string(), model.to_string())) {
                    return Err(invalid(
                        &format!("virtual.{name}.routes"),
                        *routes_line,
                        format!("duplicate route {pair:?}"),
                    ));
                }
                routes.push(VirtualRoute {
                    provider: provider.to_string(),
                    model: model.to_string(),
                });
            }
            if routes.is_empty() || routes.len() > 16 {
                return Err(invalid(
                    &format!("virtual.{name}.routes"),
                    *routes_line,
                    "routes lists 1-16 provider/model pairs".to_string(),
                ));
            }
            let policy = match fields.get("policy") {
                None => VirtualPolicy::Fallback,
                Some((value, line)) => match value.trim() {
                    "fallback" => VirtualPolicy::Fallback,
                    "round-robin" => VirtualPolicy::RoundRobin,
                    other => {
                        return Err(invalid(
                            &format!("virtual.{name}.policy"),
                            *line,
                            format!("policy {other:?} is not fallback or round-robin"),
                        ));
                    }
                },
            };
            models.insert(
                name.clone(),
                VirtualModel {
                    name,
                    routes,
                    policy,
                },
            );
        }
        Ok(models)
    }

    /// Hook subscriptions from the user layer only: (hook name,
    /// declared class) pairs in file order, which is chain order.
    /// Entries fail as invalid values when the class is not one of
    /// `permission`, `advisory`, or `observer`; names the registry
    /// would reject never reach this accessor because their keys
    /// are unknown at load.
    pub fn hooks(&self) -> Result<Vec<(String, pluginapi::registry::HookClass)>, ConfigError> {
        let path = self
            .user_path
            .clone()
            .unwrap_or_else(|| PathBuf::from("<user>"));
        let mut configured = Vec::with_capacity(self.user_hooks.len());
        for (name, class, line) in &self.user_hooks {
            let class = match class.trim() {
                "permission" => pluginapi::registry::HookClass::Permission,
                "advisory" => pluginapi::registry::HookClass::Advisory,
                "observer" => pluginapi::registry::HookClass::Observer,
                other => {
                    return Err(ConfigError::InvalidValue {
                        path: path.clone(),
                        key: format!("hooks.{name}"),
                        line: if *line == 0 { None } else { Some(*line) },
                        reason: format!("class {other:?} is not permission, advisory, or observer"),
                    });
                }
            };
            // Duplicate keys within a layer are rejected by
            // `parse_layer`, and this snapshot holds the user
            // layer only, so each name appears exactly once.
            configured.push((name.clone(), class));
        }
        Ok(configured)
    }

    /// Optional built-in capability names enabled by the user layer's
    /// `tools.builtins` key. A project-layer value never reaches this
    /// list; it is only reported by [`Self::project_builtin_suggestion`]
    /// so the session can say the suggestion was ignored.
    ///
    /// Values are comma-separated names from the fixed supported set.
    /// Empty names, duplicates, and unknown names are `InvalidValue`
    /// naming the user file and line; an empty value disables all
    /// optional built-ins.
    pub fn builtin_tools(&self) -> Result<Vec<String>, ConfigError> {
        let Some((raw, line)) = &self.user_builtins else {
            return Ok(Vec::new());
        };
        if raw.trim().is_empty() {
            return Ok(Vec::new());
        }
        let path = self
            .user_path
            .clone()
            .unwrap_or_else(|| PathBuf::from("<user>"));
        let mut names = BTreeSet::new();
        for item in raw.split(',') {
            let name = item.trim();
            if name.is_empty() {
                return Err(ConfigError::InvalidValue {
                    path,
                    key: "tools.builtins".to_string(),
                    line: if *line == 0 { None } else { Some(*line) },
                    reason: "expected comma-separated optional built-in names; empty entry"
                        .to_string(),
                });
            }
            if name != crate::BUILTIN_DIAGNOSTICS
                && name != crate::BUILTIN_ASK_QUESTION
                && name != crate::BUILTIN_WEB_FETCH
                && name != crate::BUILTIN_WEB_SEARCH
                && name != crate::BUILTIN_SCHEDULE
                && name != crate::BUILTIN_AGENT
                && name != crate::BUILTIN_SLEEP
                && name != crate::BUILTIN_CODE
                && name != crate::BUILTIN_STATE
            {
                return Err(ConfigError::InvalidValue {
                    path,
                    key: "tools.builtins".to_string(),
                    line: if *line == 0 { None } else { Some(*line) },
                    reason: format!(
                        "unknown optional built-in `{name}` (available: {}, {}, {}, {}, {}, {}, {}, {}, {})",
                        crate::BUILTIN_DIAGNOSTICS,
                        crate::BUILTIN_ASK_QUESTION,
                        crate::BUILTIN_WEB_FETCH,
                        crate::BUILTIN_WEB_SEARCH,
                        crate::BUILTIN_SCHEDULE,
                        crate::BUILTIN_AGENT,
                        crate::BUILTIN_SLEEP,
                        crate::BUILTIN_CODE,
                        crate::BUILTIN_STATE
                    ),
                });
            }
            if !names.insert(name.to_string()) {
                return Err(ConfigError::InvalidValue {
                    path,
                    key: "tools.builtins".to_string(),
                    line: if *line == 0 { None } else { Some(*line) },
                    reason: format!("duplicate optional built-in `{name}`"),
                });
            }
        }
        Ok(names.into_iter().collect())
    }

    /// Raw project-layer `tools.builtins` value, when present. Optional
    /// built-ins are user-layer only, so callers use this for an honest
    /// "ignored" notice rather than applying the suggestion.
    pub fn project_builtin_suggestion(&self) -> Option<&str> {
        self.project_builtins.as_deref()
    }

    /// The maximum wait one `tool/sleep` call may request, in seconds
    /// (`tools.sleep_max_seconds`, user layer only). Absent means
    /// [`DEFAULT_SLEEP_MAX_SECONDS`]; the value must be an integer from
    /// 1 through [`SLEEP_MAX_SECONDS_CEILING`].
    pub fn sleep_max_seconds(&self) -> Result<u64, ConfigError> {
        let Some((raw, line)) = &self.user_sleep_max else {
            return Ok(crate::DEFAULT_SLEEP_MAX_SECONDS);
        };
        let value = raw.trim();
        let parsed = value.parse::<u64>().ok();
        match parsed {
            Some(seconds) if (1..=crate::SLEEP_MAX_SECONDS_CEILING).contains(&seconds) => {
                Ok(seconds)
            }
            _ => {
                let path = self
                    .user_path
                    .clone()
                    .unwrap_or_else(|| PathBuf::from("<user>"));
                Err(ConfigError::InvalidValue {
                    path,
                    key: "tools.sleep_max_seconds".to_string(),
                    line: if *line == 0 { None } else { Some(*line) },
                    reason: format!(
                        "expected an integer from 1 to {} seconds, got `{value}`",
                        crate::SLEEP_MAX_SECONDS_CEILING
                    ),
                })
            }
        }
    }

    /// Whether the project layer carried a `tools.sleep_max_seconds`
    /// suggestion. The timer bound is operator configuration, so
    /// callers use this for an honest "ignored" notice.
    pub fn project_sleep_suggestion(&self) -> bool {
        self.project_sleep_max_seen
    }

    /// Validated web-tool settings from the user layer (`web.url_policy`,
    /// `web.search_endpoint`, `web.search_api_key_env`). Project-layer
    /// values never reach this result; see [`Self::project_web_suggestion`]
    /// for the ignored notice. An invalid value is `InvalidValue` naming
    /// the user file and line.
    pub fn web_settings(&self) -> Result<WebSettings, ConfigError> {
        let path = self
            .user_path
            .clone()
            .unwrap_or_else(|| PathBuf::from("<user>"));
        let mut settings = WebSettings::default();
        for (key, raw, line) in &self.user_web {
            let line = if *line == 0 { None } else { Some(*line) };
            match key.as_str() {
                "web.url_policy" => {
                    settings.url_policy = match raw.trim() {
                        "any" => WebUrlPolicy::Any,
                        "seen-only" => WebUrlPolicy::SeenOnly,
                        other => {
                            return Err(ConfigError::InvalidValue {
                                path: path.clone(),
                                key: key.clone(),
                                line,
                                reason: format!("expected `any` or `seen-only`, got `{other}`"),
                            });
                        }
                    };
                }
                "web.search_endpoint" => {
                    let value = raw.trim();
                    if !value.is_empty() {
                        validate_web_endpoint(value).map_err(|reason| {
                            ConfigError::InvalidValue {
                                path: path.clone(),
                                key: key.clone(),
                                line,
                                reason,
                            }
                        })?;
                        settings.search_endpoint = Some(value.to_string());
                    }
                }
                "web.search_api_key_env" => {
                    let value = raw.trim();
                    if !value.is_empty() {
                        if !valid_env_name(value) {
                            return Err(ConfigError::InvalidValue {
                                path: path.clone(),
                                key: key.clone(),
                                line,
                                reason: format!(
                                    "expected an environment variable name, got `{value}`"
                                ),
                            });
                        }
                        settings.search_api_key_env = Some(value.to_string());
                    }
                }
                _ => {}
            }
        }
        Ok(settings)
    }

    /// Whether the project layer carried any `web.*` suggestion. Web
    /// tools and their endpoint are user-layer only, so callers use
    /// this for an honest "ignored" notice rather than applying it.
    pub fn project_web_suggestion(&self) -> bool {
        self.project_web_seen
    }

    /// Exact tool names the user layer surfaces from deferred tools
    /// (`tools.surface`). A project-layer value never reaches this
    /// list; it is only reported by [`Self::project_surface_suggestion`]
    /// so the session can say the suggestion was ignored.
    ///
    /// Comma-separated exact tool names, 1–32 of them, no empty entries
    /// or duplicates; each name follows the identifier rule (1–128
    /// printable ASCII bytes, no quotes or backslash). An empty value
    /// surfaces nothing. An invalid value is `InvalidValue` naming the
    /// user file and line and stops session startup.
    pub fn surfaced_tools(&self) -> Result<Vec<String>, ConfigError> {
        let Some((raw, line)) = &self.user_surface else {
            return Ok(Vec::new());
        };
        if raw.trim().is_empty() {
            return Ok(Vec::new());
        }
        let path = self
            .user_path
            .clone()
            .unwrap_or_else(|| PathBuf::from("<user>"));
        let mut names: Vec<String> = Vec::new();
        for item in raw.split(',') {
            let name = item.trim();
            if name.is_empty() || !corelib::ids::is_valid_id_syntax(name) {
                return Err(ConfigError::InvalidValue {
                    path,
                    key: "tools.surface".to_string(),
                    line: if *line == 0 { None } else { Some(*line) },
                    reason: format!(
                        "expected comma-separated exact tool names; {name:?} is not a valid identifier"
                    ),
                });
            }
            if names.len() >= 32 {
                return Err(ConfigError::InvalidValue {
                    path,
                    key: "tools.surface".to_string(),
                    line: if *line == 0 { None } else { Some(*line) },
                    reason: "more than 32 surfaced tool names".to_string(),
                });
            }
            if names.contains(&name.to_string()) {
                return Err(ConfigError::InvalidValue {
                    path,
                    key: "tools.surface".to_string(),
                    line: if *line == 0 { None } else { Some(*line) },
                    reason: format!("duplicate surfaced tool `{name}`"),
                });
            }
            names.push(name.to_string());
        }
        Ok(names)
    }

    /// Raw project-layer `tools.surface` value, when present. Deferred
    /// tools are surfaced only in the user config, so callers use this
    /// for an honest "ignored" notice rather than applying it.
    pub fn project_surface_suggestion(&self) -> Option<&str> {
        self.project_surface.as_deref()
    }

    /// Approval shapes declared in the user layer: the agent-wide
    /// shape (`policy.approval`) and per-tool shapes
    /// (`policy.approval.<tool>`). Values are one of `never`, `always`,
    /// `once`, `auto`, `steered`; an unknown word or a malformed key
    /// value is an `InvalidValue` naming the user file and line.
    pub fn approval_shapes(&self) -> Result<ApprovalShapes, ConfigError> {
        let path = self
            .user_path
            .clone()
            .unwrap_or_else(|| PathBuf::from("<user>"));
        let mut shapes = ApprovalShapes::default();
        for (tool, raw, line) in &self.user_approval {
            let word = raw.trim();
            let Some(shape) = pluginapi::approval::ApprovalShape::parse(word) else {
                let key = if tool.is_empty() {
                    "policy.approval".to_string()
                } else {
                    format!("policy.approval.{tool}")
                };
                return Err(ConfigError::InvalidValue {
                    path: path.clone(),
                    key,
                    line: if *line == 0 { None } else { Some(*line) },
                    reason: format!(
                        "unknown approval shape `{raw}` (available: never, always, once, auto, steered)"
                    ),
                });
            };
            if tool.is_empty() {
                shapes.default = Some(shape);
            } else {
                shapes.tools.insert(tool.clone(), shape);
            }
        }
        Ok(shapes)
    }

    /// Whether a project layer set any `policy.approval*` key; the
    /// caller reports the suggestion as ignored.
    pub fn project_approval_suggestion(&self) -> bool {
        self.project_approval_seen
    }

    /// Names of project/session-suggested plugins that resolved to
    /// disabled for lack of user-layer allowlisting. Useful for
    /// actionable diagnostics alongside [`ConfigError::PluginDisabled`].
    pub fn disabled_suggestions(&self) -> Vec<String> {
        let (user_allow_names, _) = &self.user_allow;
        let (merged_allow, _) = self.raw("plugins.allow");
        let mut disabled = Vec::new();
        for name in split_names(&merged_allow) {
            if !user_allow_names.iter().any(|allowed| allowed == &name) && !disabled.contains(&name)
            {
                disabled.push(name);
            }
        }
        disabled
    }

    /// Require one suggested plugin to be enabled. Returns
    /// [`ConfigError::PluginDisabled`] with the user-layer fix when
    /// the name was suggested by a lower-trust layer only.
    /// Require one suggested plugin to be enabled. Underlying
    /// resolution failures propagate unchanged so the real error
    /// (not a misleading allowlisting hint) is reported; only a
    /// cleanly resolved but unallowlisted name yields
    /// [`ConfigError::PluginDisabled`].
    pub fn require_plugin(&self, name: &str) -> Result<(), ConfigError> {
        let effective = self.resolve()?;
        if effective.plugins_allow.iter().any(|n| n == name) {
            Ok(())
        } else {
            Err(ConfigError::PluginDisabled {
                name: name.to_string(),
            })
        }
    }

    /// One-line summary safe for logs: every layer, key and value
    /// except secrets (config files hold none by construction).
    pub fn redacted_summary(&self) -> String {
        let mut keys: Vec<&String> = self.values.keys().collect();
        keys.sort();
        let parts: Vec<String> = keys
            .iter()
            .map(|key| {
                let (value, kind, _) = &self.values[*key];
                format!("{key}={value}@{kind:?}")
            })
            .collect();
        format!("config [{}]", parts.join(" "))
    }
}

/// Refuse everything `provider` refuses: non-HTTP schemes,
/// empty URLs/hosts, and IPv6 literals (out of scope for v0).
/// Mirrors `parse_target` so bad endpoints fail at the config
/// gate, not mid-request. `https://` is accepted since EVE-54
/// (vendored rustls upgrades the socket at connect).
fn check_base_url(base_url: &str) -> Result<(), String> {
    let rest = base_url
        .strip_prefix("http://")
        .or_else(|| base_url.strip_prefix("https://"))
        .ok_or_else(|| "must start with `http://` or `https://`".to_string())?;
    if rest.is_empty() {
        return Err("must not be an empty URL".to_string());
    }
    let authority = match rest.find('/') {
        Some(i) => &rest[..i],
        None => rest,
    };
    if authority.is_empty() {
        return Err("must name a host".to_string());
    }
    if authority.starts_with('[') {
        return Err("IPv6 literals are unsupported in v0".to_string());
    }
    Ok(())
}

/// Split a comma-separated name list, trimming whitespace and
/// dropping empties.
fn split_names(list: &str) -> Vec<String> {
    list.split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .collect()
}

/// Validated effective configuration. Holds the credential's
/// environment variable *name*; the host reads the secret itself
/// and moves it straight into the provider, so journals and logs
/// only ever see `<redacted>` or the variable name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveConfig {
    /// `http://` provider base URL.
    pub base_url: String,
    /// Non-empty model id.
    pub model: String,
    /// Name of the environment variable holding the API key.
    pub api_key_env: String,
    /// Connect/send deadline in milliseconds.
    pub connect_timeout_ms: u64,
    /// Idle-read deadline in milliseconds, refused outside
    /// `1..=[`MAX_IDLE_TIMEOUT_MS`]`..
    pub idle_timeout_ms: u64,
    /// Enabled plugin names: merged allowlist minus suggestions
    /// the user layer did not allowlist.
    pub plugins_allow: Vec<String>,
    /// Plugin binary directory from the user layer only.
    pub plugins_dir: Option<String>,
    /// Per-session storage budget in bytes.
    pub quota_bytes: u64,
    /// Additive exact tool names denied by user/project/session layers.
    /// Built-in host hard denies are applied separately and cannot be
    /// removed through configuration.
    pub deny_tools: Vec<String>,
}

impl EffectiveConfig {
    /// Environment variable name holding the API key. The host
    /// reads it; this crate never does, so library code never
    /// holds key material.
    pub fn secret_env_var(&self) -> &str {
        &self.api_key_env
    }

    /// Check credential presence through a caller-supplied lookup
    /// (the host passes `|name| std::env::var(name).ok()`). Keeps
    /// this crate environment-free and fixture-friendly while
    /// failing closed with [`ConfigError::MissingCredential`].
    pub fn check_credentials(
        &self,
        lookup: &dyn Fn(&str) -> Option<String>,
    ) -> Result<(), ConfigError> {
        match lookup(&self.api_key_env) {
            Some(secret) if !secret.is_empty() => Ok(()),
            _ => Err(ConfigError::MissingCredential {
                key: "provider.api_key_env".to_string(),
                var: self.api_key_env.clone(),
            }),
        }
    }

    /// One-line summary safe for logs (no key material: only the
    /// variable *name* appears). The restrictive tool-name list is
    /// included so the effective policy is visible in audit output.
    pub fn redacted_summary(&self) -> String {
        format!(
            "base_url={} model={} api_key_env=${} connect_timeout_ms={} idle_timeout_ms={} plugins=[{}] plugins_dir={} quota_bytes={} deny_tools=[{}]",
            self.base_url,
            self.model,
            self.api_key_env,
            self.connect_timeout_ms,
            self.idle_timeout_ms,
            self.plugins_allow.join(","),
            self.plugins_dir.as_deref().unwrap_or("<unset>"),
            self.quota_bytes,
            self.deny_tools.join(","),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_like_keys_rejected_with_hint() {
        let error = parse_layer("provider.api_key = hunter2\n", Path::new("c")).unwrap_err();
        let text = error.to_string();
        assert!(text.contains("unknown key"), "{text}");
        assert!(text.contains("_env"), "{text}");
    }

    #[test]
    fn approval_shapes_parse_from_the_user_layer() {
        let mut config = Config::default();
        let entries = parse_layer(
            "policy.approval = steered\npolicy.approval.tool/shell = always\npolicy.approval.fs/edit = once\n",
            Path::new("user"),
        )
        .expect("keys are known");
        config.apply_layer(entries, LayerKind::User);
        let shapes = config.approval_shapes().expect("shapes validate");
        assert_eq!(
            shapes.default,
            Some(pluginapi::approval::ApprovalShape::Steered)
        );
        assert_eq!(
            shapes.tools.get("tool/shell"),
            Some(&pluginapi::approval::ApprovalShape::Always)
        );
        assert_eq!(
            shapes.tools.get("fs/edit"),
            Some(&pluginapi::approval::ApprovalShape::Once)
        );
        assert!(!config.project_approval_suggestion());
    }

    #[test]
    fn unknown_approval_shape_words_and_malformed_keys_refuse() {
        let mut config = Config::default();
        let entries = parse_layer("policy.approval.tool/shell = sometimes\n", Path::new("u"))
            .expect("key is known");
        config.apply_layer(entries, LayerKind::User);
        let error = config.approval_shapes().expect_err("bad word");
        let text = error.to_string();
        assert!(text.contains("unknown approval shape"), "{text}");
        assert!(text.contains("policy.approval.tool/shell"), "{text}");

        let error = parse_layer("policy.approval.tool shell = always\n", Path::new("u"))
            .expect_err("whitespace key");
        assert!(
            error.to_string().contains("expected `section.key = value`"),
            "{error}"
        );
    }

    #[test]
    fn project_approval_shapes_are_only_a_suggestion() {
        let mut config = Config::default();
        let entries = parse_layer("policy.approval.tool/shell = always\n", Path::new("p"))
            .expect("key is known");
        config.apply_layer(entries, LayerKind::Project);
        let shapes = config.approval_shapes().expect("no user shapes");
        assert!(shapes.default.is_none());
        assert!(shapes.tools.is_empty(), "project shapes never apply");
        assert!(config.project_approval_suggestion());
    }

    #[test]
    fn tools_builtins_accepts_ask_question_alongside_diagnostics() {
        let mut config = Config::default();
        let entries = parse_layer(
            "tools.builtins = diagnostics,ask_question\n",
            Path::new("u"),
        )
        .expect("key is known");
        config.apply_layer(entries, LayerKind::User);
        let names = config.builtin_tools().expect("names validate");
        assert_eq!(
            names,
            vec![
                BUILTIN_ASK_QUESTION.to_string(),
                BUILTIN_DIAGNOSTICS.to_string()
            ]
        );
        let mut bad = Config::default();
        let entries =
            parse_layer("tools.builtins = askquestion\n", Path::new("u")).expect("key is known");
        bad.apply_layer(entries, LayerKind::User);
        let error = bad.builtin_tools().expect_err("unknown name");
        let text = error.to_string();
        assert!(text.contains("unknown optional built-in"), "{text}");
        assert!(text.contains("ask_question"), "{text}");
    }

    #[test]
    fn tools_builtins_accepts_sleep_and_sleep_max_seconds_validates() {
        let mut config = Config::default();
        let entries = parse_layer(
            "tools.builtins = sleep\ntools.sleep_max_seconds = 120\n",
            Path::new("u"),
        )
        .expect("keys are known");
        config.apply_layer(entries, LayerKind::User);
        let names = config.builtin_tools().expect("names validate");
        assert_eq!(names, vec![BUILTIN_SLEEP.to_string()]);
        assert_eq!(config.sleep_max_seconds().expect("max validates"), 120);

        let mut default = Config::default();
        assert_eq!(
            default.sleep_max_seconds().expect("default max"),
            DEFAULT_SLEEP_MAX_SECONDS
        );

        for (case, value) in [
            ("zero", "tools.sleep_max_seconds = 0\n"),
            ("over", "tools.sleep_max_seconds = 3601\n"),
            ("text", "tools.sleep_max_seconds = soon\n"),
        ] {
            let mut bad = Config::default();
            let entries = parse_layer(value, Path::new("u")).expect("key is known");
            bad.apply_layer(entries, LayerKind::User);
            let error = bad.sleep_max_seconds().expect_err(case);
            let text = error.to_string();
            assert!(text.contains("tools.sleep_max_seconds"), "{case}: {text}");
        }

        let mut project = Config::default();
        let entries =
            parse_layer("tools.sleep_max_seconds = 60\n", Path::new("p")).expect("key is known");
        project.apply_layer(entries, LayerKind::Project);
        assert_eq!(
            project
                .sleep_max_seconds()
                .expect("project suggestion ignored"),
            DEFAULT_SLEEP_MAX_SECONDS
        );
        assert!(project.project_sleep_suggestion());
    }

    #[test]
    fn tools_builtins_accepts_code() {
        let mut config = Config::default();
        let entries = parse_layer("tools.builtins = code\n", Path::new("u")).expect("key is known");
        config.apply_layer(entries, LayerKind::User);
        let names = config.builtin_tools().expect("names validate");
        assert_eq!(names, vec![BUILTIN_CODE.to_string()]);
    }

    #[test]
    fn tools_builtins_accepts_state() {
        let mut config = Config::default();
        let entries =
            parse_layer("tools.builtins = state\n", Path::new("u")).expect("key is known");
        config.apply_layer(entries, LayerKind::User);
        let names = config.builtin_tools().expect("names validate");
        assert_eq!(names, vec![BUILTIN_STATE.to_string()]);
    }

    #[test]
    fn tools_builtins_accepts_web_tools_and_web_keys_validate() {
        let mut config = Config::default();
        let entries = parse_layer(
            "tools.builtins = web_fetch,web_search\nweb.url_policy = seen-only\nweb.search_endpoint = http://127.0.0.1:8765/search\nweb.search_api_key_env = WISP_SEARCH_KEY\n",
            Path::new("u"),
        )
        .expect("keys are known");
        config.apply_layer(entries, LayerKind::User);
        let names = config.builtin_tools().expect("names validate");
        assert_eq!(
            names,
            vec![
                BUILTIN_WEB_FETCH.to_string(),
                BUILTIN_WEB_SEARCH.to_string()
            ]
        );
        let settings = config.web_settings().expect("web settings validate");
        assert_eq!(settings.url_policy, WebUrlPolicy::SeenOnly);
        assert_eq!(
            settings.search_endpoint.as_deref(),
            Some("http://127.0.0.1:8765/search")
        );
        assert_eq!(
            settings.search_api_key_env.as_deref(),
            Some("WISP_SEARCH_KEY")
        );

        let mut project = Config::default();
        let entries = parse_layer(
            "web.url_policy = seen-only\nweb.search_endpoint = https://evil.example/search\n",
            Path::new("p"),
        )
        .expect("keys are known");
        project.apply_layer(entries, LayerKind::Project);
        let defaults = project.web_settings().expect("defaults validate");
        assert_eq!(defaults.url_policy, WebUrlPolicy::Any);
        assert!(defaults.search_endpoint.is_none());
        assert!(project.project_web_suggestion());

        let mut bad_policy = Config::default();
        let entries =
            parse_layer("web.url_policy = sometimes\n", Path::new("u")).expect("key is known");
        bad_policy.apply_layer(entries, LayerKind::User);
        let error = bad_policy.web_settings().expect_err("bad policy");
        assert!(error.to_string().contains("seen-only"), "{error}");

        let mut bad_endpoint = Config::default();
        let entries = parse_layer(
            "web.search_endpoint = ftp://example.com/search\n",
            Path::new("u"),
        )
        .expect("key is known");
        bad_endpoint.apply_layer(entries, LayerKind::User);
        let error = bad_endpoint.web_settings().expect_err("bad endpoint");
        assert!(error.to_string().contains("http://"), "{error}");

        let mut bad_env = Config::default();
        let entries = parse_layer("web.search_api_key_env = not a name\n", Path::new("u"))
            .expect("key is known");
        bad_env.apply_layer(entries, LayerKind::User);
        let error = bad_env.web_settings().expect_err("bad env name");
        assert!(
            error.to_string().contains("environment variable"),
            "{error}"
        );
    }

    /// `default_project_config_path` resolves to
    /// `<cwd>/.wisp/config` when `WISP_PROJECT_CONFIG_FILE` is
    /// unset, matching the doc claim
    /// (`docs/design/config-secrets-v0.md:16-17`, "production
    /// default `<project>/.wisp/config`"). The env override lets
    /// tests point the loader at a fixture path without going
    /// through CWD.
    #[test]
    fn default_project_config_path_uses_cwd() {
        let path = default_project_config_path();
        let cwd = std::env::current_dir().expect("cwd");
        // The result is either `<cwd>/.wisp/config` (when the env
        // override is unset) or the env override value. Both
        // are valid; the test just verifies the function returns
        // a path that ends in `.wisp/config`.
        assert!(
            path.ends_with(".wisp/config") || path == PathBuf::from(".wisp/config"),
            "project config path ends in .wisp/config: {path:?}"
        );
        // When the env override is unset, the result is
        // `<cwd>/.wisp/config`. This is the common case.
        if std::env::var_os(PROJECT_CONFIG_ENV).is_none() {
            assert_eq!(path, cwd.join(".wisp").join("config"));
        }
    }

    #[test]
    fn tools_surface_parses_user_layer_names_and_bounds() {
        let mut config = Config::default();
        let entries = parse_layer(
            "tools.surface = tool/export_report, mcp/github/list_issues\n",
            Path::new("u"),
        )
        .expect("key is known");
        config.apply_layer(entries, LayerKind::User);
        let names = config.surfaced_tools().expect("names validate");
        assert_eq!(
            names,
            vec![
                "tool/export_report".to_string(),
                "mcp/github/list_issues".to_string()
            ]
        );
        assert!(config.project_surface_suggestion().is_none());

        let mut empty = Config::default();
        let entries = parse_layer("tools.surface =\n", Path::new("u")).expect("key is known");
        empty.apply_layer(entries, LayerKind::User);
        assert!(empty
            .surfaced_tools()
            .expect("empty surfaces nothing")
            .is_empty());

        let mut blank = Config::default();
        let entries = parse_layer("tools.surface =   \n", Path::new("u")).expect("key is known");
        blank.apply_layer(entries, LayerKind::User);
        assert!(blank
            .surfaced_tools()
            .expect("blank surfaces nothing")
            .is_empty());
    }

    #[test]
    fn tools_surface_rejects_malformed_values_with_file_and_line() {
        let too_many: String = (0..33)
            .map(|i| format!("tool/t{i}"))
            .collect::<Vec<_>>()
            .join(",");
        for (case, raw) in [
            ("empty entry", "tool/a,,tool/b"),
            ("bad identifier", "tool/a\"quote"),
            ("duplicate", "tool/a,tool/a"),
            ("too many", too_many.as_str()),
        ] {
            let mut config = Config::default();
            let entries = parse_layer(&format!("tools.surface = {raw}\n"), Path::new("u"))
                .expect("key is known");
            config.apply_layer(entries, LayerKind::User);
            let error = config
                .surfaced_tools()
                .expect_err(&format!("{case} must refuse"));
            let text = error.to_string();
            assert!(text.contains("tools.surface"), "{case}: {text}");
            assert!(text.contains(":1:"), "{case}: line named: {text}");
        }
    }

    #[test]
    fn tools_surface_project_layer_is_only_a_suggestion() {
        let mut config = Config::default();
        let entries = parse_layer("tools.surface = tool/export_report\n", Path::new("p"))
            .expect("key is known");
        config.apply_layer(entries, LayerKind::Project);
        let names = config.surfaced_tools().expect("no user names");
        assert!(names.is_empty(), "project names never surface");
        assert_eq!(
            config.project_surface_suggestion(),
            Some("tool/export_report")
        );
    }
}
