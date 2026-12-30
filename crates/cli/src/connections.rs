//! Project-declared OpenAPI connections (`docs/design/openapi-connections-v0.md`).
//!
//! Loads `.wisp-chat/connections/*.json` under the project trust gate,
//! resolves each declaration's local JSON spec file or `spec_url`,
//! builds the `openapi` catalog plugin, and executes `<connection>__<op>`
//! calls through the shared bounded std+rustls HTTP client. Operator-
//! configured endpoints are not passed through the public-only SSRF
//! address guard: the operator owns the endpoint choice; the model can
//! only fill declared, encoded parameters.

use crate::ssrf::{ParsedUrl, Resolver, SystemResolver};
use crate::web_http::{self, ExchangeRequest};
use corelib::ids::PluginId;
use mcps::openapi::{
    self, AuthConfig, BasicAuth, EnvAuth, OAuth2ClientCredentialsAuth, OpenApiConnection,
    OpenApiOperation, ParameterLocation, SpecSource,
};
use pluginapi::approval::ToolCatalog;
use pluginapi::registry::{Activator, Disposable, Registry};
use provider::JVal;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

/// Project directory holding one strict JSON declaration per connection.
pub(crate) const CONNECTIONS_DIR: &str = ".wisp-chat/connections";
/// Plugin id owning every OpenAPI connection tool contribution.
pub(crate) const OPENAPI_PLUGIN_ID: &str = "openapi";
/// Largest number of connection files discovered in one session.
pub(crate) const MAX_CONNECTION_FILES: usize = 32;
/// Deadline for fetching one `spec_url` document.
pub(crate) const SPEC_FETCH_DEADLINE: Duration = Duration::from_secs(10);
/// Transport-owned User-Agent for connection requests and spec fetches.
pub(crate) const USER_AGENT: &str = "wisp openapi";
/// Deadline for one OAuth2 token-endpoint request.
pub(crate) const TOKEN_FETCH_DEADLINE: Duration = Duration::from_secs(10);

/// Activation handle for one connection tool contribution: the tool's
/// implementation lives in the shared [`OpenApiConnections`] runtime, so
/// activation commits nothing.
#[derive(Debug)]
struct OpenApiHandle {
    name: String,
}

impl Disposable for OpenApiHandle {
    fn describe(&self) -> String {
        format!("openapi connection tool {}", self.name)
    }

    fn dispose(self: Box<Self>) -> Result<(), String> {
        Ok(())
    }
}

/// Session-scoped OpenAPI connections plus their validated catalog and
/// per-connection cached OAuth2 access tokens (redacted from Debug).
#[derive(Debug, Default)]
pub(crate) struct OpenApiConnections {
    connections: Vec<OpenApiConnection>,
    catalog: ToolCatalog,
    tokens: RefCell<TokenCache>,
}

#[derive(Debug, Default)]
struct TokenCache {
    entries: Vec<TokenEntry>,
}

#[derive(Debug)]
struct TokenEntry {
    connection: String,
    token: RedactedToken,
    refresh_at: Instant,
}

struct RedactedToken(String);

impl std::fmt::Debug for RedactedToken {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("\"<redacted>\"")
    }
}

impl TokenCache {
    fn cached(&self, connection: &str, now: Instant) -> Option<String> {
        self.entries
            .iter()
            .find(|entry| entry.connection == connection && now < entry.refresh_at)
            .map(|entry| entry.token.0.clone())
    }

    fn store(&mut self, connection: &str, token: String, refresh_at: Instant) {
        self.entries.retain(|entry| entry.connection != connection);
        self.entries.push(TokenEntry {
            connection: connection.to_string(),
            token: RedactedToken(token),
            refresh_at,
        });
    }
}

/// Shared ownership between the session and its executor.
pub(crate) type SharedConnections = Rc<RefCell<OpenApiConnections>>;

impl OpenApiConnections {
    pub(crate) fn catalog(&self) -> &ToolCatalog {
        &self.catalog
    }

    pub(crate) fn tool_names(&self) -> Vec<String> {
        self.connections
            .iter()
            .flat_map(|connection| {
                connection
                    .operations
                    .iter()
                    .map(|operation| operation.mapped_name.clone())
            })
            .collect()
    }

    pub(crate) fn owns_tool(&self, mapped: &str) -> bool {
        self.connections
            .iter()
            .any(|connection| openapi::operation_by_mapped(connection, mapped).is_some())
    }

    /// Executes one *mapped* connection tool name
    /// (`<connection>__<operation>`). Call only after the approval gate
    /// allows the mapped name — denial never reaches here, so denied
    /// tools never open a socket.
    pub(crate) fn execute(&self, mapped: &str, args: &[u8]) -> Result<Vec<u8>, String> {
        let mut found: Option<(&OpenApiConnection, &OpenApiOperation)> = None;
        for connection in &self.connections {
            if let Some(operation) = openapi::operation_by_mapped(connection, mapped) {
                found = Some((connection, operation));
                break;
            }
        }
        let Some((connection, operation)) = found else {
            return Err(format!("unknown OpenAPI connection tool {mapped:?}"));
        };
        let mut prepared = prepare_call(connection, operation, args)
            .map_err(|reason| format!("{mapped}: {reason}"))?;
        if let Some(auth) = &connection.auth {
            let value = self
                .auth_header_value(connection, auth)
                .map_err(|reason| format!("{mapped}: {reason}"))?;
            attach_auth_header(&mut prepared, auth.header(), &value)
                .map_err(|reason| format!("{mapped}: {reason}"))?;
        }
        send_call(mapped, &prepared, connection.response.as_ref())
    }

    fn auth_header_value(
        &self,
        connection: &OpenApiConnection,
        auth: &AuthConfig,
    ) -> Result<String, String> {
        match auth {
            AuthConfig::Env(auth) => env_auth_value(auth),
            AuthConfig::Basic(auth) => basic_auth_value(auth),
            AuthConfig::OAuth2ClientCredentials(auth) => {
                let token = self.oauth_access_token(connection, auth)?;
                let rendered = format!("{}{}", auth.prefix, token);
                if !valid_header_value(&rendered) {
                    return Err(
                        "token endpoint returned an access token with header-unsafe characters"
                            .to_string(),
                    );
                }
                Ok(rendered)
            }
        }
    }

    fn oauth_access_token(
        &self,
        connection: &OpenApiConnection,
        auth: &OAuth2ClientCredentialsAuth,
    ) -> Result<String, String> {
        let now = Instant::now();
        if let Some(token) = self.tokens.borrow().cached(&connection.name, now) {
            return Ok(token);
        }
        let client_id = read_env_secret(&auth.client_id_env)?;
        let client_secret = read_env_secret(&auth.client_secret_env)?;
        let (token, ttl_ms) = fetch_oauth_token(auth, &client_id, &client_secret)?;
        let effective_ms = ttl_ms.saturating_sub(auth.expiry_skew_ms);
        let refresh_at = Instant::now() + Duration::from_millis(effective_ms);
        self.tokens
            .borrow_mut()
            .store(&connection.name, token.clone(), refresh_at);
        Ok(token)
    }
}

fn read_env_secret(env: &str) -> Result<String, String> {
    let value = match std::env::var(env) {
        Ok(value) => value,
        Err(std::env::VarError::NotPresent) => {
            return Err(format!("auth environment variable {env} is unset"))
        }
        Err(std::env::VarError::NotUnicode(_)) => {
            return Err(format!(
                "auth environment variable {env} is not valid UTF-8"
            ))
        }
    };
    if value.trim().is_empty() {
        return Err(format!("auth environment variable {env} is unset or empty"));
    }
    Ok(value)
}

