//! OpenAPI connections (`docs/design/openapi-connections-v0.md`).
//!
//! Pure declaration/spec loading and tool mapping for project-declared
//! OpenAPI connections: strict JSON declarations, an OpenAPI 3.0.x/3.1.x
//! JSON subset with local `$ref` resolution, operation-to-tool naming
//! (`<connection>__<operation>`), Wisp approval descriptors, and
//! bounded response shaping. Network I/O (spec URL fetch and operation
//! calls) lives in the CLI host, which owns the std+rustls client and
//! the project trust gate.

use pluginapi::approval::{
    descriptor_is_valid, ParamField, ParamKind, ParamSchema, ToolDescriptor, MAX_DESCRIPTION_BYTES,
    MAX_SCHEMA_FIELDS,
};
use pluginapi::registry::{Contribution, ContributionKind};
use provider::{esc, parse_json_floats, JVal};
use std::collections::{BTreeMap, BTreeSet};
use std::net::{Ipv4Addr, Ipv6Addr};

/// Largest connection declaration file accepted (bytes).
pub const MAX_DECLARATION_BYTES: usize = 16 * 1024;
/// Largest OpenAPI spec accepted (bytes), file or fetched.
pub const MAX_SPEC_BYTES: usize = 2 * 1024 * 1024;
/// Largest number of operations one connection may expose.
pub const MAX_OPERATIONS: usize = 128;
/// Largest connection name (bytes).
pub const MAX_CONNECTION_NAME_BYTES: usize = 32;
/// Largest bare operation tool name (bytes).
pub const MAX_OPERATION_TOOL_BYTES: usize = 64;
/// Default per-call deadline (milliseconds).
pub const DEFAULT_TIMEOUT_MS: u64 = 15_000;
/// Smallest accepted per-call deadline.
pub const MIN_TIMEOUT_MS: u64 = 100;
/// Largest accepted per-call deadline.
pub const MAX_TIMEOUT_MS: u64 = 60_000;
/// Largest request body serialized for one call (bytes).
pub const MAX_REQUEST_BODY_BYTES: usize = 64 * 1024;
/// Largest accepted response body (bytes); larger bodies refuse the call.
pub const MAX_RESPONSE_BYTES: usize = 256 * 1024;
/// Largest shaped model-visible result (bytes).
pub const MAX_RESULT_BYTES: usize = 256 * 1024;
/// Largest non-2xx body head included in an error message (bytes).
pub const MAX_ERROR_BODY_BYTES: usize = 512;
/// Largest description kept on a tool descriptor (bytes).
pub const MAX_OPERATION_DESCRIPTION_BYTES: usize = MAX_DESCRIPTION_BYTES;
/// Largest static header table in a declaration.
pub const MAX_STATIC_HEADERS: usize = 16;
/// Largest static header value (bytes).
pub const MAX_HEADER_VALUE_BYTES: usize = 512;
/// Largest entry count in an `operations` filter.
pub const MAX_FILTER_ENTRIES: usize = 128;
/// Largest path template (bytes).
pub const MAX_PATH_TEMPLATE_BYTES: usize = 512;
/// Largest local `$ref` chain depth.
pub const MAX_REF_DEPTH: usize = 16;
/// Largest URL (bytes), shared with the SSRF URL allowlist.
pub const MAX_URL_BYTES: usize = 2048;
/// Largest `statusText` returned in a shaped 2xx result (bytes).
pub const MAX_STATUS_TEXT_BYTES: usize = 128;
/// Largest `response.pick` paths in one connection declaration.
pub const MAX_RESPONSE_PICK_PATHS: usize = 16;
/// Largest dot-separated segments in one `response.pick` path.
pub const MAX_RESPONSE_PICK_DEPTH: usize = 8;
/// Largest `response.pick` path (bytes).
pub const MAX_RESPONSE_PICK_PATH_BYTES: usize = 128;
/// Default OAuth2 client-credentials refresh skew (milliseconds).
pub const DEFAULT_OAUTH_EXPIRY_SKEW_MS: u64 = 30_000;
/// Largest accepted OAuth2 client-credentials refresh skew (milliseconds).
pub const MAX_OAUTH_EXPIRY_SKEW_MS: u64 = 300_000;
/// Default token lifetime when a token response omits `expires_in` (seconds).
pub const DEFAULT_OAUTH_TOKEN_TTL_SECONDS: f64 = 60.0;
/// Largest accepted token lifetime in seconds (seven days).
pub const MAX_OAUTH_TOKEN_TTL_SECONDS: f64 = 604_800.0;
/// Largest OAuth2 `scope` string (bytes).
pub const MAX_OAUTH_SCOPE_BYTES: usize = 256;
/// Largest accepted OAuth2 access token (bytes).
pub const MAX_ACCESS_TOKEN_BYTES: usize = 8192;
/// Largest accepted token-endpoint response body (bytes).
pub const MAX_TOKEN_RESPONSE_BYTES: usize = 64 * 1024;

/// Where the connection's OpenAPI document comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpecSource {
    /// Path relative to the connection declaration's directory.
    Path(String),
    /// Absolute `https://` (or loopback `http://`) URL fetched at load.
    Url(String),
}

/// Operation allow/block filter; exactly one side is used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OperationFilter {
    Allow(Vec<String>),
    Block(Vec<String>),
}

/// Env-named static header authentication: no secret value is stored in
/// config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvAuth {
    /// Environment variable read at call time.
    pub env: String,
    /// Header receiving the value (default `Authorization`).
    pub header: String,
    /// Prefix prepended to the value (default `Bearer `).
    pub prefix: String,
}

/// HTTP Basic authentication from two environment variables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BasicAuth {
    pub username_env: String,
    pub password_env: String,
    /// Header receiving the encoded value (default `Authorization`).
    pub header: String,
}

/// OAuth2 client-credentials authentication: client id/secret env names,
/// a token endpoint, and a cached access token refreshed before expiry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OAuth2ClientCredentialsAuth {
    pub token_url: String,
    pub client_id_env: String,
    pub client_secret_env: String,
    pub scope: Option<String>,
    /// Header receiving the access token (default `Authorization`).
    pub header: String,
    /// Prefix prepended to the token (default `Bearer `).
    pub prefix: String,
    /// Refresh this many milliseconds before the token's expiry.
    pub expiry_skew_ms: u64,
}

/// Per-connection credential shape; no secret value is ever stored in config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthConfig {
    Env(EnvAuth),
    Basic(BasicAuth),
    OAuth2ClientCredentials(OAuth2ClientCredentialsAuth),
}

impl AuthConfig {
    /// Header this credential is sent in.
    pub fn header(&self) -> &str {
        match self {
            AuthConfig::Env(auth) => &auth.header,
            AuthConfig::Basic(auth) => &auth.header,
            AuthConfig::OAuth2ClientCredentials(auth) => &auth.header,
        }
    }
}

/// Optional per-connection `response.pick` projection applied to the
/// parsed JSON body of a 2xx response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResponseMap {
    /// Dot-separated object key paths; missing paths are omitted.
    pub pick: Vec<String>,
}

/// One parsed `.wisp-chat/connections/<name>.json` declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionDeclaration {
    pub description: String,
    pub spec: SpecSource,
    pub base_url: Option<String>,
    pub auth: Option<AuthConfig>,
    pub headers: Vec<(String, String)>,
    pub timeout_ms: u64,
    pub operations: Option<OperationFilter>,
    pub response: Option<ResponseMap>,
}

/// Parameter location supported by v0 (`in: cookie` is refused).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParameterLocation {
    Path,
    Query,
    Header,
}

/// One operation parameter mapped to a top-level tool input field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperationParameter {
    pub name: String,
    pub location: ParameterLocation,
    pub required: bool,
    pub kind: ParamKind,
}

/// One OpenAPI operation exposed as a Wisp tool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenApiOperation {
    /// Raw `operationId` when the spec declared one.
    pub operation_id: Option<String>,
    /// Derived bare operation tool name (no connection prefix, no `__`).
    pub tool_name: String,
    /// Fully namespaced mapped tool name `<connection>__<tool>`.
    pub mapped_name: String,
    /// Uppercase HTTP method (`GET`, `POST`, `PUT`, `PATCH`, `DELETE`).
    pub method: String,
    /// Path template as declared in the spec (with `{name}` placeholders).
    pub path_template: String,
    /// Model-facing tool description.
    pub description: String,
    /// Declared parameters in deterministic order.
    pub parameters: Vec<OperationParameter>,
    /// `Some(required)` when the operation declares a JSON request body.
    pub body_required: Option<bool>,
    /// Approval descriptor built from the parameters and body.
    pub descriptor: ToolDescriptor,
}

