//! Opt-in built-in `tool/web_search`: the operator-configured search
//! provider seam (`docs/design/web-tools-v0.md`).
//!
//! Disabled unless the user config enables `tools.builtins = web_search`.
//! Wisp ships no bundled search vendor client, no default endpoint, and
//! no paid or live calls in the gates: production uses the operator's
//! configured HTTP endpoint, and tests inject a fixture provider or a
//! loopback endpoint server. It runs through the same catalog,
//! hard-deny, approval, hook, and journal path as every host tool.

use crate::ssrf::{ParsedUrl, Resolver, SeenUrls, SystemResolver};
use crate::web_http::{self, ExchangeRequest};
use config::WebSettings;
use provider::esc;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

/// The optional built-in host tool shipped by this module.
pub(crate) const WEB_SEARCH_TOOL: &str = "tool/web_search";
/// The `tools.builtins` name that enables this capability.
pub(crate) const BUILTIN_NAME: &str = config::BUILTIN_WEB_SEARCH;
/// Provider-facing description; kept short because it rides every
/// request whenever the optional built-in is enabled.
pub(crate) const TOOL_DESCRIPTION: &str = "search the web through the operator-configured search endpoint; query is required, limit optionally caps results (1-10, default 5); returns JSON with query, limit, truncated and results carrying title, url and snippet";
/// Query bound in UTF-8 bytes.
pub(crate) const MAX_QUERY_BYTES: usize = 512;
/// Results returned when `limit` is omitted.
pub(crate) const DEFAULT_LIMIT: usize = 5;
/// Upper bound for `limit`.
pub(crate) const MAX_LIMIT: usize = 10;
/// Title bound in UTF-8 bytes; longer titles truncate and set `truncated`.
pub(crate) const MAX_TITLE_BYTES: usize = 300;
/// Result URL bound in bytes (same as the fetch URL allowlist).
pub(crate) const MAX_URL_BYTES: usize = 2048;
/// Snippet bound in UTF-8 bytes; longer snippets truncate and set `truncated`.
pub(crate) const MAX_SNIPPET_BYTES: usize = 1000;
/// Model-facing output cap in bytes.
pub(crate) const MAX_OUTPUT_BYTES: usize = 64 * 1024;
/// Provider response body cap in bytes (over refuses).
pub(crate) const MAX_RESPONSE_BYTES: usize = 256 * 1024;
/// Provider result array cap; more fails closed.
pub(crate) const MAX_PROVIDER_RESULTS: usize = 100;
/// Overall deadline for one configured-endpoint search call.
pub(crate) const SEARCH_DEADLINE: Duration = Duration::from_secs(10);
const USER_AGENT: &str = "wisp web_search";

/// A validated `tool/web_search` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SearchRequest {
    pub(crate) query: String,
    pub(crate) limit: usize,
}

/// One provider result before shaping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SearchResult {
    pub(crate) title: String,
    pub(crate) url: String,
    pub(crate) snippet: String,
}

/// The search provider seam: production talks to the operator's
/// configured endpoint; tests inject a fixture or loopback provider.
pub(crate) trait SearchProvider: std::fmt::Debug {
    fn search(&self, request: &SearchRequest) -> Result<Vec<SearchResult>, String>;
}