fn env_auth_value(auth: &EnvAuth) -> Result<String, String> {
    let value = read_env_secret(&auth.env)?;
    let rendered = format!("{}{}", auth.prefix, value);
    if !valid_header_value(&rendered) {
        return Err(format!(
            "auth environment variable {} contains header-unsafe characters",
            auth.env
        ));
    }
    Ok(rendered)
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = chunk.get(1).map(|byte| u32::from(*byte)).unwrap_or(0);
        let b2 = chunk.get(2).map(|byte| u32::from(*byte)).unwrap_or(0);
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn basic_auth_value(auth: &BasicAuth) -> Result<String, String> {
    let username = read_env_secret(&auth.username_env)?;
    let password = read_env_secret(&auth.password_env)?;
    if username.contains(':') {
        return Err(format!(
            "auth environment variable {} must not contain a colon",
            auth.username_env
        ));
    }
    let mut combined = Vec::with_capacity(username.len() + 1 + password.len());
    combined.extend_from_slice(username.as_bytes());
    combined.push(b':');
    combined.extend_from_slice(password.as_bytes());
    let rendered = format!("Basic {}", base64_encode(&combined));
    if !valid_header_value(&rendered) {
        return Err("basic auth credential is not header-safe".to_string());
    }
    Ok(rendered)
}

fn fetch_oauth_token(
    auth: &OAuth2ClientCredentialsAuth,
    client_id: &str,
    client_secret: &str,
) -> Result<(String, u64), String> {
    let endpoint =
        ParsedUrl::parse(&auth.token_url).map_err(|reason| format!("token_url: {reason}"))?;
    let deadline = Instant::now() + TOKEN_FETCH_DEADLINE;
    let addrs = resolve_endpoint(&endpoint, deadline)
        .map_err(|reason| format!("token endpoint resolve failed: {reason}"))?;
    let host_header = endpoint.host_header();
    let mut form = format!(
        "grant_type=client_credentials&client_id={}&client_secret={}",
        percent_encode(client_id),
        percent_encode(client_secret)
    );
    if let Some(scope) = &auth.scope {
        form.push_str("&scope=");
        form.push_str(&percent_encode(scope));
    }
    let response = web_http::exchange(&ExchangeRequest {
        method: "POST",
        scheme: &endpoint.scheme,
        tls_name: &endpoint.host,
        host_header: &host_header,
        path: &endpoint.path,
        user_agent: USER_AGENT,
        addrs: &addrs,
        headers: &[
            ("Accept", "application/json"),
            ("Accept-Encoding", "identity"),
        ],
        body: Some(form.as_bytes()),
        content_type: Some("application/x-www-form-urlencoded"),
        max_body: openapi::MAX_TOKEN_RESPONSE_BYTES,
        truncate_body: false,
        deadline,
    })
    .map_err(|reason| {
        if reason.contains("exceeds the bound") {
            format!(
                "token endpoint response exceeds {} bytes",
                openapi::MAX_TOKEN_RESPONSE_BYTES
            )
        } else if reason.contains("timed out") {
            format!(
                "token endpoint request timed out after {}ms",
                TOKEN_FETCH_DEADLINE.as_millis()
            )
        } else {
            format!("token endpoint request failed: {reason}")
        }
    })?;
    let status = response.head.status;
    if (300..400).contains(&status) {
        return Err(format!(
            "token endpoint returned HTTP {status} redirect; redirects are not followed"
        ));
    }
    if !(200..300).contains(&status) {
        let reason_text = openapi::clean_error_body(
            response.head.reason.as_bytes(),
            openapi::MAX_STATUS_TEXT_BYTES,
        );
        let mut message = format!("token endpoint returned HTTP {status}");
        if !reason_text.is_empty() {
            message.push(' ');
            message.push_str(&reason_text);
        }
        if let Some(code) = oauth_error_code(&response.body) {
            message.push_str(" (");
            message.push_str(&code);
            message.push(')');
        }
        return Err(message);
    }
    let parsed = provider::parse_json_floats(&response.body)
        .map_err(|_| "token endpoint response is not valid JSON".to_string())?;
    let JVal::Obj(pairs) = parsed else {
        return Err("token endpoint response must be a JSON object".to_string());
    };
    let access_token = pairs
        .iter()
        .find(|(key, _)| key == "access_token")
        .and_then(|(_, value)| match value {
            JVal::Str(text) => Some(text.clone()),
            _ => None,
        })
        .ok_or_else(|| "token endpoint response is missing a string access_token".to_string())?;
    if access_token.is_empty()
        || access_token.len() > openapi::MAX_ACCESS_TOKEN_BYTES
        || !valid_header_value(&access_token)
    {
        return Err(
            "token endpoint returned an access_token that is empty, overlong, or header-unsafe"
                .to_string(),
        );
    }
    let ttl_seconds = match pairs
        .iter()
        .find(|(key, _)| key == "expires_in")
        .map(|(_, value)| value)
    {
        None => openapi::DEFAULT_OAUTH_TOKEN_TTL_SECONDS,
        Some(JVal::Int(raw)) => *raw as f64,
        Some(JVal::Float(raw)) => *raw,
        Some(_) => return Err("token endpoint expires_in must be a number".to_string()),
    };
    if !(ttl_seconds.is_finite()
        && ttl_seconds > 0.0
        && ttl_seconds <= openapi::MAX_OAUTH_TOKEN_TTL_SECONDS)
    {
        return Err(format!(
            "token endpoint expires_in must be a positive number of at most {} seconds",
            openapi::MAX_OAUTH_TOKEN_TTL_SECONDS
        ));
    }
    let ttl_ms = (ttl_seconds * 1000.0).round() as u64;
    Ok((access_token, ttl_ms))
}

fn oauth_error_code(body: &[u8]) -> Option<String> {
    let parsed = provider::parse_json_floats(body).ok()?;
    let JVal::Obj(pairs) = parsed else {
        return None;
    };
    let error =
        pairs
            .iter()
            .find(|(key, _)| key == "error")
            .and_then(|(_, value)| match value {
                JVal::Str(text) => Some(text.clone()),
                _ => None,
            })?;
    let cleaned = openapi::clean_error_body(error.as_bytes(), 64);
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

fn attach_auth_header(prepared: &mut PreparedCall, name: &str, value: &str) -> Result<(), String> {
    let lower = name.to_ascii_lowercase();
    if prepared
        .headers
        .iter()
        .any(|(existing, _)| existing.eq_ignore_ascii_case(&lower))
    {
        return Err(format!("duplicate header {name:?}"));
    }
    if !valid_header_value(value) {
        return Err(format!("auth header {name:?} is not header-safe"));
    }
    prepared.headers.push((name.to_string(), value.to_string()));
    Ok(())
}

fn valid_header_value(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte == b'\t' || (0x20..=0x7e).contains(&byte))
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

fn scalar_to_string(value: &JVal, field: &str) -> Result<String, String> {
    match value {
        JVal::Str(text) => Ok(text.clone()),
        JVal::Int(number) => Ok(number.to_string()),
        JVal::Float(number) if number.is_finite() => Ok(number.to_string()),
        JVal::Bool(flag) => Ok(if *flag { "true" } else { "false" }.to_string()),
        _ => Err(format!(
            "field {field:?} must be a scalar (string, integer, number, or boolean)"
        )),
    }
}

fn substitute_path(template: &str, values: &BTreeMap<String, String>) -> Result<String, String> {
    let bytes = template.as_bytes();
    let mut out = String::with_capacity(template.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'{' {
            let Some(offset) = bytes[index + 1..].iter().position(|byte| *byte == b'}') else {
                return Err("path template has an unterminated placeholder".to_string());
            };
            let close = index + 1 + offset;
            let name = &template[index + 1..close];
            let value = values
                .get(name)
                .ok_or_else(|| format!("missing required path parameter {name:?}"))?;
            if value == "." || value == ".." {
                return Err(format!(
                    "path parameter {name:?} must not be \".\" or \"..\""
                ));
            }
            out.push_str(&percent_encode(value));
            index = close + 1;
        } else {
            out.push(char::from(bytes[index]));
            index += 1;
        }
    }
    Ok(out)
}

#[derive(Debug)]
struct PreparedCall {
    method: String,
    endpoint: ParsedUrl,
    host_header: String,
    headers: Vec<(String, String)>,
    body: Option<Vec<u8>>,
    timeout_ms: u64,
}

fn prepare_call(
    connection: &OpenApiConnection,
    operation: &OpenApiOperation,
    args: &[u8],
) -> Result<PreparedCall, String> {
    let parsed = provider::parse_json_floats(args)
        .map_err(|_| "arguments must be a JSON object".to_string())?;
    let JVal::Obj(pairs) = parsed else {
        return Err("arguments must be a JSON object".to_string());
    };
    let mut allowed = BTreeSet::new();
    for parameter in &operation.parameters {
        allowed.insert(parameter.name.clone());
    }
    if operation.body_required.is_some() {
        allowed.insert("body".to_string());
    }
    let mut provided: BTreeMap<String, JVal> = BTreeMap::new();
    for (key, value) in pairs {
        if !allowed.contains(&key) {
            return Err(format!("unknown field {key:?}"));
        }
        if provided.insert(key.clone(), value).is_some() {
            return Err(format!("duplicate field {key:?}"));
        }
    }
    for parameter in &operation.parameters {
        if parameter.required && !provided.contains_key(&parameter.name) {
            return Err(format!("missing required field {:?}", parameter.name));
        }
    }
    if operation.body_required == Some(true) && !provided.contains_key("body") {
        return Err("missing required field \"body\"".to_string());
    }

    let mut path_values: BTreeMap<String, String> = BTreeMap::new();
    let mut query_parts: Vec<String> = Vec::new();
    let mut header_params: Vec<(String, String)> = Vec::new();
    for parameter in &operation.parameters {
        let Some(value) = provided.get(&parameter.name) else {
            continue;
        };
        let text = scalar_to_string(value, &parameter.name)?;
        match parameter.location {
            ParameterLocation::Path => {
                path_values.insert(parameter.name.clone(), text);
            }
            ParameterLocation::Query => {
                query_parts.push(format!(
                    "{}={}",
                    percent_encode(&parameter.name),
                    percent_encode(&text)
                ));
            }
            ParameterLocation::Header => {
                if !valid_header_value(&text) {
                    return Err(format!(
                        "header parameter {:?} value is not header-safe",
                        parameter.name
                    ));
                }
                header_params.push((parameter.name.clone(), text));
            }
        }
    }
    let path = substitute_path(&operation.path_template, &path_values)?;
    let query = if query_parts.is_empty() {
        String::new()
    } else {
        format!("?{}", query_parts.join("&"))
    };

    let mut headers: Vec<(String, String)> = vec![
        ("Accept".to_string(), "application/json".to_string()),
        ("Accept-Encoding".to_string(), "identity".to_string()),
    ];
    let mut seen_headers: BTreeSet<String> = BTreeSet::new();
    seen_headers.insert("accept".to_string());
    seen_headers.insert("accept-encoding".to_string());
    for (name, value) in &connection.headers {
        let lower = name.to_ascii_lowercase();
        if !seen_headers.insert(lower) {
            return Err(format!("duplicate header {name:?}"));
        }
        if !valid_header_value(value) {
            return Err(format!("static header {name:?} is not header-safe"));
        }
        headers.push((name.clone(), value.clone()));
    }
    for (name, value) in header_params {
        let lower = name.to_ascii_lowercase();
        if !seen_headers.insert(lower) {
            return Err(format!("duplicate header {name:?}"));
        }
        headers.push((name, value));
    }
    let body = match (operation.body_required, provided.get("body")) {
        (Some(_), Some(value)) => {
            let rendered = mcps::render_json(value);
            if rendered.len() > openapi::MAX_REQUEST_BODY_BYTES {
                return Err(format!(
                    "request body exceeds {} bytes",
                    openapi::MAX_REQUEST_BODY_BYTES
                ));
            }
            Some(rendered.into_bytes())
        }
        _ => None,
    };

    let base =
        ParsedUrl::parse(&connection.base_url).map_err(|reason| format!("base_url: {reason}"))?;
    if base.path.contains('?') {
        return Err("base_url must not include a query string".to_string());
    }
    let base_path = base.path.trim_end_matches('/');
    let path_with_query = format!("{path}{query}");
    let full_path = if base_path.is_empty() {
        path_with_query
    } else {
        format!("{base_path}{path_with_query}")
    };
    let url = format!(
        "{}://{}:{}{}",
        base.scheme, base.host_display, base.port, full_path
    );
    let endpoint = ParsedUrl::parse(&url).map_err(|reason| format!("request URL: {reason}"))?;
    let host_header = endpoint.host_header();
    Ok(PreparedCall {
        method: operation.method.clone(),
        endpoint,
        host_header,
        headers,
        body,
        timeout_ms: connection.timeout_ms,
    })
}

fn resolve_endpoint(endpoint: &ParsedUrl, deadline: Instant) -> Result<Vec<SocketAddr>, String> {
    if let Some(ip) = endpoint.literal_ip() {
        return Ok(vec![SocketAddr::new(ip, endpoint.port)]);
    }
    let resolver = SystemResolver;
    resolver.resolve(&endpoint.host, endpoint.port, deadline)
}

fn send_call(
    mapped: &str,
    prepared: &PreparedCall,
    connection_response: Option<&openapi::ResponseMap>,
) -> Result<Vec<u8>, String> {
    let deadline = Instant::now() + Duration::from_millis(prepared.timeout_ms);
    let addrs = resolve_endpoint(&prepared.endpoint, deadline)
        .map_err(|reason| format!("{mapped}: {reason}"))?;
    let header_refs: Vec<(&str, &str)> = prepared
        .headers
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    let response = web_http::exchange(&ExchangeRequest {
        method: &prepared.method,
        scheme: &prepared.endpoint.scheme,
        tls_name: &prepared.endpoint.host,
        host_header: &prepared.host_header,
        path: &prepared.endpoint.path,
        user_agent: USER_AGENT,
        addrs: &addrs,
        headers: &header_refs,
        body: prepared.body.as_deref(),
        content_type: None,
        max_body: openapi::MAX_RESPONSE_BYTES,
        truncate_body: false,
        deadline,
    })
    .map_err(|reason| {
        if reason.contains("timed out") {
            format!(
                "{mapped}: request timed out after {}ms",
                prepared.timeout_ms
            )
        } else if reason.contains("exceeds the bound") {
            format!(
                "{mapped}: response body exceeds {} bytes",
                openapi::MAX_RESPONSE_BYTES
            )
        } else {
            format!("{mapped}: {reason}")
        }
    })?;
    let status = response.head.status;
    if (300..400).contains(&status) {
        return Err(format!(
            "{mapped}: HTTP {status} redirect; redirects are not followed"
        ));
    }
    if !(200..300).contains(&status) {
        let reason_text = openapi::clean_error_body(
            response.head.reason.as_bytes(),
            openapi::MAX_STATUS_TEXT_BYTES,
        );
        let body_head = openapi::clean_error_body(&response.body, openapi::MAX_ERROR_BODY_BYTES);
        let mut message = format!("{mapped}: HTTP {status}");
        if !reason_text.is_empty() {
            message.push(' ');
            message.push_str(&reason_text);
        }
        if !body_head.is_empty() {
            message.push_str(": ");
            message.push_str(&body_head);
        }
        return Err(message);
    }
    let shaped = openapi::shape_response_mapped(
        status,
        &response.head.reason,
        &response.head.headers,
        &response.body,
        connection_response,
    )
    .map_err(|reason| format!("{mapped}: {reason}"))?;
    Ok(shaped.into_bytes())
}

fn catalog_for(connections: &[OpenApiConnection]) -> Result<ToolCatalog, String> {
    let mut contributions = Vec::new();
    let mut descriptors = Vec::new();
    for connection in connections {
        for operation in &connection.operations {
            contributions.push(openapi::contribution(operation));
            descriptors.push(operation.descriptor.clone());
        }
    }
    if contributions.is_empty() {
        return Ok(ToolCatalog::default());
    }
    let mut registry = Registry::new();
    let id = PluginId::new(OPENAPI_PLUGIN_ID).expect("static openapi plugin id");
    let staged = registry
        .stage(id, contributions)
        .map_err(|error| format!("openapi tools stage: {error}"))?;
    let activators: Vec<Activator> = staged
        .manifest()
        .contributions
        .iter()
        .map(|contribution| {
            let name = contribution.name.clone();
            let activator: Activator =
                Box::new(move || Ok(Box::new(OpenApiHandle { name }) as Box<dyn Disposable>));
            activator
        })
        .collect();
    registry
        .activate(staged, activators)
        .map_err(|error| format!("openapi tools activate: {error}"))?;
    ToolCatalog::build(&registry, descriptors)
        .map_err(|error| format!("openapi catalog build: {error}"))
}

fn load_spec_path(
    connection_name: &str,
    project_dir: &Path,
    declaration_dir: &Path,
    relative: &str,
) -> Result<Vec<u8>, String> {
    let canonical_project = std::fs::canonicalize(project_dir).map_err(|error| {
        format!(
            "connection \"{connection_name}\": project root {}: {error}",
            project_dir.display()
        )
    })?;
    let candidate = declaration_dir.join(relative);
    let canonical_spec = std::fs::canonicalize(&candidate).map_err(|error| {
        format!("connection \"{connection_name}\": spec_path {relative:?} cannot resolve: {error}")
    })?;
    if !canonical_spec.starts_with(&canonical_project) {
        return Err(format!(
            "connection \"{connection_name}\": spec_path {relative:?} escapes the project root"
        ));
    }
    let metadata = std::fs::metadata(&canonical_spec).map_err(|error| {
        format!("connection \"{connection_name}\": spec_path {relative:?} metadata: {error}")
    })?;
    if !metadata.is_file() {
        return Err(format!(
            "connection \"{connection_name}\": spec_path {relative:?} is not a regular file"
        ));
    }
    if metadata.len() > openapi::MAX_SPEC_BYTES as u64 {
        return Err(format!(
            "connection \"{connection_name}\": spec exceeds {} bytes",
            openapi::MAX_SPEC_BYTES
        ));
    }
    std::fs::read(&canonical_spec).map_err(|error| {
        format!("connection \"{connection_name}\": spec_path {relative:?} read failed: {error}")
    })
}

fn fetch_spec_url(connection_name: &str, url: &str) -> Result<Vec<u8>, String> {
    openapi::validate_spec_url(url)
        .map_err(|reason| format!("connection \"{connection_name}\": spec_url: {reason}"))?;
    let endpoint = ParsedUrl::parse(url)
        .map_err(|reason| format!("connection \"{connection_name}\": spec_url: {reason}"))?;
    let deadline = Instant::now() + SPEC_FETCH_DEADLINE;
    let addrs = resolve_endpoint(&endpoint, deadline).map_err(|reason| {
        format!("connection \"{connection_name}\": spec_url fetch failed: {reason}")
    })?;
    let host_header = endpoint.host_header();
    let response = web_http::exchange(&ExchangeRequest {
        method: "GET",
        scheme: &endpoint.scheme,
        tls_name: &endpoint.host,
        host_header: &host_header,
        path: &endpoint.path,
        user_agent: USER_AGENT,
        addrs: &addrs,
        headers: &[("Accept", "application/json")],
        body: None,
        content_type: None,
        max_body: openapi::MAX_SPEC_BYTES,
        truncate_body: false,
        deadline,
    })
    .map_err(|reason| {
        if reason.contains("exceeds the bound") {
            format!(
                "connection \"{connection_name}\": spec_url exceeds {} bytes",
                openapi::MAX_SPEC_BYTES
            )
        } else {
            format!("connection \"{connection_name}\": spec_url fetch failed: {reason}")
        }
    })?;
    let status = response.head.status;
    if (300..400).contains(&status) {
        return Err(format!(
            "connection \"{connection_name}\": spec_url returned HTTP {status} redirect; redirects are not followed"
        ));
    }
    if !(200..300).contains(&status) {
        return Err(format!(
            "connection \"{connection_name}\": spec_url returned HTTP {status}"
        ));
    }
    Ok(response.body)
}

/// Loads every project connection declaration and spec under the trust
/// gate, returning the runtime, its catalog, and visible notices. A
/// broken or colliding connection is refused with a notice naming the
/// problem while valid siblings still load.
pub(crate) fn build_runtime(
    project_dir: &Path,
    trust: Option<config::trust::Trust>,
    existing_names: &[String],
) -> (OpenApiConnections, Vec<String>) {
    if trust == Some(config::trust::Trust::Never) {
        return (OpenApiConnections::default(), Vec::new());
    }
    let mut files: Vec<(PathBuf, String, PathBuf)> = Vec::new();
    for (dir, prefix) in crate::extensions::connection_roots(project_dir) {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return (
                    OpenApiConnections::default(),
                    vec![format!(
                        "connections disabled: cannot read {}: {error}",
                        dir.display()
                    )],
                )
            }
        };
        for entry in entries {
            let Ok(entry) = entry else {
                continue;
            };
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if !file_type.is_file() {
                continue;
            }
            let name = entry.file_name();
            let Some(name_text) = name.to_str() else {
                continue;
            };
            if name_text.starts_with('.') {
                continue;
            }
            let path = entry.path();
            if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
                continue;
            }
            files.push((path, prefix.clone(), dir.clone()));
        }
    }
    files.sort_by(|left, right| left.0.cmp(&right.0));
    if files.len() > MAX_CONNECTION_FILES {
        return (
            OpenApiConnections::default(),
            vec![format!(
                "connections disabled: more than {MAX_CONNECTION_FILES} connection files under {}",
                project_dir.join(CONNECTIONS_DIR).display()
            )],
        );
    }
    let mut notices: Vec<String> = Vec::new();
    let mut connections: Vec<OpenApiConnection> = Vec::new();
    for (path, prefix, dir) in files {
        let Some(stem) = path.file_stem().and_then(|value| value.to_str()) else {
            notices.push(format!(
                "connection {} refused: file name is not UTF-8",
                path.display()
            ));
            continue;
        };
        let name = format!("{prefix}{stem}");
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) => {
                notices.push(format!(
                    "connection \"{name}\": cannot read declaration {}: {error}",
                    path.display()
                ));
                continue;
            }
        };
        if bytes.len() > openapi::MAX_DECLARATION_BYTES {
            notices.push(format!(
                "connection \"{name}\": declaration exceeds {} bytes",
                openapi::MAX_DECLARATION_BYTES
            ));
            continue;
        }
        let text = match std::str::from_utf8(&bytes) {
            Ok(text) => text,
            Err(_) => {
                notices.push(format!("connection \"{name}\": declaration is not UTF-8"));
                continue;
            }
        };
        let declaration = match openapi::parse_declaration(&name, text) {
            Ok(declaration) => declaration,
            Err(error) => {
                notices.push(error);
                continue;
            }
        };
        let spec_bytes = match &declaration.spec {
            SpecSource::Path(relative) => load_spec_path(&name, project_dir, &dir, relative),
            SpecSource::Url(url) => fetch_spec_url(&name, url),
        };
        let spec_bytes = match spec_bytes {
            Ok(bytes) => bytes,
            Err(error) => {
                notices.push(error);
                continue;
            }
        };
        let spec_value = match openapi::parse_spec_text(&name, &spec_bytes) {
            Ok(value) => value,
            Err(error) => {
                notices.push(error);
                continue;
            }
        };
        let connection = match openapi::build_connection(&name, &declaration, &spec_value) {
            Ok(connection) => connection,
            Err(error) => {
                notices.push(error);
                continue;
            }
        };
        let mut combined = connections.clone();
        combined.push(connection.clone());
        if let Err(error) = openapi::check_namespaces(&combined, existing_names) {
            notices.push(error);
            continue;
        }
        connections.push(connection);
    }
    let catalog = match catalog_for(&connections) {
        Ok(catalog) => catalog,
        Err(error) => {
            return (
                OpenApiConnections::default(),
                vec![format!("connections disabled: {error}")],
            )
        }
    };
    for connection in &connections {
        notices.push(format!(
            "connections: loaded {} ({} tool(s))",
            connection.name,
            connection.operations.len()
        ));
    }
    (
        OpenApiConnections {
            connections,
            catalog,
            tokens: RefCell::new(TokenCache::default()),
        },
        notices,
    )
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread::{self, JoinHandle};

    pub(crate) const FIXTURE_SPEC: &str =
        include_str!("../tests/fixtures/openapi/petstore.openapi.json");
    pub(crate) const CURSOR_SPEC: &str =
        include_str!("../tests/fixtures/openapi/cursor.openapi.json");

    pub(crate) struct TempProject {
        root: PathBuf,
    }

    impl TempProject {
        pub(crate) fn new(tag: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir()
                .join(format!("wisp-openapi-{tag}-{}-{id}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(root.join(CONNECTIONS_DIR)).expect("scratch project");
            Self { root }
        }

        pub(crate) fn root(&self) -> &Path {
            &self.root
        }

        pub(crate) fn write_spec(&self, file: &str, contents: &str) {
            std::fs::write(self.root.join(CONNECTIONS_DIR).join(file), contents)
                .expect("spec fixture writes");
        }

        pub(crate) fn write_connection(&self, name: &str, contents: &str) {
            std::fs::write(
                self.root.join(CONNECTIONS_DIR).join(format!("{name}.json")),
                contents,
            )
            .expect("connection declaration writes");
        }

        pub(crate) fn write_spec_fixture(&self) {
            self.write_spec("petstore.openapi.json", FIXTURE_SPEC);
        }
    }

    impl Drop for TempProject {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    pub(crate) fn declaration(base_url: &str, extra: &str) -> String {
        let extra_part = if extra.is_empty() {
            String::new()
        } else {
            format!(",{extra}")
        };
        format!(
            r#"{{"description":"Pet store inventory and orders.","spec_path":"petstore.openapi.json","base_url":"{base_url}","auth":{{"env":"WISP_TEST_PETSTORE_TOKEN"}}{extra_part}}}"#
        )
    }

    pub(crate) struct EnvGuard {
        name: &'static str,
        previous: Option<std::ffi::OsString>,
    }

    impl EnvGuard {
        pub(crate) fn set(name: &'static str, value: &str) -> Self {
            let previous = std::env::var_os(name);
            std::env::set_var(name, value);
            Self { name, previous }
        }

        pub(crate) fn remove(name: &'static str) -> Self {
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

    pub(crate) struct FixtureServer {
        addr: SocketAddr,
        requests: Arc<Mutex<Vec<String>>>,
        stop: Arc<AtomicBool>,
        handle: Option<JoinHandle<()>>,
    }

    impl FixtureServer {
        pub(crate) fn start() -> Self {
            let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind loopback fixture");
            let addr = listener.local_addr().expect("listener address");
            listener
                .set_nonblocking(true)
                .expect("nonblocking listener");
            let requests: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
            let stop = Arc::new(AtomicBool::new(false));
            let thread_requests = Arc::clone(&requests);
            let thread_stop = Arc::clone(&stop);
            let handle = thread::spawn(move || {
                while !thread_stop.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let requests = Arc::clone(&thread_requests);
                            thread::spawn(move || {
                                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                                let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                                let request = read_request(&mut stream);
                                {
                                    let mut recorded = requests.lock().expect("requests lock");
                                    recorded.push(request.clone());
                                }
                                respond(&mut stream, &request);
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

        pub(crate) fn addr(&self) -> SocketAddr {
            self.addr
        }

        pub(crate) fn requests(&self) -> Vec<String> {
            self.requests.lock().expect("requests lock").clone()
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

    pub(crate) struct ScriptedServer {
        addr: SocketAddr,
        requests: Arc<Mutex<Vec<String>>>,
        stop: Arc<AtomicBool>,
        handle: Option<JoinHandle<()>>,
    }

    impl ScriptedServer {
        pub(crate) fn start<F>(handler: F) -> Self
        where
            F: Fn(&str, &str) -> (String, Option<&'static str>, String) + Send + Sync + 'static,
        {
            let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind loopback scripted");
            let addr = listener.local_addr().expect("listener address");
            listener
                .set_nonblocking(true)
                .expect("nonblocking listener");
            let requests: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
            let stop = Arc::new(AtomicBool::new(false));
            let handler = Arc::new(handler);
            let thread_requests = Arc::clone(&requests);
            let thread_stop = Arc::clone(&stop);
            let handle = thread::spawn(move || {
                while !thread_stop.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let requests = Arc::clone(&thread_requests);
                            let handler = Arc::clone(&handler);
                            thread::spawn(move || {
                                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                                let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                                let request = read_request(&mut stream);
                                {
                                    let mut recorded = requests.lock().expect("requests lock");
                                    recorded.push(request.clone());
                                }
                                let first_line = request.lines().next().unwrap_or("");
                                let mut parts = first_line.split_whitespace();
                                let method = parts.next().unwrap_or("");
                                let target = parts.next().unwrap_or("");
                                let (status, content_type, body) = handler(method, target);
                                write_response(&mut stream, &status, content_type, body.as_bytes());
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

        pub(crate) fn addr(&self) -> SocketAddr {
            self.addr
        }

        pub(crate) fn requests(&self) -> Vec<String> {
            self.requests.lock().expect("requests lock").clone()
        }
    }

    impl Drop for ScriptedServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    fn read_request(stream: &mut std::net::TcpStream) -> String {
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
                                let lower = line.to_ascii_lowercase();
                                lower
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

    fn write_response(
        stream: &mut std::net::TcpStream,
        status: &str,
        content_type: Option<&str>,
        body: &[u8],
    ) {
        let mut head = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n",
            body.len()
        );
        if let Some(content_type) = content_type {
            head.push_str(&format!("Content-Type: {content_type}\r\n"));
        }
        head.push_str("\r\n");
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(body);
        let _ = stream.flush();
    }

    fn respond(stream: &mut std::net::TcpStream, request: &str) {
        let first_line = request.lines().next().unwrap_or("");
        let mut parts = first_line.split_whitespace();
        let method = parts.next().unwrap_or("");
        let target = parts.next().unwrap_or("");
        let route = target.split('?').next().unwrap_or(target);
        match (method, route) {
            ("GET", "/spec.json") => write_response(
                stream,
                "200 OK",
                Some("application/json"),
                FIXTURE_SPEC.as_bytes(),
            ),
            ("GET", "/v1/pets") => write_response(
                stream,
                "200 OK",
                Some("application/json"),
                br#"{"pets":[{"id":"a"}]}"#,
            ),
            ("POST", "/v1/pets") => write_response(
                stream,
                "201 Created",
                Some("application/json"),
                br#"{"id":"new"}"#,
            ),
            ("POST", path) if path.starts_with("/v1/pets/") && path.ends_with("/notes") => {
                write_response(
                    stream,
                    "200 OK",
                    Some("application/json"),
                    br#"{"ok":true}"#,
                )
            }
            ("GET", path) if path.starts_with("/v1/pets/") => {
                write_response(stream, "200 OK", Some("application/json"), br#"{"id":"p"}"#)
            }
            ("DELETE", path) if path.starts_with("/v1/pets/") => {
                write_response(stream, "204 No Content", None, b"")
            }
            ("GET", "/v1/fail") => write_response(
                stream,
                "503 Service Unavailable",
                Some("text/plain"),
                b"upstream down",
            ),
            ("GET", "/v1/slow") => {
                thread::sleep(Duration::from_millis(400));
                write_response(stream, "200 OK", Some("application/json"), b"{}")
            }
            ("GET", "/v1/big") => {
                let body = vec![b' '; 300 * 1024];
                write_response(stream, "200 OK", Some("application/json"), &body)
            }
            ("GET", "/v1/text") => write_response(stream, "200 OK", Some("text/plain"), b"hello"),
            _ => write_response(stream, "404 Not Found", Some("text/plain"), b"missing"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::*;
    use super::*;
    use pluginapi::approval::{
        ApprovalDecision, ApprovalError, ApprovalGate, ApprovalPolicy, PolicyRule,
    };

    fn catalog_of(runtime: &OpenApiConnections) -> ToolCatalog {
        runtime.catalog().clone()
    }

    #[test]
    fn builds_a_catalog_from_project_spec_and_honors_trust() {
        let project = TempProject::new("catalog");
        project.write_spec_fixture();
        project.write_connection("petstore", &declaration("http://127.0.0.1:9/v1", ""));
        let (runtime, notices) = build_runtime(project.root(), None, &[]);
        assert!(
            notices
                .iter()
                .any(|notice| notice.contains("connections: loaded petstore (9 tool(s))")),
            "{notices:?}"
        );
        let catalog = catalog_of(&runtime);
        for expected in [
            "petstore__listPets",
            "petstore__createPet",
            "petstore__getPet",
            "petstore__deletePet",
            "petstore__post_pets_petId_notes",
            "petstore__failRequest",
            "petstore__slowRequest",
            "petstore__bigRequest",
            "petstore__textRequest",
        ] {
            assert!(
                catalog.get(expected).is_some(),
                "catalog carries {expected}: {:?}",
                catalog.names()
            );
        }
        assert_eq!(catalog.len(), 9);
        let list = catalog.get("petstore__listPets").expect("listPets");
        assert_eq!(list.descriptor.params.required.len(), 0);
        assert_eq!(list.descriptor.params.optional.len(), 2);
        assert_eq!(list.descriptor.params.optional[0].name, "limit");
        assert_eq!(
            list.descriptor.params.optional[0].kind,
            pluginapi::approval::ParamKind::Integer
        );
        assert_eq!(list.descriptor.params.optional[1].name, "X-Tenant");
        assert_eq!(
            list.descriptor.params.optional[1].kind,
            pluginapi::approval::ParamKind::String
        );
        let create = catalog.get("petstore__createPet").expect("createPet");
        assert_eq!(create.descriptor.params.required.len(), 1);
        assert_eq!(create.descriptor.params.required[0].name, "body");
        assert_eq!(
            create.descriptor.params.required[0].kind,
            pluginapi::approval::ParamKind::Json
        );
        let get = catalog.get("petstore__getPet").expect("getPet");
        assert_eq!(get.descriptor.params.required.len(), 1);
        assert_eq!(get.descriptor.params.required[0].name, "petId");
        assert_eq!(
            get.descriptor.params.optional[0].kind,
            pluginapi::approval::ParamKind::Boolean
        );
        let note = catalog
            .get("petstore__post_pets_petId_notes")
            .expect("derived name");
        assert_eq!(note.descriptor.params.required[0].name, "petId");
        assert_eq!(note.descriptor.params.optional[0].name, "body");
        let merged = crate::authority::chat_catalog_with_builtins(
            false, false, false, false, false, false, false, false, false,
        )
        .merge(&catalog)
        .expect("connection catalog merges beside host tools");
        assert!(merged.get("petstore__getPet").is_some());
        assert!(merged.get("tool/shell").is_some());

        let (disabled, disabled_notices) =
            build_runtime(project.root(), Some(config::trust::Trust::Never), &[]);
        assert!(disabled.catalog().is_empty());
        assert!(disabled_notices.is_empty());

        let (collided, collision_notices) =
            build_runtime(project.root(), None, &["petstore__existing".to_string()]);
        assert!(collided.catalog().is_empty());
        assert!(
            collision_notices
                .iter()
                .any(|notice| notice.contains("petstore__existing") && notice.contains("collides")),
            "{collision_notices:?}"
        );
    }

    #[test]
    fn spec_url_loads_and_broken_siblings_are_refused_by_name() {
        let server = FixtureServer::start();
        let project = TempProject::new("spec-url");
        let declaration_text = format!(
            r#"{{"description":"Pet store via URL.","spec_url":"http://{}/spec.json","base_url":"http://{}/v1"}}"#,
            server.addr(),
            server.addr()
        );
        project.write_connection("petstore", &declaration_text);
        project.write_connection(
            "broken",
            r#"{"description":"Broken.","spec_path":"missing.openapi.json","base_url":"http://127.0.0.1:9"}"#,
        );
        let (runtime, notices) = build_runtime(project.root(), None, &[]);
        assert!(
            runtime.catalog().get("petstore__listPets").is_some(),
            "spec_url connection loads: {:?}",
            runtime.catalog().names()
        );
        assert!(
            notices
                .iter()
                .any(|notice| notice.contains("connection \"broken\"")
                    && notice.contains("cannot resolve")),
            "{notices:?}"
        );
        assert!(
            server
                .requests()
                .iter()
                .any(|request| request.starts_with("GET /spec.json HTTP/1.1\r\n")),
            "{:?}",
            server.requests()
        );

        let project = TempProject::new("huge-spec");
        let huge = " ".repeat(openapi::MAX_SPEC_BYTES + 1);
        project.write_spec("petstore.openapi.json", &huge);
        project.write_connection("petstore", &declaration("http://127.0.0.1:9/v1", ""));
        let (runtime, notices) = build_runtime(project.root(), None, &[]);
        assert!(runtime.catalog().is_empty());
        assert!(
            notices
                .iter()
                .any(|notice| notice.contains("petstore") && notice.contains("exceeds")),
            "{notices:?}"
        );
    }

    #[test]
    fn successful_calls_map_path_query_header_body_and_shape_responses() {
        let server = FixtureServer::start();
        let project = TempProject::new("calls");
        project.write_spec_fixture();
        let base_url = format!("http://{}/v1", server.addr());
        project.write_connection(
            "petstore",
            &declaration(&base_url, r#""headers":{"X-Api-Version":"2026-01-01"}"#),
        );
        let _token = EnvGuard::set("WISP_TEST_PETSTORE_TOKEN", "local-fixture-cred");
        let (runtime, notices) = build_runtime(project.root(), None, &[]);
        assert!(notices
            .iter()
            .any(|notice| notice.contains("loaded petstore")));

        let output = runtime
            .execute("petstore__listPets", br#"{"limit":2,"X-Tenant":"acme"}"#)
            .expect("listPets succeeds");
        let shaped = provider::parse_json(&output).expect("shaped JSON");
        assert_eq!(shaped.get("status").and_then(JVal::as_u64), Some(200));
        assert_eq!(shaped.get("statusText").and_then(JVal::as_str), Some("OK"));
        assert_eq!(
            shaped
                .get("body")
                .and_then(|body| body.get("pets"))
                .and_then(|pets| match pets {
                    JVal::Arr(items) => items.first(),
                    _ => None,
                })
                .and_then(|pet| pet.get("id"))
                .and_then(JVal::as_str),
            Some("a")
        );
        assert!(!String::from_utf8_lossy(&output).contains("local-fixture-cred"));
        let requests = server.requests();
        let list_request = requests
            .iter()
            .find(|request| request.starts_with("GET /v1/pets?limit=2 HTTP/1.1\r\n"))
            .expect("query mapping on the wire");
        assert!(
            list_request.contains("X-Tenant: acme\r\n"),
            "{list_request}"
        );
        assert!(
            list_request.contains("Authorization: Bearer local-fixture-cred\r\n"),
            "{list_request}"
        );
        assert!(
            list_request.contains("X-Api-Version: 2026-01-01\r\n"),
            "{list_request}"
        );

        let output = runtime
            .execute("petstore__createPet", br#"{"body":{"name":"Rex"}}"#)
            .expect("createPet succeeds");
        let shaped = provider::parse_json(&output).expect("shaped JSON");
        assert_eq!(shaped.get("status").and_then(JVal::as_u64), Some(201));
        assert_eq!(
            shaped.get("statusText").and_then(JVal::as_str),
            Some("Created")
        );
        let requests = server.requests();
        let create_request = requests
            .iter()
            .find(|request| request.starts_with("POST /v1/pets HTTP/1.1\r\n"))
            .expect("POST mapping on the wire");
        assert!(
            create_request.contains("Content-Type: application/json\r\n"),
            "{create_request}"
        );
        assert!(
            create_request.ends_with(r#"{"name":"Rex"}"#),
            "{create_request}"
        );
        assert!(
            create_request.contains("Authorization: Bearer local-fixture-cred\r\n"),
            "{create_request}"
        );

        let output = runtime
            .execute("petstore__getPet", br#"{"petId":"a/b","verbose":true}"#)
            .expect("getPet succeeds");
        let shaped = provider::parse_json(&output).expect("shaped JSON");
        assert_eq!(shaped.get("status").and_then(JVal::as_u64), Some(200));
        let requests = server.requests();
        assert!(
            requests
                .iter()
                .any(|request| request.starts_with("GET /v1/pets/a%2Fb?verbose=true HTTP/1.1\r\n")),
            "{requests:?}"
        );

        let before = server.requests().len();
        let error = runtime
            .execute("petstore__getPet", br#"{"petId":".."}"#)
            .expect_err("dot-dot path value refused");
        assert!(error.contains("must not be"), "{error}");
        assert_eq!(
            server.requests().len(),
            before,
            "no socket for refused path"
        );

        let output = runtime
            .execute("petstore__deletePet", br#"{"petId":"x"}"#)
            .expect("deletePet succeeds");
        let shaped = provider::parse_json(&output).expect("shaped JSON");
        assert_eq!(shaped.get("status").and_then(JVal::as_u64), Some(204));
        assert_eq!(
            shaped.get("statusText").and_then(JVal::as_str),
            Some("No Content")
        );
        assert_eq!(shaped.get("body").and_then(JVal::as_str), Some(""));
        assert!(
            server
                .requests()
                .iter()
                .any(|request| request.starts_with("DELETE /v1/pets/x HTTP/1.1\r\n")),
            "{:?}",
            server.requests()
        );

        let output = runtime
            .execute(
                "petstore__post_pets_petId_notes",
                br#"{"petId":"x","body":{"note":"hi"}}"#,
            )
            .expect("derived-name operation succeeds");
        let shaped = provider::parse_json(&output).expect("shaped JSON");
        assert_eq!(shaped.get("status").and_then(JVal::as_u64), Some(200));
        let requests = server.requests();
        assert!(
            requests
                .iter()
                .any(|request| request.starts_with("POST /v1/pets/x/notes HTTP/1.1\r\n")),
            "{requests:?}"
        );

        let output = runtime
            .execute("petstore__textRequest", b"{}")
            .expect("text response succeeds");
        let shaped = provider::parse_json(&output).expect("shaped JSON");
        assert_eq!(shaped.get("body").and_then(JVal::as_str), Some("hello"));

        let before = server.requests().len();
        let error = runtime
            .execute("petstore__listPets", br#"{"bogus":1}"#)
            .expect_err("unknown field refused");
        assert!(error.contains("unknown field \"bogus\""), "{error}");
        let error = runtime
            .execute("petstore__getPet", b"{}")
            .expect_err("missing required field refused");
        assert!(
            error.contains("missing required field \"petId\""),
            "{error}"
        );
        let error = runtime
            .execute("petstore__listPets", br#"{"limit":{"n":1}}"#)
            .expect_err("non-scalar param refused");
        assert!(error.contains("must be a scalar"), "{error}");
        assert_eq!(
            server.requests().len(),
            before,
            "argument refusals open no socket"
        );
    }

    #[test]
    fn auth_is_read_from_the_named_env_at_call_time_and_never_logged() {
        let server = FixtureServer::start();
        let project = TempProject::new("auth");
        project.write_spec_fixture();
        let base_url = format!("http://{}/v1", server.addr());
        project.write_connection("petstore", &declaration(&base_url, ""));
        let _removed = EnvGuard::remove("WISP_TEST_PETSTORE_TOKEN");
        let (runtime, notices) = build_runtime(project.root(), None, &[]);
        assert!(!notices
            .iter()
            .any(|notice| notice.contains("local-fixture-cred")));

        let error = runtime
            .execute("petstore__listPets", b"{}")
            .expect_err("unset env fails before any socket");
        assert!(
            error.contains("WISP_TEST_PETSTORE_TOKEN") && error.contains("unset"),
            "{error}"
        );
        assert!(server.requests().is_empty(), "no socket for missing auth");

        let _first = EnvGuard::set("WISP_TEST_PETSTORE_TOKEN", "first-cred");
        runtime
            .execute("petstore__listPets", b"{}")
            .expect("first credential works");
        assert!(
            server
                .requests()
                .last()
                .is_some_and(|request| request.contains("Authorization: Bearer first-cred\r\n")),
            "{:?}",
            server.requests()
        );

        std::env::set_var("WISP_TEST_PETSTORE_TOKEN", "second-cred");
        runtime
            .execute("petstore__listPets", b"{}")
            .expect("second credential works");
        let requests = server.requests();
        assert!(
            requests
                .last()
                .is_some_and(|request| request.contains("Authorization: Bearer second-cred\r\n")),
            "env read per call: {requests:?}"
        );

        let count = server.requests().len();
        std::env::set_var("WISP_TEST_PETSTORE_TOKEN", "bad\ncredential");
        let error = runtime
            .execute("petstore__listPets", b"{}")
            .expect_err("header-unsafe env value refused");
        assert!(
            error.contains("WISP_TEST_PETSTORE_TOKEN")
                && !error.contains("bad")
                && !error.contains("credential"),
            "{error}"
        );
        assert_eq!(
            server.requests().len(),
            count,
            "unsafe auth opens no socket"
        );

        std::env::set_var("WISP_TEST_PETSTORE_TOKEN", "first-cred");
        let error = runtime
            .execute("petstore__failRequest", b"{}")
            .expect_err("non-2xx fails");
        assert!(
            error.contains("HTTP 503") && error.contains("upstream down"),
            "{error}"
        );
        assert!(
            !error.contains("first-cred"),
            "error never carries the credential: {error}"
        );
        let debug = format!("{runtime:?}");
        assert!(
            !debug.contains("first-cred"),
            "Debug never carries the credential"
        );
    }

    #[test]
    fn error_mapping_covers_timeout_oversized_and_non_2xx_without_retry() {
        let server = FixtureServer::start();
        let project = TempProject::new("errors");
        project.write_spec_fixture();
        let base_url = format!("http://{}/v1", server.addr());
        project.write_connection("petstore", &declaration(&base_url, r#""timeout_ms":100"#));
        let _token = EnvGuard::set("WISP_TEST_PETSTORE_TOKEN", "local-fixture-cred");
        let (runtime, _notices) = build_runtime(project.root(), None, &[]);

        let started = Instant::now();
        let error = runtime
            .execute("petstore__slowRequest", b"{}")
            .expect_err("timeout fails the call");
        assert!(
            error.contains("timed out") && error.contains("100ms"),
            "{error}"
        );
        assert!(started.elapsed() < Duration::from_secs(3));

        let error = runtime
            .execute("petstore__bigRequest", b"{}")
            .expect_err("oversized response fails the call");
        assert!(
            error.contains("exceeds") && error.contains("262144"),
            "{error}"
        );

        let error = runtime
            .execute("petstore__failRequest", b"{}")
            .expect_err("non-2xx fails the call");
        assert!(
            error.contains("HTTP 503") && error.contains("upstream down"),
            "{error}"
        );
        let requests = server.requests();
        let fail_count = requests
            .iter()
            .filter(|request| request.starts_with("GET /v1/fail "))
            .count();
        assert_eq!(fail_count, 1, "no retry on failure: {requests:?}");
        let slow_count = requests
            .iter()
            .filter(|request| request.starts_with("GET /v1/slow "))
            .count();
        assert_eq!(slow_count, 1, "no retry on timeout: {requests:?}");
    }

    #[test]
    fn approval_gate_blocks_deny_tools_and_honors_destructive_class() {
        let project = TempProject::new("gate");
        project.write_spec_fixture();
        project.write_connection("petstore", &declaration("http://127.0.0.1:9/v1", ""));
        let (runtime, _notices) = build_runtime(project.root(), None, &[]);
        let catalog = crate::authority::chat_catalog_with_builtins(
            false, false, false, false, false, false, false, false, false,
        )
        .merge(runtime.catalog())
        .expect("catalog merges");

        let config_path = project.root().join("config");
        std::fs::write(&config_path, "policy.deny_tools = petstore__getPet\n")
            .expect("config writes");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&config_path, std::fs::Permissions::from_mode(0o600))
                .expect("config owner-only");
        }
        let (denies, notice) = crate::authority::hard_deny_tools_from_files(
            &config_path,
            &project.root().join("missing-project-config"),
        )
        .expect("deny_tools config reads");
        assert!(notice.is_none(), "{notice:?}");
        assert!(denies.contains("petstore__getPet"), "{denies:?}");
        let mut gate =
            ApprovalGate::headless(catalog.clone(), ApprovalPolicy::new(PolicyRule::Allow));
        gate.add_hard_denies(denies);
        let error = gate
            .check("petstore__getPet", br#"{"petId":"x"}"#)
            .expect_err("deny_tools blocks the connection tool");
        assert!(
            matches!(
                error,
                ApprovalError::Denied {
                    decision: ApprovalDecision::DeniedByHardDeny,
                    ..
                }
            ),
            "{error:?}"
        );

        let policy = ApprovalPolicy::new(PolicyRule::Allow).with_destructive_gate(true);
        assert_eq!(policy.rule_for("petstore__deletePet"), PolicyRule::Ask);
        assert_eq!(policy.rule_for("petstore__getPet"), PolicyRule::Allow);
        let mut gate = ApprovalGate::headless(catalog, policy);
        let error = gate
            .check("petstore__deletePet", br#"{"petId":"x"}"#)
            .expect_err("destructive connection tool asks without an approver");
        assert!(
            matches!(
                error,
                ApprovalError::Denied {
                    decision: ApprovalDecision::DeniedHeadless,
                    ..
                }
            ),
            "{error:?}"
        );
        gate.check("petstore__getPet", br#"{"petId":"x"}"#)
            .expect("read-only connection tool stays allowed");
    }
    fn cursor_declaration(base_url: &str, extra: &str) -> String {
        let extra_part = if extra.is_empty() {
            String::new()
        } else {
            format!(",{extra}")
        };
        format!(
            r#"{{"description":"Cursor API.","spec_path":"cursor.openapi.json","base_url":"{base_url}"{extra_part}}}"#
        )
    }

    #[test]
    fn basic_auth_reads_env_at_call_time_and_never_leaks() {
        let server = FixtureServer::start();
        let project = TempProject::new("basic-auth");
        project.write_spec_fixture();
        let base_url = format!("http://{}/v1", server.addr());
        project.write_connection(
            "petstore",
            &cursor_declaration(
                &base_url,
                r#""auth":{"type":"basic","username_env":"WISP_TEST_BASIC_USER","password_env":"WISP_TEST_BASIC_PASS"}"#,
            )
            .replace("cursor.openapi.json", "petstore.openapi.json"),
        );
        let _removed_user = EnvGuard::remove("WISP_TEST_BASIC_USER");
        let _removed_pass = EnvGuard::remove("WISP_TEST_BASIC_PASS");
        let (runtime, notices) = build_runtime(project.root(), None, &[]);
        assert!(!notices.iter().any(|notice| notice.contains("secret")));
        let error = runtime
            .execute("petstore__listPets", b"{}")
            .expect_err("unset basic username fails before any socket");
        assert!(
            error.contains("WISP_TEST_BASIC_USER") && error.contains("unset"),
            "{error}"
        );
        assert!(
            server.requests().is_empty(),
            "no socket for missing basic auth"
        );

        let _user = EnvGuard::set("WISP_TEST_BASIC_USER", "alice");
        let _pass = EnvGuard::set("WISP_TEST_BASIC_PASS", "s3cret:pass");
        runtime
            .execute("petstore__listPets", b"{}")
            .expect("basic auth call succeeds");
        let requests = server.requests();
        assert!(
            requests.last().is_some_and(
                |request| request.contains("Authorization: Basic YWxpY2U6czNjcmV0OnBhc3M=\r\n")
            ),
            "{requests:?}"
        );
        let debug = format!("{runtime:?}");
        assert!(
            !debug.contains("s3cret") && !debug.contains("YWxpY2U6czNjcmV0OnBhc3M="),
            "Debug never carries basic credentials"
        );

        std::env::set_var("WISP_TEST_BASIC_USER", "al:ice");
        let before = server.requests().len();
        let error = runtime
            .execute("petstore__listPets", b"{}")
            .expect_err("colon in username refused");
        assert!(error.contains("WISP_TEST_BASIC_USER"), "{error}");
        assert!(!error.contains("s3cret"), "{error}");
        assert_eq!(
            server.requests().len(),
            before,
            "no socket for refused username"
        );

        std::env::set_var("WISP_TEST_BASIC_USER", "alice");
        let error = runtime
            .execute("petstore__failRequest", b"{}")
            .expect_err("non-2xx fails");
        assert!(error.contains("HTTP 503"), "{error}");
        assert!(
            !error.contains("YWxpY2U6czNjcmV0OnBhc3M=") && !error.contains("s3cret"),
            "error never carries basic credentials: {error}"
        );
    }

    #[test]
    fn oauth2_client_credentials_token_is_fetched_cached_refreshed_and_never_leaks() {
        let counter = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let handler_counter = std::sync::Arc::clone(&counter);
        let server = ScriptedServer::start(move |method, target| {
            if method == "POST" && target == "/oauth/token" {
                let n = handler_counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                (
                    "200 OK".to_string(),
                    Some("application/json"),
                    format!(
                        r#"{{"access_token":"tok-{n}","token_type":"Bearer","expires_in":3600}}"#
                    ),
                )
            } else if method == "GET" && target.starts_with("/v1/items") {
                (
                    "200 OK".to_string(),
                    Some("application/json"),
                    r#"{"items":[],"nextCursor":"c2"}"#.to_string(),
                )
            } else {
                (
                    "404 Not Found".to_string(),
                    Some("text/plain"),
                    "missing".to_string(),
                )
            }
        });
        let project = TempProject::new("oauth");
        project.write_spec("cursor.openapi.json", CURSOR_SPEC);
        let base_url = format!("http://{}/v1", server.addr());
        let auth = format!(
            r#""auth":{{"type":"oauth2_client_credentials","token_url":"http://{}/oauth/token","client_id_env":"WISP_TEST_OAUTH_ID","client_secret_env":"WISP_TEST_OAUTH_SECRET","scope":"items read"}}"#,
            server.addr()
        );
        project.write_connection("items", &cursor_declaration(&base_url, &auth));
        let _removed_id = EnvGuard::remove("WISP_TEST_OAUTH_ID");
        let _removed_secret = EnvGuard::remove("WISP_TEST_OAUTH_SECRET");
        let (runtime, notices) = build_runtime(project.root(), None, &[]);
        assert!(!notices
            .iter()
            .any(|notice| notice.contains("client-secret")));

        let error = runtime
            .execute("items__listItems", b"{}")
            .expect_err("unset client id fails before any socket");
        assert!(
            error.contains("WISP_TEST_OAUTH_ID") && error.contains("unset"),
            "{error}"
        );
        assert!(
            server.requests().is_empty(),
            "no token request for unset env"
        );

        let _id = EnvGuard::set("WISP_TEST_OAUTH_ID", "client-id-1");
        let _secret = EnvGuard::set("WISP_TEST_OAUTH_SECRET", "client-secret-xyz");
        let error = runtime
            .execute("items__listItems", br#"{"bogus":1}"#)
            .expect_err("bad arguments fail before token fetch");
        assert!(error.contains("unknown field \"bogus\""), "{error}");
        assert!(
            server.requests().is_empty(),
            "argument refusal opens no socket, not even a token request"
        );

        let output = runtime
            .execute("items__listItems", b"{}")
            .expect("first oauth call succeeds");
        let shaped = provider::parse_json(&output).expect("shaped JSON");
        assert_eq!(
            shaped
                .get("body")
                .and_then(|body| body.get("nextCursor"))
                .and_then(JVal::as_str),
            Some("c2")
        );
        assert!(!String::from_utf8_lossy(&output).contains("tok-1"));
        assert!(!String::from_utf8_lossy(&output).contains("client-secret-xyz"));
        let requests = server.requests();
        assert_eq!(requests.len(), 2, "token + api call: {requests:?}");
        assert!(requests[0].starts_with("POST /oauth/token HTTP/1.1\r\n"));
        assert!(
            requests[0].contains("Content-Type: application/x-www-form-urlencoded\r\n"),
            "{}",
            requests[0]
        );
        assert!(
            requests[0]
                .ends_with("grant_type=client_credentials&client_id=client-id-1&client_secret=client-secret-xyz&scope=items%20read"),
            "{}",
            requests[0]
        );
        assert!(requests[1].starts_with("GET /v1/items HTTP/1.1\r\n"));
        assert!(
            requests[1].contains("Authorization: Bearer tok-1\r\n"),
            "{}",
            requests[1]
        );

        runtime
            .execute("items__listItems", b"{}")
            .expect("cached token call succeeds");
        let requests = server.requests();
        assert_eq!(requests.len(), 3, "token cached: {requests:?}");
        assert!(
            requests[2].contains("Authorization: Bearer tok-1\r\n"),
            "{}",
            requests[2]
        );
        let debug = format!("{runtime:?}");
        assert!(
            !debug.contains("tok-1") && !debug.contains("client-secret-xyz"),
            "Debug never carries tokens or secrets"
        );
    }

    #[test]
    fn oauth2_token_refreshes_on_expiry_and_endpoint_failures_are_clean() {
        let counter = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let handler_counter = std::sync::Arc::clone(&counter);
        let server = ScriptedServer::start(move |method, target| {
            if method == "POST" && target == "/oauth/token" {
                let n = handler_counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                (
                    "200 OK".to_string(),
                    Some("application/json"),
                    format!(r#"{{"access_token":"tok-{n}","expires_in":0.15}}"#),
                )
            } else if method == "GET" && target.starts_with("/v1/items") {
                (
                    "200 OK".to_string(),
                    Some("application/json"),
                    r#"{"items":[]}"#.to_string(),
                )
            } else {
                (
                    "404 Not Found".to_string(),
                    Some("text/plain"),
                    "missing".to_string(),
                )
            }
        });
        let project = TempProject::new("oauth-refresh");
        project.write_spec("cursor.openapi.json", CURSOR_SPEC);
        let base_url = format!("http://{}/v1", server.addr());
        let auth = format!(
            r#""auth":{{"type":"oauth2_client_credentials","token_url":"http://{}/oauth/token","client_id_env":"WISP_TEST_REFRESH_ID","client_secret_env":"WISP_TEST_REFRESH_SECRET","expiry_skew_ms":0}}"#,
            server.addr()
        );
        project.write_connection("items", &cursor_declaration(&base_url, &auth));
        let _id = EnvGuard::set("WISP_TEST_REFRESH_ID", "refresh-id");
        let _secret = EnvGuard::set("WISP_TEST_REFRESH_SECRET", "refresh-secret");
        let (runtime, _notices) = build_runtime(project.root(), None, &[]);
        runtime
            .execute("items__listItems", b"{}")
            .expect("first call");
        assert!(
            server.requests()[1].contains("Authorization: Bearer tok-1\r\n"),
            "{:?}",
            server.requests()
        );
        std::thread::sleep(Duration::from_millis(220));
        runtime
            .execute("items__listItems", b"{}")
            .expect("second call after expiry");
        let requests = server.requests();
        assert_eq!(
            requests.len(),
            4,
            "refetched token after expiry: {requests:?}"
        );
        assert!(requests[2].starts_with("POST /oauth/token HTTP/1.1\r\n"));
        assert!(requests[3].contains("Authorization: Bearer tok-2\r\n"));

        let failing = ScriptedServer::start(|method, target| {
            if method == "POST" && target == "/oauth/token" {
                (
                    "401 Unauthorized".to_string(),
                    Some("application/json"),
                    r#"{"error":"invalid_client"}"#.to_string(),
                )
            } else {
                (
                    "200 OK".to_string(),
                    Some("application/json"),
                    r#"{"items":[]}"#.to_string(),
                )
            }
        });
        let project = TempProject::new("oauth-fail");
        project.write_spec("cursor.openapi.json", CURSOR_SPEC);
        let base_url = format!("http://{}/v1", failing.addr());
        let auth = format!(
            r#""auth":{{"type":"oauth2_client_credentials","token_url":"http://{}/oauth/token","client_id_env":"WISP_TEST_FAIL_ID","client_secret_env":"WISP_TEST_FAIL_SECRET"}}"#,
            failing.addr()
        );
        project.write_connection("items", &cursor_declaration(&base_url, &auth));
        let _id = EnvGuard::set("WISP_TEST_FAIL_ID", "fail-id");
        let _secret = EnvGuard::set("WISP_TEST_FAIL_SECRET", "fail-secret");
        let (runtime, _notices) = build_runtime(project.root(), None, &[]);
        let error = runtime
            .execute("items__listItems", b"{}")
            .expect_err("token endpoint failure fails the call");
        assert!(
            error.contains("token endpoint returned HTTP 401") && error.contains("invalid_client"),
            "{error}"
        );
        assert!(
            !error.contains("fail-secret") && !error.contains("fail-id"),
            "errors never carry client credentials: {error}"
        );
        assert!(
            !format!("{runtime:?}").contains("fail-secret"),
            "Debug never carries client credentials"
        );
        let requests = failing.requests();
        assert_eq!(
            requests.len(),
            1,
            "no API call after token failure: {requests:?}"
        );
        assert!(requests[0].starts_with("POST /oauth/token HTTP/1.1\r\n"));

        let malformed = ScriptedServer::start(|method, target| {
            if method == "POST" && target == "/oauth/token" {
                (
                    "200 OK".to_string(),
                    Some("application/json"),
                    r#"{"token_type":"Bearer"}"#.to_string(),
                )
            } else {
                (
                    "200 OK".to_string(),
                    Some("application/json"),
                    r#"{"items":[]}"#.to_string(),
                )
            }
        });
        let project = TempProject::new("oauth-malformed");
        project.write_spec("cursor.openapi.json", CURSOR_SPEC);
        let base_url = format!("http://{}/v1", malformed.addr());
        let auth = format!(
            r#""auth":{{"type":"oauth2_client_credentials","token_url":"http://{}/oauth/token","client_id_env":"WISP_TEST_MALFORMED_ID","client_secret_env":"WISP_TEST_MALFORMED_SECRET"}}"#,
            malformed.addr()
        );
        project.write_connection("items", &cursor_declaration(&base_url, &auth));
        let _id = EnvGuard::set("WISP_TEST_MALFORMED_ID", "malformed-id");
        let _secret = EnvGuard::set("WISP_TEST_MALFORMED_SECRET", "malformed-secret");
        let (runtime, _notices) = build_runtime(project.root(), None, &[]);
        let error = runtime
            .execute("items__listItems", b"{}")
            .expect_err("malformed token response fails the call");
        assert!(error.contains("missing a string access_token"), "{error}");
        assert!(malformed.requests().len() == 1, "no API call");
    }

    #[test]
    fn response_mapping_projects_bodies_and_next_cursor_passes_through() {
        let server = ScriptedServer::start(|method, target| {
            if method == "GET" && target.starts_with("/v1/items") {
                (
                    "200 OK".to_string(),
                    Some("application/json"),
                    r#"{"id":"p1","name":"Rex","owner":{"name":"Ann","age":3},"nextCursor":"c2"}"#
                        .to_string(),
                )
            } else {
                (
                    "404 Not Found".to_string(),
                    Some("text/plain"),
                    "missing".to_string(),
                )
            }
        });
        let project = TempProject::new("response-map");
        project.write_spec("cursor.openapi.json", CURSOR_SPEC);
        let base_url = format!("http://{}/v1", server.addr());
        project.write_connection(
            "items",
            &cursor_declaration(
                &base_url,
                r#""response":{"pick":["id","owner.name","nextCursor"]}"#,
            ),
        );
        let (runtime, _notices) = build_runtime(project.root(), None, &[]);
        let output = runtime
            .execute("items__listItems", br#"{"limit":10,"cursor":"c1"}"#)
            .expect("mapped call succeeds");
        let shaped = provider::parse_json(&output).expect("shaped JSON");
        let body = shaped.get("body").expect("body");
        assert_eq!(body.get("id").and_then(JVal::as_str), Some("p1"));
        assert_eq!(body.get("nextCursor").and_then(JVal::as_str), Some("c2"));
        assert_eq!(
            body.get("owner")
                .and_then(|owner| owner.get("name"))
                .and_then(JVal::as_str),
            Some("Ann")
        );
        assert!(body.get("name").is_none(), "unpicked field dropped");
        assert!(
            body.get("owner")
                .and_then(|owner| owner.get("age"))
                .is_none(),
            "unpicked nested field dropped"
        );
        let requests = server.requests();
        assert_eq!(
            requests.len(),
            1,
            "nextCursor is pass-through, never auto-followed: {requests:?}"
        );
        assert!(
            requests[0].starts_with("GET /v1/items?limit=10&cursor=c1 HTTP/1.1\r\n"),
            "{}",
            requests[0]
        );

        let text_project = TempProject::new("response-map-text");
        text_project.write_spec_fixture();
        let fixture = FixtureServer::start();
        let base_url = format!("http://{}/v1", fixture.addr());
        text_project.write_connection(
            "petstore",
            &cursor_declaration(&base_url, r#""response":{"pick":["id"]}"#)
                .replace("cursor.openapi.json", "petstore.openapi.json"),
        );
        let (runtime, _notices) = build_runtime(text_project.root(), None, &[]);
        let error = runtime
            .execute("petstore__textRequest", b"{}")
            .expect_err("response mapping requires a JSON object body");
        assert!(error.contains("JSON object body"), "{error}");
    }
}