/// One loaded connection: declaration metadata plus its operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenApiConnection {
    pub name: String,
    pub description: String,
    pub base_url: String,
    pub auth: Option<AuthConfig>,
    pub headers: Vec<(String, String)>,
    pub timeout_ms: u64,
    pub operations: Vec<OpenApiOperation>,
    pub response: Option<ResponseMap>,
}

fn conn_err(name: &str, reason: &str) -> String {
    format!("connection \"{name}\": {reason}")
}

/// Validates a connection name: lowercase `[a-z][a-z0-9_-]*`, 1..=32
/// bytes, no `__`, and never `eve`.
pub fn validate_connection_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > MAX_CONNECTION_NAME_BYTES {
        return Err("connection name must be 1..=32 bytes".to_string());
    }
    let bytes = name.as_bytes();
    if !bytes[0].is_ascii_lowercase() {
        return Err("connection name must start with a lowercase ASCII letter".to_string());
    }
    if !bytes.iter().all(|byte| {
        byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-')
    }) {
        return Err(
            "connection name allows only lowercase ASCII letters, digits, '_' and '-'".to_string(),
        );
    }
    if name.contains("__") {
        return Err("connection name must not contain \"__\"".to_string());
    }
    if name == "eve" {
        return Err("connection name \"eve\" is reserved for host catalog tools".to_string());
    }
    Ok(())
}

fn is_loopback_host(host: &str, v4: Option<Ipv4Addr>, v6: Option<Ipv6Addr>) -> bool {
    host == "localhost"
        || v4.is_some_and(|ip| ip.is_loopback())
        || v6.is_some_and(|ip| ip.is_loopback())
}

fn validate_hostname(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > 253 {
        return Err("host is empty or exceeds 253 bytes".to_string());
    }
    if name.starts_with('.') || name.ends_with('.') || name.contains("..") {
        return Err("host has an empty label".to_string());
    }
    for label in name.split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err("host has an invalid label".to_string());
        }
        let bytes = label.as_bytes();
        if bytes[0] == b'-' || bytes[bytes.len() - 1] == b'-' {
            return Err("host label starts or ends with a hyphen".to_string());
        }
        if !bytes
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-')
        {
            return Err("host has an invalid character".to_string());
        }
    }
    Ok(())
}

fn validate_endpoint_url(raw: &str, allow_query: bool) -> Result<(), String> {
    if raw.is_empty() {
        return Err("url is empty".to_string());
    }
    if raw.len() > MAX_URL_BYTES {
        return Err(format!("url exceeds {MAX_URL_BYTES} bytes"));
    }
    if !raw.is_ascii() {
        return Err("url must be ASCII".to_string());
    }
    if raw
        .bytes()
        .any(|byte| !(0x21..=0x7e).contains(&byte) || byte == b'\\' || byte == b'#')
    {
        return Err(
            "url contains whitespace, control characters, a backslash, or a fragment".to_string(),
        );
    }
    let (scheme, rest) = if let Some(rest) = raw.strip_prefix("https://") {
        ("https", rest)
    } else if let Some(rest) = raw.strip_prefix("http://") {
        ("http", rest)
    } else {
        return Err("url scheme must be lowercase `https://` or loopback `http://`".to_string());
    };
    if !allow_query && raw.contains('?') {
        return Err("url must not include a query string".to_string());
    }
    let end = rest.find(['/', '?']).unwrap_or(rest.len());
    let authority = &rest[..end];
    let remainder = &rest[end..];
    if authority.is_empty() {
        return Err("url has no host".to_string());
    }
    if authority.contains('@') {
        return Err("url must not carry userinfo".to_string());
    }
    let mut port_raw: Option<&str> = None;
    let mut literal_v4: Option<Ipv4Addr> = None;
    let mut literal_v6: Option<Ipv6Addr> = None;
    let host_lower: String;
    if let Some(after_bracket) = authority.strip_prefix('[') {
        let close = after_bracket
            .find(']')
            .ok_or_else(|| "url has an unterminated IPv6 literal".to_string())?;
        let inner = &after_bracket[..close];
        let tail = &after_bracket[close + 1..];
        if !tail.is_empty() {
            let port = tail
                .strip_prefix(':')
                .ok_or_else(|| "url has an invalid IPv6 authority".to_string())?;
            port_raw = Some(port);
        }
        if inner.contains('%') {
            return Err("url IPv6 literal must not carry a zone identifier".to_string());
        }
        let addr: Ipv6Addr = inner
            .parse()
            .map_err(|_| "url has an invalid IPv6 literal".to_string())?;
        literal_v6 = Some(addr);
        host_lower = addr.to_string();
    } else {
        if authority.matches(':').count() > 1 {
            return Err("url has an unbracketed IPv6 literal".to_string());
        }
        let (name, port) = match authority.rsplit_once(':') {
            Some((name, port)) => (name, Some(port)),
            None => (authority, None),
        };
        port_raw = port;
        if name.is_empty() {
            return Err("url has no host".to_string());
        }
        let lowered = name.to_ascii_lowercase();
        if let Ok(addr) = lowered.parse::<Ipv4Addr>() {
            literal_v4 = Some(addr);
            host_lower = addr.to_string();
        } else {
            validate_hostname(&lowered)?;
            host_lower = lowered;
        }
    }
    if let Some(text) = port_raw {
        if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(format!("url has an invalid port {text:?}"));
        }
        let port: u16 = text
            .parse()
            .map_err(|_| "url has an invalid port".to_string())?;
        if port == 0 {
            return Err("url port must be 1..=65535".to_string());
        }
    }
    if !remainder.is_empty() && !remainder.starts_with('/') && !remainder.starts_with('?') {
        return Err("url has an invalid path".to_string());
    }
    if scheme == "http" && !is_loopback_host(&host_lower, literal_v4, literal_v6) {
        return Err(
            "http:// is allowed only for loopback hosts (localhost, 127.0.0.0/8, ::1); use https://"
                .to_string(),
        );
    }
    Ok(())
}

/// Validates a connection `base_url`: `https://` or loopback `http://`,
/// no query string, no userinfo/fragment/control bytes.
pub fn validate_base_url(raw: &str) -> Result<(), String> {
    validate_endpoint_url(raw, false)
}

/// Validates a `spec_url`: `https://` or loopback `http://` (a query is
/// allowed), no userinfo/fragment/control bytes.
pub fn validate_spec_url(raw: &str) -> Result<(), String> {
    validate_endpoint_url(raw, true)
}

fn valid_field_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|byte| (0x20..=0x7e).contains(&byte) && byte != b'"' && byte != b'\\')
}

fn valid_header_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(
                    byte,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                )
        })
}

fn valid_header_value(value: &str, max_bytes: usize) -> bool {
    value.len() <= max_bytes
        && value
            .bytes()
            .all(|byte| byte == b'\t' || (0x20..=0x7e).contains(&byte))
}

fn header_reserved_lower(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "host"
            | "content-type"
            | "content-length"
            | "connection"
            | "transfer-encoding"
            | "accept"
            | "user-agent"
            | "authorization"
            | "cookie"
            | "proxy-authorization"
    )
}

fn auth_header_forbidden(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "host"
            | "content-type"
            | "content-length"
            | "connection"
            | "transfer-encoding"
            | "cookie"
            | "proxy-authorization"
    )
}

fn static_header_forbidden(name: &str) -> bool {
    if header_reserved_lower(name) {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    ["token", "secret", "api-key", "apikey", "password"]
        .iter()
        .any(|needle| lower.contains(needle))
}

fn valid_env_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if name.len() > 64 || !(first.is_ascii_alphabetic() || first == b'_') {
        return false;
    }
    bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn as_object<'a>(value: &'a JVal, context: &str) -> Result<&'a [(String, JVal)], String> {
    match value {
        JVal::Obj(pairs) => Ok(pairs),
        _ => Err(format!("{context} must be an object")),
    }
}

fn field<'a>(pairs: &'a [(String, JVal)], key: &str) -> Option<&'a JVal> {
    pairs
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value)
}