/// Parses and validates the tool's JSON arguments: `query` required,
/// optional `limit` 1..=10 (default 5).
pub(crate) fn parse_request(args: &[u8]) -> Result<SearchRequest, String> {
    let value =
        provider::parse_json(args).map_err(|_| "web_search requires a JSON object".to_string())?;
    let provider::JVal::Obj(fields) = value else {
        return Err("web_search requires a JSON object".to_string());
    };
    for (key, _) in &fields {
        if key != "query" && key != "limit" {
            return Err(format!("unknown field {key:?}"));
        }
    }
    let query = fields
        .iter()
        .rev()
        .find(|(key, _)| key == "query")
        .and_then(|(_, value)| value.as_str())
        .ok_or_else(|| "query must be a string".to_string())?;
    if query.trim().is_empty() {
        return Err("query must not be empty".to_string());
    }
    if query.len() > MAX_QUERY_BYTES {
        return Err(format!("query exceeds {MAX_QUERY_BYTES} bytes"));
    }
    if query.chars().any(char::is_control) {
        return Err("query contains a control character".to_string());
    }
    let limit = match fields.iter().rev().find(|(key, _)| key == "limit") {
        None => DEFAULT_LIMIT,
        Some((_, value)) => {
            let raw = value
                .as_u64()
                .ok_or_else(|| format!("limit must be an integer between 1 and {MAX_LIMIT}"))?;
            if raw == 0 || raw > MAX_LIMIT as u64 {
                return Err(format!("limit must be between 1 and {MAX_LIMIT}"));
            }
            raw as usize
        }
    };
    Ok(SearchRequest {
        query: query.to_string(),
        limit,
    })
}

/// Parses arguments, queries the provider, and shapes the bounded JSON
/// result the model reads.
pub(crate) fn run(args: &[u8], provider: &dyn SearchProvider) -> Result<String, String> {
    let request = parse_request(args)?;
    let results = provider.search(&request)?;
    shape_results(&request, &results)
}

fn truncate_utf8(text: &str, max: usize) -> (String, bool) {
    if text.len() <= max {
        return (text.to_string(), false);
    }
    let mut end = max;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    (text[..end].to_string(), true)
}

fn clean_field(value: &str, max: usize, truncated: &mut bool) -> String {
    let clean: String = value
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let (text, cut) = truncate_utf8(&clean, max);
    if cut {
        *truncated = true;
    }
    text
}

fn shape_results(request: &SearchRequest, results: &[SearchResult]) -> Result<String, String> {
    let mut truncated = results.len() > request.limit;
    let base = format!(
        "{{\"query\":{},\"limit\":{},\"truncated\":false,\"results\":[]}}",
        esc(&request.query),
        request.limit
    );
    let budget_used = base.len() + 1;
    let mut entries: Vec<String> = Vec::new();
    let mut used = 0usize;
    for result in results.iter().take(request.limit) {
        let parsed = ParsedUrl::parse(result.url.trim()).map_err(|reason| {
            format!("search provider returned an invalid result url: {reason}")
        })?;
        let url = parsed.canonical();
        if url.len() > MAX_URL_BYTES {
            return Err(format!("search result url exceeds {MAX_URL_BYTES} bytes"));
        }
        let title = clean_field(&result.title, MAX_TITLE_BYTES, &mut truncated);
        let snippet = clean_field(&result.snippet, MAX_SNIPPET_BYTES, &mut truncated);
        let entry = format!(
            "{{\"title\":{},\"url\":{},\"snippet\":{}}}",
            esc(&title),
            esc(&url),
            esc(&snippet)
        );
        let separator = if entries.is_empty() { 0 } else { 1 };
        if budget_used + used + separator + entry.len() > MAX_OUTPUT_BYTES {
            truncated = true;
            break;
        }
        used += separator + entry.len();
        entries.push(entry);
    }
    let output = format!(
        "{{\"query\":{},\"limit\":{},\"truncated\":{},\"results\":[{}]}}",
        esc(&request.query),
        request.limit,
        if truncated { "true" } else { "false" },
        entries.join(",")
    );
    if output.len() > MAX_OUTPUT_BYTES {
        return Err(format!(
            "web_search output exceeds {MAX_OUTPUT_BYTES} bytes"
        ));
    }
    Ok(output)
}

/// Records the shaped result's structured `.url` values in the session
/// seen-URL set (used only when `web.url_policy = seen-only`).
pub(crate) fn record_results(seen: &mut SeenUrls, output: &str) {
    let Ok(value) = provider::parse_json(output.as_bytes()) else {
        return;
    };
    let Some(provider::JVal::Arr(results)) = value.get("results") else {
        return;
    };
    for result in results {
        if let Some(url) = result.get("url").and_then(provider::JVal::as_str) {
            seen.record_url(url);
        }
    }
}

