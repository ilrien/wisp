//! Remote agents (`docs/design/remote-agents-v0.md`).
//!
//! Declaration parsing and validation for `defineRemoteAgent`-style remote
//! agents declared as header-only markdown assets under
//! `.wisp-chat/agents/<name>.md`, discovered beside local briefs. The client,
//! catalog exposure, and authority gate live in this module as well.

use provider::JVal;
use std::collections::BTreeSet;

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
    validate_remote_name(name).map_err(|reason| fail(reason))?;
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
    .map_err(|reason| fail(reason))?;
    let raw_url = required_string(pairs, "url").map_err(|reason| fail(reason))?;
    mcps::openapi::validate_base_url(&raw_url).map_err(|reason| fail(format!("url: {reason}")))?;
    let url = raw_url.trim_end_matches('/').to_string();
    let raw_description = required_string(pairs, "description").map_err(|reason| fail(reason))?;
    let description = raw_description.trim().to_string();
    let auth_env = optional_string(pairs, "auth_env").map_err(|reason| fail(reason))?;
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
        .map_err(|reason| fail(reason))?
        .unwrap_or_else(|| DEFAULT_PATH.to_string());
    let remote = RemoteAgent {
        url,
        description,
        auth_env,
        path,
        timeout_ms,
    };
    validate_remote_agent(&name, &remote)?;
    Ok(remote)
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
        assert!(error.contains("ftp"), "{error}");
    }
}