fn check_strict_fields(
    pairs: &[(String, JVal)],
    allowed: &[&str],
    context: &str,
) -> Result<(), String> {
    let mut seen = BTreeSet::new();
    for (key, _) in pairs {
        if !seen.insert(key.as_str()) {
            return Err(format!("{context}: duplicate field {key:?}"));
        }
        if !allowed.contains(&key.as_str()) {
            return Err(format!("{context}: unknown field {key:?}"));
        }
    }
    Ok(())
}

fn required_string(pairs: &[(String, JVal)], key: &str, context: &str) -> Result<String, String> {
    match field(pairs, key) {
        Some(JVal::Str(value)) => Ok(value.clone()),
        Some(_) => Err(format!("{context}: field {key:?} must be a string")),
        None => Err(format!("{context}: missing required field {key:?}")),
    }
}

fn optional_string(
    pairs: &[(String, JVal)],
    key: &str,
    context: &str,
) -> Result<Option<String>, String> {
    match field(pairs, key) {
        None => Ok(None),
        Some(JVal::Str(value)) => Ok(Some(value.clone())),
        Some(_) => Err(format!("{context}: field {key:?} must be a string")),
    }
}

fn auth_header_field(
    name: &str,
    pairs: &[(String, JVal)],
    default_header: &str,
) -> Result<String, String> {
    let header = optional_string(pairs, "header", "auth")
        .map_err(|reason| conn_err(name, &reason))?
        .unwrap_or_else(|| default_header.to_string());
    if !valid_header_name(&header) {
        return Err(conn_err(name, "auth.header is not a valid header name"));
    }
    if auth_header_forbidden(&header) {
        return Err(conn_err(
            name,
            &format!("auth.header {header:?} is transport-owned or reserved"),
        ));
    }
    Ok(header)
}

fn auth_prefix_field(
    name: &str,
    pairs: &[(String, JVal)],
    default_prefix: &str,
) -> Result<String, String> {
    let prefix = optional_string(pairs, "prefix", "auth")
        .map_err(|reason| conn_err(name, &reason))?
        .unwrap_or_else(|| default_prefix.to_string());
    if !valid_header_value(&prefix, 128) {
        return Err(conn_err(
            name,
            "auth.prefix must be header-safe ASCII of at most 128 bytes",
        ));
    }
    Ok(prefix)
}

fn auth_env_field(name: &str, pairs: &[(String, JVal)], key: &str) -> Result<String, String> {
    let env = required_string(pairs, key, "auth").map_err(|reason| conn_err(name, &reason))?;
    if !valid_env_name(&env) {
        return Err(conn_err(
            name,
            &format!(
                "auth.{key} must be an environment variable name ([A-Za-z_][A-Za-z0-9_]*, 1..=64 bytes)"
            ),
        ));
    }
    Ok(env)
}

fn parse_auth(name: &str, value: &JVal) -> Result<AuthConfig, String> {
    let auth_pairs = as_object(value, "auth").map_err(|reason| conn_err(name, &reason))?;
    let kind = match field(auth_pairs, "type") {
        None => "env",
        Some(JVal::Str(kind)) => kind.as_str(),
        Some(_) => {
            return Err(conn_err(
                name,
                "auth.type must be a string (env, basic, or oauth2_client_credentials)",
            ))
        }
    };
    match kind {
        "env" => {
            check_strict_fields(auth_pairs, &["type", "env", "header", "prefix"], "auth")
                .map_err(|reason| conn_err(name, &reason))?;
            let env = auth_env_field(name, auth_pairs, "env")?;
            let header = auth_header_field(name, auth_pairs, "Authorization")?;
            let prefix = auth_prefix_field(name, auth_pairs, "Bearer ")?;
            Ok(AuthConfig::Env(EnvAuth {
                env,
                header,
                prefix,
            }))
        }
        "basic" => {
            check_strict_fields(
                auth_pairs,
                &["type", "username_env", "password_env", "header"],
                "auth",
            )
            .map_err(|reason| conn_err(name, &reason))?;
            let username_env = auth_env_field(name, auth_pairs, "username_env")?;
            let password_env = auth_env_field(name, auth_pairs, "password_env")?;
            let header = auth_header_field(name, auth_pairs, "Authorization")?;
            Ok(AuthConfig::Basic(BasicAuth {
                username_env,
                password_env,
                header,
            }))
        }
        "oauth2_client_credentials" => {
            check_strict_fields(
                auth_pairs,
                &[
                    "type",
                    "token_url",
                    "client_id_env",
                    "client_secret_env",
                    "scope",
                    "header",
                    "prefix",
                    "expiry_skew_ms",
                ],
                "auth",
            )
            .map_err(|reason| conn_err(name, &reason))?;
            let token_url = required_string(auth_pairs, "token_url", "auth")
                .map_err(|reason| conn_err(name, &reason))?;
            validate_base_url(&token_url)
                .map_err(|reason| conn_err(name, &format!("auth.token_url: {reason}")))?;
            let client_id_env = auth_env_field(name, auth_pairs, "client_id_env")?;
            let client_secret_env = auth_env_field(name, auth_pairs, "client_secret_env")?;
            let scope = optional_string(auth_pairs, "scope", "auth")
                .map_err(|reason| conn_err(name, &reason))?;
            if let Some(scope) = &scope {
                if scope.is_empty()
                    || scope.len() > MAX_OAUTH_SCOPE_BYTES
                    || !scope.bytes().all(|byte| (0x20..=0x7e).contains(&byte))
                {
                    return Err(conn_err(
                        name,
                        &format!(
                            "auth.scope must be 1..={MAX_OAUTH_SCOPE_BYTES} printable ASCII bytes"
                        ),
                    ));
                }
            }
            let header = auth_header_field(name, auth_pairs, "Authorization")?;
            let prefix = auth_prefix_field(name, auth_pairs, "Bearer ")?;
            let expiry_skew_ms = match field(auth_pairs, "expiry_skew_ms") {
                None => DEFAULT_OAUTH_EXPIRY_SKEW_MS,
                Some(JVal::Int(raw))
                    if *raw >= 0 && *raw <= MAX_OAUTH_EXPIRY_SKEW_MS as i64 =>
                {
                    *raw as u64
                }
                Some(_) => {
                    return Err(conn_err(
                        name,
                        &format!(
                            "auth.expiry_skew_ms must be an integer between 0 and {MAX_OAUTH_EXPIRY_SKEW_MS}"
                        ),
                    ))
                }
            };
            Ok(AuthConfig::OAuth2ClientCredentials(
                OAuth2ClientCredentialsAuth {
                    token_url,
                    client_id_env,
                    client_secret_env,
                    scope,
                    header,
                    prefix,
                    expiry_skew_ms,
                },
            ))
        }
        other => Err(conn_err(
            name,
            &format!(
                "auth.type {other:?} is not supported (use env, basic, or oauth2_client_credentials)"
            ),
        )),
    }
}

fn parse_response_map(name: &str, value: &JVal) -> Result<ResponseMap, String> {
    let pairs = as_object(value, "response").map_err(|reason| conn_err(name, &reason))?;
    check_strict_fields(pairs, &["pick"], "response").map_err(|reason| conn_err(name, &reason))?;
    let pick_value = field(pairs, "pick")
        .ok_or_else(|| conn_err(name, "response: missing required field \"pick\""))?;
    let JVal::Arr(items) = pick_value else {
        return Err(conn_err(
            name,
            "response.pick must be an array of field paths",
        ));
    };
    if items.is_empty() || items.len() > MAX_RESPONSE_PICK_PATHS {
        return Err(conn_err(
            name,
            &format!("response.pick must hold 1..={MAX_RESPONSE_PICK_PATHS} paths"),
        ));
    }
    let mut paths = Vec::with_capacity(items.len());
    let mut seen = BTreeSet::new();
    for item in items {
        let JVal::Str(path) = item else {
            return Err(conn_err(name, "response.pick entries must be strings"));
        };
        if path.is_empty()
            || path.len() > MAX_RESPONSE_PICK_PATH_BYTES
            || !path
                .bytes()
                .all(|byte| (0x21..=0x7e).contains(&byte) && byte != b'"' && byte != b'\\')
        {
            return Err(conn_err(
                name,
                &format!(
                    "response.pick entries must be 1..={MAX_RESPONSE_PICK_PATH_BYTES} visible ASCII bytes"
                ),
            ));
        }
        let segments: Vec<&str> = path.split('.').collect();
        if segments.len() > MAX_RESPONSE_PICK_DEPTH
            || segments.iter().any(|segment| segment.is_empty())
        {
            return Err(conn_err(
                name,
                &format!(
                    "response.pick entry {path:?} must have 1..={MAX_RESPONSE_PICK_DEPTH} non-empty dot-separated segments"
                ),
            ));
        }
        if !seen.insert(path.clone()) {
            return Err(conn_err(
                name,
                &format!("duplicate response.pick entry {path:?}"),
            ));
        }
        paths.push(path.clone());
    }
    Ok(ResponseMap { pick: paths })
}