/// Builds the production provider from the user's web settings: a
/// configured endpoint is an [`HttpSearchProvider`]; no endpoint is the
/// clean-refusal [`UnconfiguredProvider`].
pub(crate) fn provider_from_settings(settings: &WebSettings) -> Box<dyn SearchProvider> {
    match &settings.search_endpoint {
        Some(endpoint) => Box::new(HttpSearchProvider {
            endpoint: endpoint.clone(),
            api_key_env: settings.search_api_key_env.clone(),
        }),
        None => Box::new(UnconfiguredProvider),
    }
}

#[derive(Debug)]
struct UnconfiguredProvider;

impl SearchProvider for UnconfiguredProvider {
    fn search(&self, _request: &SearchRequest) -> Result<Vec<SearchResult>, String> {
        Err(
            "web_search has no configured provider: set web.search_endpoint in the user config"
                .to_string(),
        )
    }
}

/// The operator-configured HTTP provider: POSTs JSON to the endpoint
/// with an optional bearer token read from the named environment
/// variable at call time. The endpoint is operator config, not model
/// input, so loopback is allowed; redirects are never followed.
#[derive(Debug)]
pub(crate) struct HttpSearchProvider {
    endpoint: String,
    api_key_env: Option<String>,
}

impl SearchProvider for HttpSearchProvider {
    fn search(&self, request: &SearchRequest) -> Result<Vec<SearchResult>, String> {
        let endpoint = ParsedUrl::parse(&self.endpoint)
            .map_err(|reason| format!("web.search_endpoint is invalid: {reason}"))?;
        let deadline = Instant::now() + SEARCH_DEADLINE;
        let addrs: Vec<SocketAddr> = if let Some(ip) = endpoint.literal_ip() {
            vec![SocketAddr::new(ip, endpoint.port)]
        } else {
            let resolver = SystemResolver;
            resolver
                .resolve(&endpoint.host, endpoint.port, deadline)
                .map_err(|reason| format!("web_search endpoint resolution failed: {reason}"))?
        };
        let auth_header = match &self.api_key_env {
            Some(name) => {
                let value = std::env::var(name).map_err(|_| {
                    format!("web_search credential environment variable {name} is unset or empty")
                })?;
                if value.trim().is_empty() {
                    return Err(format!(
                        "web_search credential environment variable {name} is unset or empty"
                    ));
                }
                Some(format!("Bearer {value}"))
            }
            None => None,
        };
        let body = format!(
            "{{\"query\":{},\"limit\":{}}}",
            esc(&request.query),
            request.limit
        );
        let host_header = endpoint.host_header();
        let mut headers: Vec<(&str, &str)> = vec![("Accept", "application/json")];
        if let Some(header) = auth_header.as_deref() {
            headers.push(("Authorization", header));
        }
        let response = web_http::exchange(&ExchangeRequest {
            method: "POST",
            scheme: &endpoint.scheme,
            tls_name: &endpoint.host,
            host_header: &host_header,
            path: &endpoint.path,
            user_agent: USER_AGENT,
            addrs: &addrs,
            headers: &headers,
            body: Some(body.as_bytes()),
            content_type: None,
            max_body: MAX_RESPONSE_BYTES,
            truncate_body: false,
            deadline,
        })
        .map_err(|reason| format!("web_search endpoint failed: {reason}"))?;
        let status = response.head.status;
        if (300..400).contains(&status) {
            return Err(format!(
                "web_search endpoint returned HTTP {status} redirect; redirects are not followed"
            ));
        }
        if !(200..300).contains(&status) {
            return Err(format!("web_search endpoint returned HTTP {status}"));
        }
        parse_provider_response(&response.body)
    }
}