/// Parses and validates one connection declaration file's text. The
/// connection name is the file stem; errors name the connection and
/// the problem and never contain a secret value.
pub fn parse_declaration(name: &str, text: &str) -> Result<ConnectionDeclaration, String> {
    validate_connection_name(name).map_err(|reason| conn_err(name, &reason))?;
    if text.len() > MAX_DECLARATION_BYTES {
        return Err(conn_err(
            name,
            &format!("declaration exceeds {MAX_DECLARATION_BYTES} bytes"),
        ));
    }
    let value = parse_json_floats(text.as_bytes())
        .map_err(|error| conn_err(name, &format!("declaration is not valid JSON: {error}")))?;
    let JVal::Obj(pairs) = &value else {
        return Err(conn_err(name, "declaration must be a JSON object"));
    };
    check_strict_fields(
        pairs,
        &[
            "description",
            "spec_path",
            "spec_url",
            "base_url",
            "auth",
            "headers",
            "timeout_ms",
            "operations",
            "response",
        ],
        "declaration",
    )
    .map_err(|reason| conn_err(name, &reason))?;

    let description = required_string(pairs, "description", "declaration")
        .map_err(|reason| conn_err(name, &reason))?;
    let description = description.trim().to_string();
    if description.is_empty() {
        return Err(conn_err(name, "description must not be empty"));
    }
    if description.len() > MAX_DESCRIPTION_BYTES {
        return Err(conn_err(
            name,
            &format!("description exceeds {MAX_DESCRIPTION_BYTES} bytes"),
        ));
    }
    if description.chars().any(char::is_control) {
        return Err(conn_err(
            name,
            "description must not contain control characters",
        ));
    }

    let spec_path = optional_string(pairs, "spec_path", "declaration")
        .map_err(|reason| conn_err(name, &reason))?;
    let spec_url = optional_string(pairs, "spec_url", "declaration")
        .map_err(|reason| conn_err(name, &reason))?;
    let spec = match (spec_path, spec_url) {
        (Some(_), Some(_)) => {
            return Err(conn_err(
                name,
                "declaration must name exactly one of spec_path or spec_url, not both",
            ))
        }
        (None, None) => {
            return Err(conn_err(
                name,
                "declaration must name exactly one of spec_path or spec_url",
            ))
        }
        (Some(path), None) => {
            if path.is_empty()
                || path.len() > 512
                || path.starts_with('/')
                || path.contains('\\')
                || path.chars().any(char::is_control)
            {
                return Err(conn_err(
                    name,
                    "spec_path must be a relative path of 1..=512 visible bytes without backslashes",
                ));
            }
            SpecSource::Path(path)
        }
        (None, Some(url)) => {
            validate_spec_url(&url)
                .map_err(|reason| conn_err(name, &format!("spec_url: {reason}")))?;
            SpecSource::Url(url)
        }
    };

    let base_url = optional_string(pairs, "base_url", "declaration")
        .map_err(|reason| conn_err(name, &reason))?;
    if let Some(url) = &base_url {
        validate_base_url(url).map_err(|reason| conn_err(name, &format!("base_url: {reason}")))?;
    }

    let auth = match field(pairs, "auth") {
        None => None,
        Some(value) => Some(parse_auth(name, value)?),
    };

    let mut headers = Vec::new();
    if let Some(value) = field(pairs, "headers") {
        let header_pairs = as_object(value, "headers").map_err(|reason| conn_err(name, &reason))?;
        if header_pairs.len() > MAX_STATIC_HEADERS {
            return Err(conn_err(
                name,
                &format!("headers exceeds {MAX_STATIC_HEADERS} entries"),
            ));
        }
        let mut seen_names: BTreeSet<String> = BTreeSet::new();
        for (header_name, header_value) in header_pairs {
            if !valid_header_name(header_name) {
                return Err(conn_err(
                    name,
                    &format!("header {header_name:?} is not a valid header name"),
                ));
            }
            let lower = header_name.to_ascii_lowercase();
            if !seen_names.insert(lower) {
                return Err(conn_err(name, &format!("duplicate header {header_name:?}")));
            }
            if static_header_forbidden(header_name) {
                return Err(conn_err(
                    name,
                    &format!("header {header_name:?} is transport-owned or reserved; credentials must use auth"),
                ));
            }
            if let Some(auth) = &auth {
                if auth.header().eq_ignore_ascii_case(header_name) {
                    return Err(conn_err(
                        name,
                        &format!("static header {header_name:?} conflicts with the auth header"),
                    ));
                }
            }
            let JVal::Str(header_text) = header_value else {
                return Err(conn_err(
                    name,
                    &format!("header {header_name:?} value must be a string"),
                ));
            };
            if header_text.is_empty() || !valid_header_value(header_text, MAX_HEADER_VALUE_BYTES) {
                return Err(conn_err(
                    name,
                    &format!(
                        "header {header_name:?} value must be non-empty header-safe ASCII of at most {MAX_HEADER_VALUE_BYTES} bytes"
                    ),
                ));
            }
            headers.push((header_name.clone(), header_text.clone()));
        }
    }

    let timeout_ms = match field(pairs, "timeout_ms") {
        None => DEFAULT_TIMEOUT_MS,
        Some(JVal::Int(raw)) if *raw >= MIN_TIMEOUT_MS as i64 && *raw <= MAX_TIMEOUT_MS as i64 => {
            *raw as u64
        }
        Some(_) => {
            return Err(conn_err(
                name,
                &format!(
                    "timeout_ms must be an integer between {MIN_TIMEOUT_MS} and {MAX_TIMEOUT_MS}"
                ),
            ))
        }
    };

    let operations = match field(pairs, "operations") {
        None => None,
        Some(value) => {
            let op_pairs =
                as_object(value, "operations").map_err(|reason| conn_err(name, &reason))?;
            check_strict_fields(op_pairs, &["allow", "block"], "operations")
                .map_err(|reason| conn_err(name, &reason))?;
            let allow = field(op_pairs, "allow");
            let block = field(op_pairs, "block");
            let selected = match (allow, block) {
                (Some(_), Some(_)) => {
                    return Err(conn_err(
                        name,
                        "operations must name exactly one of allow or block, not both",
                    ))
                }
                (None, None) => {
                    return Err(conn_err(
                        name,
                        "operations must name exactly one of allow or block",
                    ))
                }
                (Some(list), None) => (true, list),
                (None, Some(list)) => (false, list),
            };
            let (is_allow, list) = selected;
            let JVal::Arr(items) = list else {
                return Err(conn_err(
                    name,
                    "operations.allow/block must be an array of operation names",
                ));
            };
            if items.is_empty() || items.len() > MAX_FILTER_ENTRIES {
                return Err(conn_err(
                    name,
                    &format!("operations filter must hold 1..={MAX_FILTER_ENTRIES} entries"),
                ));
            }
            let mut entries = Vec::new();
            let mut seen = BTreeSet::new();
            for item in items {
                let JVal::Str(entry) = item else {
                    return Err(conn_err(name, "operations filter entries must be strings"));
                };
                if entry.is_empty() || entry.len() > 256 || entry.chars().any(char::is_control) {
                    return Err(conn_err(
                        name,
                        "operations filter entries must be 1..=256 bytes without control characters",
                    ));
                }
                if !seen.insert(entry.clone()) {
                    return Err(conn_err(
                        name,
                        &format!("duplicate operations filter entry {entry:?}"),
                    ));
                }
                entries.push(entry.clone());
            }
            Some(if is_allow {
                OperationFilter::Allow(entries)
            } else {
                OperationFilter::Block(entries)
            })
        }
    };

    let response = match field(pairs, "response") {
        None => None,
        Some(value) => Some(parse_response_map(name, value)?),
    };

    Ok(ConnectionDeclaration {
        description,
        spec,
        base_url,
        auth,
        headers,
        timeout_ms,
        operations,
        response,
    })
}

/// Parses OpenAPI spec text: bounded UTF-8 JSON object with a clear
/// refusal for YAML specs (which v0 does not support).
pub fn parse_spec_text(name: &str, bytes: &[u8]) -> Result<JVal, String> {
    validate_connection_name(name).map_err(|reason| conn_err(name, &reason))?;
    if bytes.len() > MAX_SPEC_BYTES {
        return Err(conn_err(
            name,
            &format!("spec exceeds {MAX_SPEC_BYTES} bytes"),
        ));
    }
    let text = std::str::from_utf8(bytes).map_err(|_| conn_err(name, "spec is not UTF-8"))?;
    let trimmed = text.trim_start();
    if trimmed.is_empty() {
        return Err(conn_err(name, "spec is empty"));
    }
    if !trimmed.starts_with('{') {
        if trimmed.contains("openapi:")
            || trimmed.contains("swagger:")
            || trimmed.starts_with("---")
        {
            return Err(conn_err(
                name,
                "spec is not JSON: YAML OpenAPI documents are not supported (only JSON OpenAPI 3.0.x/3.1.x is shipped)",
            ));
        }
        return Err(conn_err(name, "spec root must be a JSON object"));
    }
    let value = parse_json_floats(text.as_bytes())
        .map_err(|error| conn_err(name, &format!("spec is not valid JSON: {error}")))?;
    if !matches!(value, JVal::Obj(_)) {
        return Err(conn_err(name, "spec root must be a JSON object"));
    }
    Ok(value)
}

fn resolve_ref<'a>(
    root: &'a JVal,
    node: &'a JVal,
    what: &str,
    depth: usize,
) -> Result<&'a JVal, String> {
    if depth > MAX_REF_DEPTH {
        return Err(format!("$ref chain exceeds depth {MAX_REF_DEPTH}"));
    }
    let Some(reference) = node.get("$ref").and_then(JVal::as_str) else {
        return Ok(node);
    };
    if !reference.starts_with("#/") {
        return Err(format!(
            "external or non-local $ref {reference:?} is not supported"
        ));
    }
    let target = lookup_pointer(root, reference)
        .ok_or_else(|| format!("unresolved $ref {reference:?} in {what}"))?;
    if target.get("$ref").is_some() {
        let seen_self = target.get("$ref").and_then(JVal::as_str) == Some(reference);
        if seen_self {
            return Err(format!("$ref cycle at {reference:?}"));
        }
    }
    resolve_ref(root, target, what, depth + 1)
}

fn lookup_pointer<'a>(root: &'a JVal, reference: &str) -> Option<&'a JVal> {
    let path = reference.strip_prefix("#/")?;
    let mut current = root;
    for raw in path.split('/') {
        let token = raw.replace("~1", "/").replace("~0", "~");
        match current {
            JVal::Obj(pairs) => {
                current = pairs
                    .iter()
                    .rev()
                    .find(|(key, _)| key == &token)
                    .map(|(_, value)| value)?;
            }
            JVal::Arr(items) => {
                let index: usize = token.parse().ok()?;
                current = items.get(index)?;
            }
            _ => return None,
        }
    }
    Some(current)
}

fn parse_path_template(template: &str) -> Result<Vec<String>, String> {
    if template.is_empty() || !template.starts_with('/') {
        return Err("path must start with `/`".to_string());
    }
    if template.len() > MAX_PATH_TEMPLATE_BYTES {
        return Err(format!("path exceeds {MAX_PATH_TEMPLATE_BYTES} bytes"));
    }
    if template
        .bytes()
        .any(|byte| !(0x21..=0x7e).contains(&byte) || matches!(byte, b'?' | b'#' | b'\\'))
    {
        return Err("path contains whitespace, control characters, `?`, `#`, or `\\`".to_string());
    }
    let bytes = template.as_bytes();
    let mut placeholders = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'{' => {
                let close = bytes[index + 1..]
                    .iter()
                    .position(|byte| *byte == b'}')
                    .map(|offset| index + 1 + offset)
                    .ok_or_else(|| "unterminated path placeholder".to_string())?;
                let name = &template[index + 1..close];
                if name.is_empty() {
                    return Err("empty path placeholder".to_string());
                }
                if name.contains('{') {
                    return Err("nested path placeholder".to_string());
                }
                if !name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
                {
                    return Err(format!(
                        "path placeholder \"{{{name}}}\" has unsupported characters"
                    ));
                }
                if !placeholders.iter().any(|existing| existing == name) {
                    placeholders.push(name.to_string());
                }
                index = close + 1;
            }
            b'}' => return Err("unmatched `}` in path".to_string()),
            _ => index += 1,
        }
    }
    Ok(placeholders)
}

fn truncate_bytes(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut cut = max;
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    text[..cut].to_string()
}

fn normalize_description(raw: &str) -> String {
    let mut out = String::new();
    let mut pending_space = false;
    for ch in raw.chars() {
        if ch.is_control() || ch.is_whitespace() {
            if !out.is_empty() {
                pending_space = true;
            }
        } else {
            if pending_space {
                out.push(' ');
                pending_space = false;
            }
            out.push(ch);
        }
    }
    truncate_bytes(out.trim(), MAX_OPERATION_DESCRIPTION_BYTES)
}

fn sanitize_tool_name(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_sep = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' {
            out.push(ch);
            prev_sep = false;
        } else if !prev_sep {
            out.push('_');
            prev_sep = true;
        }
    }
    let trimmed = out.trim_matches(|ch| ch == '_' || ch == '-').to_string();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut name = if trimmed.as_bytes()[0].is_ascii_alphanumeric() {
        trimmed
    } else {
        format!("op_{trimmed}")
    };
    if name.len() > MAX_OPERATION_TOOL_BYTES {
        name.truncate(MAX_OPERATION_TOOL_BYTES);
        name = name.trim_matches(|ch| ch == '_' || ch == '-').to_string();
    }
    name
}

fn derive_tool_name(method_lower: &str, path: &str) -> String {
    let raw_path = path.trim_matches('/');
    let mut segment = String::new();
    let mut prev_sep = true;
    for ch in raw_path.chars() {
        if ch.is_ascii_alphanumeric() {
            segment.push(ch);
            prev_sep = false;
        } else if !prev_sep {
            segment.push('_');
            prev_sep = true;
        }
    }
    let segment = segment.trim_matches('_');
    let raw = if segment.is_empty() {
        method_lower.to_string()
    } else {
        format!("{method_lower}_{segment}")
    };
    let sanitized = sanitize_tool_name(&raw);
    if sanitized.is_empty() {
        format!("{method_lower}_operation")
    } else {
        sanitized
    }
}

fn map_schema_type(type_name: &str, context: &str) -> Result<ParamKind, String> {
    match type_name {
        "string" => Ok(ParamKind::String),
        "integer" => Ok(ParamKind::Integer),
        "number" => Ok(ParamKind::Number),
        "boolean" => Ok(ParamKind::Boolean),
        "array" | "object" | "null" => Ok(ParamKind::Json),
        other => Err(format!("{context}: unsupported schema type {other:?}")),
    }
}

fn schema_kind(root: &JVal, schema: Option<&JVal>, context: &str) -> Result<ParamKind, String> {
    let Some(schema) = schema else {
        return Ok(ParamKind::String);
    };
    let resolved = resolve_ref(root, schema, context, 0)?;
    let JVal::Obj(pairs) = resolved else {
        return Ok(ParamKind::Json);
    };
    match field(pairs, "type") {
        None => {
            let structured = pairs.iter().any(|(key, _)| {
                matches!(
                    key.as_str(),
                    "properties" | "items" | "oneOf" | "anyOf" | "allOf" | "additionalProperties"
                )
            });
            Ok(if structured {
                ParamKind::Json
            } else {
                ParamKind::String
            })
        }
        Some(JVal::Str(type_name)) => map_schema_type(type_name, context),
        Some(JVal::Arr(items)) => {
            for item in items {
                if let JVal::Str(type_name) = item {
                    if type_name != "null" {
                        return map_schema_type(type_name, context);
                    }
                }
            }
            Ok(ParamKind::Json)
        }
        Some(_) => Err(format!(
            "{context}: schema type must be a string or array of strings"
        )),
    }
}