fn parse_provider_response(body: &[u8]) -> Result<Vec<SearchResult>, String> {
    let value = provider::parse_json(body)
        .map_err(|error| format!("web_search provider response is not JSON: {error}"))?;
    let provider::JVal::Obj(_) = &value else {
        return Err("web_search provider response must be a JSON object".to_string());
    };
    let Some(results_value) = value.get("results") else {
        return Err("web_search provider response has no results array".to_string());
    };
    let provider::JVal::Arr(items) = results_value else {
        return Err("web_search provider results must be an array".to_string());
    };
    if items.len() > MAX_PROVIDER_RESULTS {
        return Err(format!(
            "web_search provider returned more than {MAX_PROVIDER_RESULTS} results"
        ));
    }
    let mut results = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let provider::JVal::Obj(_) = item else {
            return Err(format!(
                "web_search provider result {index} must be an object"
            ));
        };
        let url = item
            .get("url")
            .and_then(provider::JVal::as_str)
            .filter(|url| !url.trim().is_empty())
            .ok_or_else(|| format!("web_search provider result {index} has no url string"))?;
        let title = optional_string(item, "title", index)?;
        let snippet = optional_string(item, "snippet", index)?;
        results.push(SearchResult {
            title,
            url: url.to_string(),
            snippet,
        });
    }
    Ok(results)
}

fn optional_string(item: &provider::JVal, field: &str, index: usize) -> Result<String, String> {
    match item.get(field) {
        None | Some(provider::JVal::Null) => Ok(String::new()),
        Some(provider::JVal::Str(text)) => Ok(text.clone()),
        Some(_) => Err(format!(
            "web_search provider result {index} field {field} must be a string"
        )),
    }
}

/// Test-only offline fixture provider: returns scripted results or a
/// scripted error and records every `(query, limit)` call. Compiles only
/// in test builds; shipped binaries use the configured endpoint.
#[cfg(test)]
#[derive(Debug, Default)]
pub(crate) struct FixtureSearchProvider {
    results: Vec<SearchResult>,
    error: Option<String>,
    calls: std::cell::RefCell<Vec<(String, usize)>>,
}

#[cfg(test)]
impl FixtureSearchProvider {
    pub(crate) fn new(results: Vec<SearchResult>) -> Self {
        Self {
            results,
            error: None,
            calls: std::cell::RefCell::new(Vec::new()),
        }
    }

    pub(crate) fn failing(reason: &str) -> Self {
        Self {
            results: Vec::new(),
            error: Some(reason.to_string()),
            calls: std::cell::RefCell::new(Vec::new()),
        }
    }

    pub(crate) fn calls(&self) -> Vec<(String, usize)> {
        self.calls.borrow().clone()
    }
}