fn parse_parameter(root: &JVal, node: &JVal, context: &str) -> Result<OperationParameter, String> {
    let resolved = resolve_ref(root, node, context, 0)?;
    let pairs = as_object(resolved, context)?;
    let name = required_string(pairs, "name", context)?;
    if !valid_field_name(&name) {
        return Err(format!(
            "{context}: parameter name must be 1..=128 printable ASCII bytes without quotes or backslashes"
        ));
    }
    let location_raw = required_string(pairs, "in", context)?;
    let location = match location_raw.as_str() {
        "path" => ParameterLocation::Path,
        "query" => ParameterLocation::Query,
        "header" => ParameterLocation::Header,
        "cookie" => {
            return Err(format!(
                "{context}: parameter {name:?}: in: cookie is not supported"
            ))
        }
        other => {
            return Err(format!(
                "{context}: parameter {name:?}: unsupported location {other:?}"
            ))
        }
    };
    let required = match field(pairs, "required") {
        None => false,
        Some(JVal::Bool(flag)) => *flag,
        Some(_) => {
            return Err(format!(
                "{context}: parameter {name:?} required must be a boolean"
            ))
        }
    };
    if location == ParameterLocation::Path && !required {
        return Err(format!(
            "{context}: path parameter {name:?} must be required: true"
        ));
    }
    if location == ParameterLocation::Header {
        if !valid_header_name(&name) {
            return Err(format!(
                "{context}: header parameter {name:?} is not a valid header name"
            ));
        }
        if header_reserved_lower(&name) {
            return Err(format!(
                "{context}: header parameter {name:?} is transport-owned or reserved"
            ));
        }
    }
    let kind = schema_kind(
        root,
        field(pairs, "schema"),
        &format!("{context}: parameter {name:?}"),
    )?;
    Ok(OperationParameter {
        name,
        location,
        required,
        kind,
    })
}

fn parse_parameters(
    root: &JVal,
    value: &JVal,
    context: &str,
) -> Result<Vec<OperationParameter>, String> {
    let JVal::Arr(items) = value else {
        return Err(format!("{context}: parameters must be an array"));
    };
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for (index, item) in items.iter().enumerate() {
        let param_context = format!("{context} parameter[{index}]");
        let parameter = parse_parameter(root, item, &param_context)?;
        let location_word = match parameter.location {
            ParameterLocation::Path => "path",
            ParameterLocation::Query => "query",
            ParameterLocation::Header => "header",
        };
        if !seen.insert((parameter.name.clone(), location_word)) {
            return Err(format!(
                "{context}: duplicate {location_word} parameter {:?}",
                parameter.name
            ));
        }
        out.push(parameter);
    }
    Ok(out)
}

fn parse_request_body(root: &JVal, node: &JVal, context: &str) -> Result<bool, String> {
    let resolved = resolve_ref(root, node, context, 0)?;
    let pairs = as_object(resolved, &format!("{context} requestBody"))?;
    let required = match field(pairs, "required") {
        None => false,
        Some(JVal::Bool(flag)) => *flag,
        Some(_) => return Err(format!("{context}: requestBody required must be a boolean")),
    };
    let content_node =
        field(pairs, "content").ok_or_else(|| format!("{context}: requestBody has no content"))?;
    let content = as_object(
        resolve_ref(
            root,
            content_node,
            &format!("{context} requestBody content"),
            0,
        )?,
        &format!("{context} requestBody content"),
    )?;
    let mut media_types = Vec::new();
    let mut has_json = false;
    for (media, _) in content {
        media_types.push(media.clone());
        let base = media
            .split(';')
            .next()
            .unwrap_or(media)
            .trim()
            .to_ascii_lowercase();
        if base == "application/json" || base.ends_with("+json") {
            has_json = true;
        }
    }
    if !has_json {
        let list = if media_types.is_empty() {
            "(none)".to_string()
        } else {
            media_types.join(", ")
        };
        return Err(format!(
            "{context}: request body has no JSON media type (found {list}); only application/json is supported"
        ));
    }
    Ok(required)
}

fn build_operation(
    spec: &JVal,
    connection_name: &str,
    raw_path: &str,
    placeholders: &[String],
    method_lower: &str,
    path_parameters: &[OperationParameter],
    op_node: &JVal,
) -> Result<OpenApiOperation, String> {
    let method = method_lower.to_ascii_uppercase();
    let context = format!("operation {method} {raw_path}");
    let resolved = resolve_ref(spec, op_node, &context, 0)?;
    let pairs = as_object(resolved, &context)?;
    let operation_id = match field(pairs, "operationId") {
        None => None,
        Some(JVal::Str(raw)) => {
            if raw.is_empty()
                || raw.len() > 256
                || !raw.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
            {
                return Err(format!(
                    "{context}: operationId must be 1..=256 visible ASCII bytes"
                ));
            }
            Some(raw.clone())
        }
        Some(_) => return Err(format!("{context}: operationId must be a string")),
    };
    let tool_name = match &operation_id {
        Some(raw) => {
            let sanitized = sanitize_tool_name(raw);
            if sanitized.is_empty() {
                derive_tool_name(method_lower, raw_path)
            } else {
                sanitized
            }
        }
        None => derive_tool_name(method_lower, raw_path),
    };
    if tool_name.is_empty() || tool_name.len() > MAX_OPERATION_TOOL_BYTES {
        return Err(format!(
            "{context}: derived operation tool name is outside 1..={MAX_OPERATION_TOOL_BYTES} bytes"
        ));
    }
    let mapped_name = format!("{connection_name}__{tool_name}");
    if mapped_name.len() > 128 {
        return Err(format!("{context}: mapped tool name exceeds 128 bytes"));
    }
    let summary = optional_string(pairs, "summary", &context)?;
    let description_field = optional_string(pairs, "description", &context)?;
    let summary_text = summary
        .map(|text| normalize_description(&text))
        .unwrap_or_default();
    let description_text = description_field
        .map(|text| normalize_description(&text))
        .unwrap_or_default();
    let description = if !summary_text.is_empty() {
        summary_text
    } else if !description_text.is_empty() {
        description_text
    } else {
        format!("{method} {raw_path}")
    };

    let operation_parameters = match field(pairs, "parameters") {
        None => Vec::new(),
        Some(value) => parse_parameters(spec, value, &context)?,
    };
    let mut merged: Vec<OperationParameter> = path_parameters.to_vec();
    for parameter in operation_parameters {
        if let Some(existing) = merged.iter_mut().find(|candidate| {
            candidate.name == parameter.name && candidate.location == parameter.location
        }) {
            *existing = parameter;
        } else {
            merged.push(parameter);
        }
    }
    for placeholder in placeholders {
        if !merged.iter().any(|parameter| {
            parameter.location == ParameterLocation::Path && parameter.name == *placeholder
        }) {
            return Err(format!(
                "{context}: path placeholder \"{{{placeholder}}}\" has no matching in: path parameter"
            ));
        }
    }
    for parameter in &merged {
        if parameter.location == ParameterLocation::Path
            && !placeholders
                .iter()
                .any(|placeholder| placeholder == &parameter.name)
        {
            return Err(format!(
                "{context}: path parameter {:?} does not match a path placeholder",
                parameter.name
            ));
        }
    }
    let mut field_names = BTreeSet::new();
    for parameter in &merged {
        if !field_names.insert(parameter.name.clone()) {
            return Err(format!(
                "{context}: duplicate input field {:?} across parameters",
                parameter.name
            ));
        }
    }
    let body_required = match field(pairs, "requestBody") {
        None => None,
        Some(node) => {
            let required = parse_request_body(spec, node, &context)?;
            if !field_names.insert("body".to_string()) {
                return Err(format!(
                    "{context}: parameter named \"body\" collides with the request body input field"
                ));
            }
            Some(required)
        }
    };
    if field_names.len() > MAX_SCHEMA_FIELDS {
        return Err(format!(
            "{context}: {MAX_SCHEMA_FIELDS} input fields maximum (declares {})",
            field_names.len()
        ));
    }

    let mut required = Vec::new();
    let mut optional = Vec::new();
    for parameter in &merged {
        let field_spec = ParamField {
            name: parameter.name.clone(),
            kind: parameter.kind,
        };
        if parameter.required {
            required.push(field_spec);
        } else {
            optional.push(field_spec);
        }
    }
    if let Some(is_required) = body_required {
        let body_field = ParamField {
            name: "body".to_string(),
            kind: ParamKind::Json,
        };
        if is_required {
            required.push(body_field);
        } else {
            optional.push(body_field);
        }
    }
    let descriptor = ToolDescriptor {
        name: mapped_name.clone(),
        description: description.clone(),
        params: ParamSchema { required, optional },
        shaping: Default::default(),
    };
    if !descriptor_is_valid(&descriptor) {
        return Err(format!(
            "{context}: input schema is not representable as a Wisp tool descriptor"
        ));
    }
    Ok(OpenApiOperation {
        operation_id,
        tool_name,
        mapped_name,
        method,
        path_template: raw_path.to_string(),
        description,
        parameters: merged,
        body_required,
        descriptor,
    })
}

fn servers_fallback(root: &JVal) -> Result<String, String> {
    let Some(servers) = root.get("servers") else {
        return Err("base_url is required: spec has no \"servers\" entry".to_string());
    };
    let JVal::Arr(items) = servers else {
        return Err("spec \"servers\" must be an array".to_string());
    };
    for item in items {
        let Some(url) = item.get("url").and_then(JVal::as_str) else {
            continue;
        };
        if url.contains('{') || url.contains('}') {
            continue;
        }
        if validate_base_url(url).is_ok() {
            return Ok(url.to_string());
        }
    }
    Err(
        "base_url is required: spec has no usable absolute servers entry (set base_url in the connection declaration)"
            .to_string(),
    )
}

fn supported_version(version: &str) -> bool {
    let Some(patch) = version
        .strip_prefix("3.0.")
        .or_else(|| version.strip_prefix("3.1."))
    else {
        return false;
    };
    !patch.is_empty() && patch.bytes().all(|byte| byte.is_ascii_digit())
}

/// Builds a connection from its validated declaration and parsed spec.
pub fn build_connection(
    name: &str,
    declaration: &ConnectionDeclaration,
    spec: &JVal,
) -> Result<OpenApiConnection, String> {
    validate_connection_name(name).map_err(|reason| conn_err(name, &reason))?;
    let root = as_object(spec, "spec").map_err(|reason| conn_err(name, &reason))?;
    if root.iter().any(|(key, _)| key == "swagger") {
        return Err(conn_err(
            name,
            "unsupported Swagger 2.0 document; only OpenAPI 3.0.x/3.1.x JSON is supported",
        ));
    }
    let version = match field(root, "openapi") {
        Some(JVal::Str(version)) => version.clone(),
        Some(_) => return Err(conn_err(name, "\"openapi\" must be a version string")),
        None => {
            return Err(conn_err(
                name,
                "missing \"openapi\" version; only OpenAPI 3.0.x/3.1.x JSON is supported",
            ))
        }
    };
    if !supported_version(&version) {
        return Err(conn_err(
            name,
            &format!("unsupported OpenAPI version {version:?}; only 3.0.x and 3.1.x are supported"),
        ));
    }
    let base_url = match &declaration.base_url {
        Some(url) => url.clone(),
        None => servers_fallback(spec).map_err(|reason| conn_err(name, &reason))?,
    };
    let paths = match field(root, "paths") {
        Some(JVal::Obj(paths)) => paths,
        Some(_) => return Err(conn_err(name, "\"paths\" must be an object")),
        None => return Err(conn_err(name, "missing \"paths\" object")),
    };
    let mut operations: Vec<OpenApiOperation> = Vec::new();
    let mut seen_names: BTreeMap<String, String> = BTreeMap::new();
    for (raw_path, path_item) in paths {
        let placeholders = parse_path_template(raw_path)
            .map_err(|reason| conn_err(name, &format!("path {raw_path:?}: {reason}")))?;
        let path_context = format!("path {raw_path:?}");
        let resolved_item = resolve_ref(spec, path_item, &path_context, 0)
            .map_err(|reason| conn_err(name, &reason))?;
        let item_pairs =
            as_object(resolved_item, &path_context).map_err(|reason| conn_err(name, &reason))?;
        let path_parameters = match field(item_pairs, "parameters") {
            None => Vec::new(),
            Some(value) => parse_parameters(spec, value, &path_context)
                .map_err(|reason| conn_err(name, &reason))?,
        };
        for (key, op_node) in item_pairs {
            let method_lower = match key.as_str() {
                "get" | "post" | "put" | "patch" | "delete" => key.as_str(),
                "options" | "head" | "trace" => {
                    return Err(conn_err(
                        name,
                        &format!(
                            "operation {} {raw_path}: HTTP method {} is not supported (supported: GET, POST, PUT, PATCH, DELETE)",
                            key.to_ascii_uppercase(),
                            key.to_ascii_uppercase()
                        ),
                    ))
                }
                _ => continue,
            };
            if operations.len() >= MAX_OPERATIONS {
                return Err(conn_err(
                    name,
                    &format!("spec declares more than {MAX_OPERATIONS} operations"),
                ));
            }
            let operation = build_operation(
                spec,
                name,
                raw_path,
                &placeholders,
                method_lower,
                &path_parameters,
                op_node,
            )
            .map_err(|reason| conn_err(name, &reason))?;
            let source = format!("{} {raw_path}", operation.method);
            if let Some(previous) = seen_names.insert(operation.mapped_name.clone(), source.clone())
            {
                return Err(conn_err(
                    name,
                    &format!(
                        "duplicate operation tool name {:?} from {source} and {previous}",
                        operation.mapped_name
                    ),
                ));
            }
            operations.push(operation);
        }
    }
    if operations.is_empty() {
        return Err(conn_err(name, "spec declares no operations"));
    }
    if let Some(filter) = &declaration.operations {
        let mut known: BTreeSet<String> = BTreeSet::new();
        for operation in &operations {
            known.insert(operation.tool_name.clone());
            if let Some(id) = &operation.operation_id {
                known.insert(id.clone());
            }
        }
        let entries = match filter {
            OperationFilter::Allow(entries) | OperationFilter::Block(entries) => entries,
        };
        for entry in entries {
            if !known.contains(entry) {
                return Err(conn_err(
                    name,
                    &format!("operations filter entry {entry:?} matches no operation"),
                ));
            }
        }
        match filter {
            OperationFilter::Allow(entries) => {
                let allow: BTreeSet<&str> = entries.iter().map(String::as_str).collect();
                operations.retain(|operation| {
                    allow.contains(operation.tool_name.as_str())
                        || operation
                            .operation_id
                            .as_deref()
                            .is_some_and(|id| allow.contains(id))
                });
            }
            OperationFilter::Block(entries) => {
                let block: BTreeSet<&str> = entries.iter().map(String::as_str).collect();
                operations.retain(|operation| {
                    !(block.contains(operation.tool_name.as_str())
                        || operation
                            .operation_id
                            .as_deref()
                            .is_some_and(|id| block.contains(id)))
                });
            }
        }
        if operations.is_empty() {
            return Err(conn_err(name, "operations filter selected no operations"));
        }
    }
    Ok(OpenApiConnection {
        name: name.to_string(),
        description: declaration.description.clone(),
        base_url,
        auth: declaration.auth.clone(),
        headers: declaration.headers.clone(),
        timeout_ms: declaration.timeout_ms,
        operations,
        response: declaration.response.clone(),
    })
}

/// Mapped Wisp tool name for one operation.
pub fn mapped_tool_name(connection: &str, operation: &str) -> String {
    format!("{connection}__{operation}")
}

/// Registry contribution for one operation tool.
pub fn contribution(operation: &OpenApiOperation) -> Contribution {
    Contribution {
        kind: ContributionKind::Tool,
        name: operation.mapped_name.clone(),
        models: Vec::new(),
    }
}

/// Finds an operation by mapped tool name within one connection.
pub fn operation_by_mapped<'a>(
    connection: &'a OpenApiConnection,
    mapped: &str,
) -> Option<&'a OpenApiOperation> {
    connection
        .operations
        .iter()
        .find(|operation| operation.mapped_name == mapped)
}