#[cfg(test)]
impl SearchProvider for FixtureSearchProvider {
    fn search(&self, request: &SearchRequest) -> Result<Vec<SearchResult>, String> {
        self.calls
            .borrow_mut()
            .push((request.query.clone(), request.limit));
        if let Some(reason) = &self.error {
            return Err(reason.clone());
        }
        Ok(self.results.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread;

    fn result(title: &str, url: &str, snippet: &str) -> SearchResult {
        SearchResult {
            title: title.to_string(),
            url: url.to_string(),
            snippet: snippet.to_string(),
        }
    }

    struct EndpointServer {
        addr: SocketAddr,
        requests: Arc<Mutex<Vec<String>>>,
        connections: Arc<AtomicUsize>,
        handle: Option<thread::JoinHandle<()>>,
    }

    impl EndpointServer {
        fn start(response: Vec<u8>) -> Self {
            let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind endpoint fixture");
            let addr = listener.local_addr().expect("endpoint address");
            listener
                .set_nonblocking(true)
                .expect("nonblocking endpoint listener");
            let requests: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
            let connections = Arc::new(AtomicUsize::new(0));
            let recorded = Arc::clone(&requests);
            let counter = Arc::clone(&connections);
            let handle = thread::spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(15);
                while Instant::now() < deadline {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            counter.fetch_add(1, Ordering::SeqCst);
                            let recorded = Arc::clone(&recorded);
                            let response = response.clone();
                            thread::spawn(move || {
                                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                                let mut raw = Vec::new();
                                let mut buffer = [0u8; 4096];
                                loop {
                                    match stream.read(&mut buffer) {
                                        Ok(0) => break,
                                        Ok(count) => {
                                            raw.extend_from_slice(&buffer[..count]);
                                            if let Some(split) = raw
                                                .windows(4)
                                                .position(|window| window == b"\r\n\r\n")
                                            {
                                                let head_end = split + 4;
                                                let head =
                                                    String::from_utf8_lossy(&raw[..head_end]);
                                                let length = head
                                                    .lines()
                                                    .find_map(|line| {
                                                        let lower = line.to_ascii_lowercase();
                                                        lower
                                                            .strip_prefix("content-length:")
                                                            .and_then(|value| {
                                                                value.trim().parse::<usize>().ok()
                                                            })
                                                    })
                                                    .unwrap_or(0);
                                                while raw.len() < head_end + length {
                                                    match stream.read(&mut buffer) {
                                                        Ok(0) => break,
                                                        Ok(count) => {
                                                            raw.extend_from_slice(&buffer[..count])
                                                        }
                                                        Err(_) => break,
                                                    }
                                                }
                                                break;
                                            }
                                        }
                                        Err(_) => break,
                                    }
                                }
                                recorded
                                    .lock()
                                    .expect("requests lock")
                                    .push(String::from_utf8_lossy(&raw).into_owned());
                                let _ = stream.write_all(&response);
                                let _ = stream.flush();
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
                connections,
                handle: Some(handle),
            }
        }

        fn endpoint(&self) -> String {
            format!("http://{}/search", self.addr)
        }

        fn requests(&self) -> Vec<String> {
            self.requests.lock().expect("requests lock").clone()
        }

        fn connections(&self) -> usize {
            self.connections.load(Ordering::SeqCst)
        }
    }

    impl Drop for EndpointServer {
        fn drop(&mut self) {
            if let Some(handle) = self.handle.take() {
                // The accept loop is bounded by its own 15s deadline; a
                // short shutdown wait is enough for gate tests.
                let _ = handle;
            }
        }
    }

    fn response(body: &str, status: &str) -> Vec<u8> {
        format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .into_bytes()
    }

    #[test]
    fn request_parsing_enforces_bounds() {
        let defaulted = parse_request(br#"{"query":"wisp parity"}"#).expect("parses");
        assert_eq!(defaulted.query, "wisp parity");
        assert_eq!(defaulted.limit, DEFAULT_LIMIT);
        let limited = parse_request(br#"{"query":"wisp","limit":2}"#).expect("parses");
        assert_eq!(limited.limit, 2);
        assert!(parse_request(br#"{"query":"q","extra":1}"#)
            .expect_err("unknown field")
            .contains("extra"));
        assert!(parse_request(br#"{"limit":2}"#)
            .expect_err("missing query")
            .contains("query"));
        assert!(parse_request(br#"{"query":"   "}"#)
            .expect_err("blank query")
            .contains("empty"));
        let long = format!("{{\"query\":\"{}\"}}", "q".repeat(MAX_QUERY_BYTES + 1));
        assert!(parse_request(long.as_bytes())
            .expect_err("oversize query")
            .contains("exceeds"));
        assert!(parse_request(br#"{"query":"q\nline"}"#)
            .expect_err("control character")
            .contains("control"));
        assert!(parse_request(br#"{"query":"q","limit":0}"#)
            .expect_err("zero limit")
            .contains("between 1 and"));
        assert!(parse_request(br#"{"query":"q","limit":11}"#)
            .expect_err("oversize limit")
            .contains("between 1 and"));
        assert!(parse_request(br#"{"query":"q","limit":"2"}"#)
            .expect_err("string limit")
            .contains("integer"));
    }

    #[test]
    fn fixture_provider_shapes_and_bounds_results() {
        let provider = FixtureSearchProvider::new(vec![
            result("First", "https://EXAMPLE.com:443/a", "snippet one"),
            result(
                &"T".repeat(MAX_TITLE_BYTES + 50),
                "http://example.com/b",
                &"S".repeat(MAX_SNIPPET_BYTES + 50),
            ),
            result("Third", "https://example.com/c", "dropped by limit"),
        ]);
        let output =
            run(br#"{"query":"wisp","limit":2}"#, &provider).expect("fixture search shapes");
        let parsed = provider::parse_json(output.as_bytes()).expect("output JSON");
        assert_eq!(
            parsed.get("query").and_then(provider::JVal::as_str),
            Some("wisp")
        );
        assert_eq!(
            parsed.get("limit").and_then(provider::JVal::as_u64),
            Some(2)
        );
        assert!(matches!(
            parsed.get("truncated"),
            Some(provider::JVal::Bool(true))
        ));
        let Some(provider::JVal::Arr(results)) = parsed.get("results") else {
            panic!("results array");
        };
        assert_eq!(results.len(), 2, "limit drops the third result");
        assert_eq!(
            results[0].get("url").and_then(provider::JVal::as_str),
            Some("https://example.com/a")
        );
        assert_eq!(
            results[1]
                .get("title")
                .and_then(provider::JVal::as_str)
                .map(str::len),
            Some(MAX_TITLE_BYTES)
        );
        assert_eq!(
            results[1]
                .get("snippet")
                .and_then(provider::JVal::as_str)
                .map(str::len),
            Some(MAX_SNIPPET_BYTES)
        );
        assert!(output.len() <= MAX_OUTPUT_BYTES);
        assert_eq!(provider.calls(), vec![("wisp".to_string(), 2)]);

        let failing = FixtureSearchProvider::failing("provider unavailable");
        let error = run(br#"{"query":"wisp"}"#, &failing).expect_err("provider error");
        assert!(error.contains("provider unavailable"), "{error}");

        let bad_url = FixtureSearchProvider::new(vec![result("Bad", "file:///etc/passwd", "")]);
        let error = run(br#"{"query":"wisp"}"#, &bad_url).expect_err("invalid url");
        assert!(error.contains("invalid result url"), "{error}");

        let mut seen = SeenUrls::default();
        record_results(&mut seen, &output);
        let first = ParsedUrl::parse("https://example.com/a").expect("url");
        let second = ParsedUrl::parse("http://example.com/b").expect("url");
        let third = ParsedUrl::parse("https://example.com/c").expect("url");
        assert!(seen.contains(&first));
        assert!(seen.contains(&second));
        assert!(!seen.contains(&third), "dropped results are not recorded");
    }

    #[test]
    fn missing_provider_refuses_cleanly_without_dialing() {
        let provider = provider_from_settings(&WebSettings::default());
        let error = run(br#"{"query":"wisp"}"#, provider.as_ref()).expect_err("no provider");
        assert!(error.contains("web.search_endpoint"), "{error}");
        assert!(error.contains("no configured provider"), "{error}");
    }

    #[test]
    fn configured_endpoint_posts_json_and_sends_optional_bearer() {
        let body = r#"{"results":[{"url":"https://example.com/a","title":"A","snippet":"alpha","extra":true},{"title":"No URL"}],"extra":"ignored"}"#;
        let body = body.replace(",{\"title\":\"No URL\"}", "");
        let server = EndpointServer::start(response(&body, "200 OK"));
        let env_name = format!("WISP_TEST_SEARCH_KEY_{}", std::process::id());
        std::env::set_var(&env_name, "test-key-value");
        let settings = WebSettings {
            search_endpoint: Some(server.endpoint()),
            search_api_key_env: Some(env_name.clone()),
            ..WebSettings::default()
        };
        let provider = provider_from_settings(&settings);
        let output = run(br#"{"query":"wisp parity","limit":3}"#, provider.as_ref())
            .expect("configured endpoint search");
        std::env::remove_var(&env_name);

        let parsed = provider::parse_json(output.as_bytes()).expect("output JSON");
        assert_eq!(
            parsed.get("results").and_then(|results| match results {
                provider::JVal::Arr(items) => Some(items.len()),
                _ => None,
            }),
            Some(1)
        );
        let requests = server.requests();
        assert_eq!(requests.len(), 1);
        assert!(
            requests[0].starts_with("POST /search HTTP/1.1\r\n"),
            "{}",
            requests[0]
        );
        assert!(
            requests[0].contains("User-Agent: wisp web_search\r\n"),
            "{}",
            requests[0]
        );
        assert!(
            requests[0].contains("Authorization: Bearer test-key-value\r\n"),
            "{}",
            requests[0]
        );
        assert!(
            requests[0].ends_with("{\"query\":\"wisp parity\",\"limit\":3}"),
            "{}",
            requests[0]
        );
        let mut seen = SeenUrls::default();
        record_results(&mut seen, &output);
        assert!(seen.contains(&ParsedUrl::parse("https://example.com/a").expect("url")));

        let missing_env = WebSettings {
            search_endpoint: Some(server.endpoint()),
            search_api_key_env: Some(format!("WISP_TEST_MISSING_KEY_{}", std::process::id())),
            ..WebSettings::default()
        };
        let before = server.connections();
        let error = run(
            br#"{"query":"wisp"}"#,
            provider_from_settings(&missing_env).as_ref(),
        )
        .expect_err("missing credential env");
        assert!(error.contains("unset or empty"), "{error}");
        assert_eq!(
            server.connections(),
            before,
            "missing credential refuses before any socket opens"
        );
    }

    #[test]
    fn configured_endpoint_refuses_redirects_errors_and_malformed_responses() {
        let redirect_server = EndpointServer::start(
            b"HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:9/elsewhere\r\nContent-Length: 0\r\n\r\n"
                .to_vec(),
        );
        let settings = WebSettings {
            search_endpoint: Some(redirect_server.endpoint()),
            ..WebSettings::default()
        };
        let error = run(
            br#"{"query":"wisp"}"#,
            provider_from_settings(&settings).as_ref(),
        )
        .expect_err("redirect refused");
        assert!(error.contains("redirect"), "{error}");
        assert!(error.contains("not followed"), "{error}");
        assert_eq!(redirect_server.requests().len(), 1);

        let error_server = EndpointServer::start(response("{}", "500 Internal Server Error"));
        let settings = WebSettings {
            search_endpoint: Some(error_server.endpoint()),
            ..WebSettings::default()
        };
        let error = run(
            br#"{"query":"wisp"}"#,
            provider_from_settings(&settings).as_ref(),
        )
        .expect_err("non-2xx refused");
        assert!(error.contains("HTTP 500"), "{error}");

        let malformed_server = EndpointServer::start(response("not json", "200 OK"));
        let settings = WebSettings {
            search_endpoint: Some(malformed_server.endpoint()),
            ..WebSettings::default()
        };
        let error = run(
            br#"{"query":"wisp"}"#,
            provider_from_settings(&settings).as_ref(),
        )
        .expect_err("malformed response");
        assert!(error.contains("not JSON"), "{error}");

        let missing_results = EndpointServer::start(response("{}", "200 OK"));
        let settings = WebSettings {
            search_endpoint: Some(missing_results.endpoint()),
            ..WebSettings::default()
        };
        let error = run(
            br#"{"query":"wisp"}"#,
            provider_from_settings(&settings).as_ref(),
        )
        .expect_err("missing results");
        assert!(error.contains("no results array"), "{error}");

        let mut too_many = String::from("{\"results\":[");
        for index in 0..=MAX_PROVIDER_RESULTS {
            if index > 0 {
                too_many.push(',');
            }
            too_many.push_str(&format!("{{\"url\":\"https://example.com/{index}\"}}"));
        }
        too_many.push_str("]}");
        let too_many_server = EndpointServer::start(response(&too_many, "200 OK"));
        let settings = WebSettings {
            search_endpoint: Some(too_many_server.endpoint()),
            ..WebSettings::default()
        };
        let error = run(
            br#"{"query":"wisp"}"#,
            provider_from_settings(&settings).as_ref(),
        )
        .expect_err("too many results");
        assert!(error.contains("more than"), "{error}");
    }
}