/// Refuses duplicate connection names, reserved/foreign namespace
/// collisions, and any collision with existing catalog tool names.
/// Every connection reserves `<name>__*`.
pub fn check_namespaces(
    connections: &[OpenApiConnection],
    existing_names: &[String],
) -> Result<(), String> {
    let mut names = BTreeSet::new();
    for connection in connections {
        if !names.insert(connection.name.as_str()) {
            return Err(format!(
                "connection \"{}\": duplicate connection name",
                connection.name
            ));
        }
    }
    for (index, connection) in connections.iter().enumerate() {
        let prefix = format!("{}__", connection.name);
        for (other_index, other) in connections.iter().enumerate() {
            if index == other_index {
                continue;
            }
            for operation in &other.operations {
                if operation.mapped_name.starts_with(&prefix) {
                    return Err(format!(
                        "connection \"{}\": namespace \"{prefix}\" collides with connection \"{}\" tool \"{}\"",
                        connection.name, other.name, operation.mapped_name
                    ));
                }
            }
        }
        for existing in existing_names {
            if existing.starts_with(&prefix) {
                return Err(format!(
                    "connection \"{}\": namespace \"{prefix}\" collides with existing tool \"{existing}\"",
                    connection.name
                ));
            }
        }
        for operation in &connection.operations {
            if !operation.mapped_name.starts_with(&prefix) {
                return Err(format!(
                    "connection \"{}\": tool \"{}\" is outside its own namespace \"{prefix}\"",
                    connection.name, operation.mapped_name
                ));
            }
        }
    }
    Ok(())
}

fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

/// Shapes one 2xx response into the model-visible JSON object
/// `{status, statusText, body}` under the content-type, UTF-8,
/// content-encoding, and result-size rules.
pub fn shape_response(
    status: u16,
    status_text: &str,
    headers: &[(String, String)],
    body: &[u8],
) -> Result<String, String> {
    shape_response_mapped(status, status_text, headers, body, None)
}

fn pick_path(source: &JVal, segments: &[&str]) -> Option<JVal> {
    let mut current = source;
    for segment in segments {
        let JVal::Obj(pairs) = current else {
            return None;
        };
        current = pairs
            .iter()
            .find(|(key, _)| key == segment)
            .map(|(_, value)| value)?;
    }
    Some(current.clone())
}

fn insert_picked(dest: &mut BTreeMap<String, JVal>, segments: &[&str], value: JVal) {
    let Some((head, tail)) = segments.split_first() else {
        return;
    };
    if tail.is_empty() {
        dest.insert((*head).to_string(), value);
        return;
    }
    let mut children = match dest.remove(*head) {
        Some(JVal::Obj(pairs)) => pairs.into_iter().collect::<BTreeMap<String, JVal>>(),
        _ => BTreeMap::new(),
    };
    insert_picked(&mut children, tail, value);
    dest.insert(
        (*head).to_string(),
        JVal::Obj(children.into_iter().collect()),
    );
}

/// Projects a parsed JSON body onto the `response.pick` paths. Missing
/// paths are omitted; a non-object body refuses the call.
pub fn project_body(body: &JVal, map: &ResponseMap) -> Result<JVal, String> {
    if !matches!(body, JVal::Obj(_)) {
        return Err("response mapping requires a JSON object body".to_string());
    }
    let mut root: BTreeMap<String, JVal> = BTreeMap::new();
    for path in &map.pick {
        let segments: Vec<&str> = path.split('.').collect();
        if let Some(value) = pick_path(body, &segments) {
            insert_picked(&mut root, &segments, value);
        }
    }
    Ok(JVal::Obj(root.into_iter().collect()))
}

/// Shapes a 2xx response, applying an optional `response.pick`
/// projection to the JSON body before rendering.
pub fn shape_response_mapped(
    status: u16,
    status_text: &str,
    headers: &[(String, String)],
    body: &[u8],
    response: Option<&ResponseMap>,
) -> Result<String, String> {
    if !(200..300).contains(&status) {
        return Err(format!("status {status} is not a 2xx response"));
    }
    if let Some(encoding) = header_value(headers, "content-encoding") {
        let trimmed = encoding.trim();
        if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("identity") {
            return Err(format!(
                "response Content-Encoding {trimmed:?} is not supported (compressed responses are refused)"
            ));
        }
    }
    let media = header_value(headers, "content-type")
        .map(|raw| {
            raw.split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase()
        })
        .unwrap_or_default();
    let mut body_json = if media == "application/json" || media.ends_with("+json") {
        if body.is_empty() {
            JVal::Null
        } else {
            parse_json_floats(body)
                .map_err(|error| format!("response body is not valid JSON: {error}"))?
        }
    } else if media.is_empty() || media.starts_with("text/") {
        let text =
            std::str::from_utf8(body).map_err(|_| "response body is not UTF-8".to_string())?;
        JVal::Str(text.to_string())
    } else {
        return Err(format!(
            "response Content-Type {media:?} is not supported (only JSON and text responses are returned)"
        ));
    };
    if let Some(map) = response {
        body_json = project_body(&body_json, map)?;
    }
    let reason = clean_error_body(status_text.as_bytes(), MAX_STATUS_TEXT_BYTES);
    let rendered_body = if let JVal::Str(text) = &body_json {
        esc(text)
    } else {
        crate::render_json(&body_json)
    };
    let result = format!(
        "{{\"status\":{status},\"statusText\":{},\"body\":{rendered_body}}}",
        esc(&reason)
    );
    if result.len() > MAX_RESULT_BYTES {
        return Err(format!(
            "shaped result is {} bytes, limit is {MAX_RESULT_BYTES}",
            result.len()
        ));
    }
    Ok(result)
}

/// Flattens and bounds a response body head for an error message:
/// control characters become spaces, blank runs collapse, UTF-8 lossy.
pub fn clean_error_body(body: &[u8], max: usize) -> String {
    let text = String::from_utf8_lossy(body);
    let mut cleaned = String::new();
    let mut pending_space = false;
    for ch in text.chars() {
        if ch.is_control() || ch.is_whitespace() {
            if !cleaned.is_empty() {
                pending_space = true;
            }
        } else {
            if pending_space {
                cleaned.push(' ');
                pending_space = false;
            }
            cleaned.push(ch);
        }
    }
    let trimmed = cleaned.trim();
    if trimmed.len() <= max {
        return trimmed.to_string();
    }
    let mut cut = max;
    while cut > 0 && !trimmed.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}...", &trimmed[..cut])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connection_names_are_bounded_and_never_reserved() {
        assert!(validate_connection_name("petstore").is_ok());
        assert!(validate_connection_name("pet-store_2").is_ok());
        assert!(validate_connection_name("eve").is_err());
        assert!(validate_connection_name("foo__bar").is_err());
        assert!(validate_connection_name("Upper").is_err());
        assert!(validate_connection_name("").is_err());
        assert!(validate_connection_name(&"a".repeat(33)).is_err());
    }

    #[test]
    fn base_urls_require_https_or_loopback_http() {
        assert!(validate_base_url("https://api.example.com/v1").is_ok());
        assert!(validate_base_url("http://127.0.0.1:8080/v1").is_ok());
        assert!(validate_base_url("http://localhost:8080").is_ok());
        assert!(validate_base_url("http://[::1]:8080").is_ok());
        assert!(validate_base_url("http://api.example.com/v1").is_err());
        assert!(validate_base_url("https://example.com/v1?x=1").is_err());
        assert!(validate_base_url("https://user:pass@example.com/v1").is_err());
        assert!(validate_base_url("https://example.com/v1#frag").is_err());
        assert!(validate_base_url("HTTPS://example.com").is_err());
    }

    #[test]
    fn declarations_refuse_literal_tokens_and_unknown_fields() {
        let text = r#"{"description":"d","spec_path":"s.json","auth":{"env":"PET_TOKEN","token":"literal"}}"#;
        let error = parse_declaration("petstore", text).expect_err("literal token refused");
        assert!(error.contains("unknown field \"token\""), "{error}");
        let text = r#"{"description":"d","spec_path":"s.json","auth":{"env":"PET_TOKEN"},"headers":{"X-Api-Key":"literal"}}"#;
        let error = parse_declaration("petstore", text).expect_err("header reserved");
        assert!(
            error.contains("X-Api-Key") || error.contains("authorization"),
            "{error}"
        );
        let text = r#"{"description":"d","spec_path":"s.json","timeout_ms":50}"#;
        let error = parse_declaration("petstore", text).expect_err("timeout bounds");
        assert!(error.contains("timeout_ms"), "{error}");
    }
}
