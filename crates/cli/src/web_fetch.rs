//! Opt-in built-in `tool/web_fetch`: the SSRF-guarded, text-only HTTP
//! fetch (`docs/design/web-tools-v0.md`).
//!
//! Disabled unless the user config enables `tools.builtins = web_fetch`.
//! It runs through the same catalog, hard-deny, approval, hook, and
//! journal path as every host tool. The guard is defense-in-depth for
//! this tool's own requests, not a sandbox: other tools keep ambient
//! user authority.

use crate::ssrf::{self, ParsedUrl, SeenUrls, SsrfGuard, SystemResolver};
use crate::web_http::{self, ExchangeRequest, ExchangeResponse, ResponseHead};
use config::{WebSettings, WebUrlPolicy};
use provider::esc;
use std::time::{Duration, Instant};

/// The optional built-in host tool shipped by this module.
pub(crate) const WEB_FETCH_TOOL: &str = "tool/web_fetch";
/// The `tools.builtins` name that enables this capability.
pub(crate) const BUILTIN_NAME: &str = config::BUILTIN_WEB_FETCH;
/// Provider-facing description; kept short because it rides every
/// request whenever the optional built-in is enabled.
pub(crate) const TOOL_DESCRIPTION: &str = "fetch one http or https URL through the guarded text-only client; follows up to 10 redirects with SSRF checks on every hop; returns JSON with url, final_url, status, content_type, truncated and text for 2xx, or plain text with the HTTP status and body for non-success responses; binary, compressed, and non-UTF-8 bodies are refused";
/// Redirect hops followed before refusing.
pub(crate) const MAX_REDIRECTS: usize = 10;
/// Overall deadline for one fetch, covering DNS, connect, TLS, and all hops.
pub(crate) const FETCH_DEADLINE: Duration = Duration::from_secs(15);
/// Raw response body read cap; an oversize body is cut and marked truncated.
pub(crate) const MAX_BODY_BYTES: usize = 256 * 1024;
/// Extracted text cap in UTF-8 bytes; cutting the text marks truncated.
pub(crate) const MAX_TEXT_BYTES: usize = 64 * 1024;
const USER_AGENT: &str = "wisp web_fetch";
const ACCEPT: &str = "text/html, text/plain;q=0.9, */*;q=0.1";

/// Parses and validates the tool's JSON arguments: one `url` string.
pub(crate) fn parse_args(args: &[u8]) -> Result<String, String> {
    let value =
        provider::parse_json(args).map_err(|_| "web_fetch requires a JSON object".to_string())?;
    let provider::JVal::Obj(fields) = value else {
        return Err("web_fetch requires a JSON object".to_string());
    };
    for (key, _) in &fields {
        if key != "url" {
            return Err(format!("unknown field {key:?}"));
        }
    }
    let url = fields
        .iter()
        .rev()
        .find(|(key, _)| key == "url")
        .and_then(|(_, value)| value.as_str())
        .ok_or_else(|| "url must be a string".to_string())?;
    if url.trim().is_empty() {
        return Err("url must not be empty".to_string());
    }
    if url.len() > ssrf::MAX_URL_BYTES {
        return Err(format!("url exceeds {} bytes", ssrf::MAX_URL_BYTES));
    }
    Ok(url.to_string())
}

/// Production entry point used by the host executor: parses the call
/// arguments, builds the system-resolver guard, and fetches.
pub(crate) fn run(
    args: &[u8],
    settings: &WebSettings,
    seen: &SeenUrls,
    should_stop: &mut dyn FnMut() -> bool,
) -> Result<String, String> {
    let raw = parse_args(args)?;
    let resolver = SystemResolver;
    let guard = SsrfGuard::new(&resolver);
    let deadline = Instant::now() + FETCH_DEADLINE;
    fetch_url(
        &raw,
        &settings.url_policy,
        seen,
        &guard,
        deadline,
        should_stop,
    )
}

/// Fetches one URL under the guard and optional seen-URL policy. Unit
/// tests call this directly with a test-only loopback guard.
pub(crate) fn fetch_url(
    raw_url: &str,
    url_policy: &WebUrlPolicy,
    seen: &SeenUrls,
    guard: &SsrfGuard<'_>,
    deadline: Instant,
    should_stop: &mut dyn FnMut() -> bool,
) -> Result<String, String> {
    let requested = raw_url.to_string();
    let mut current = ParsedUrl::parse(raw_url)?;
    check_seen(&current, url_policy, seen)?;
    let mut redirects = 0usize;
    loop {
        if Instant::now() >= deadline {
            return Err("request timed out".to_string());
        }
        if should_stop() {
            return Err("web_fetch cancelled".to_string());
        }
        let admitted = guard.admit_parsed(&current, deadline)?;
        let host_header = current.host_header();
        let response = web_http::exchange(&ExchangeRequest {
            method: "GET",
            scheme: &current.scheme,
            tls_name: &current.host,
            host_header: &host_header,
            path: &current.path,
            user_agent: USER_AGENT,
            addrs: &admitted.addrs,
            headers: &[("Accept", ACCEPT), ("Accept-Encoding", "identity")],
            body: None,
            content_type: None,
            max_body: MAX_BODY_BYTES,
            truncate_body: true,
            deadline,
        })?;
        if should_stop() {
            return Err("web_fetch cancelled".to_string());
        }
        let status = response.head.status;
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            if let Some(location) = response.head.header("location") {
                if redirects >= MAX_REDIRECTS {
                    return Err(format!("web_fetch exceeded {MAX_REDIRECTS} redirects"));
                }
                redirects += 1;
                let next = ssrf::join_url(&current, location)?;
                check_seen(&next, url_policy, seen)?;
                current = next;
                continue;
            }
        }
        return format_response(&requested, &current, &response);
    }
}

fn check_seen(url: &ParsedUrl, policy: &WebUrlPolicy, seen: &SeenUrls) -> Result<(), String> {
    if matches!(policy, WebUrlPolicy::SeenOnly) && !seen.contains(url) {
        return Err(format!(
            "web_fetch refuses url not in the seen-URL set (web.url_policy = seen-only): {}",
            url.canonical()
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BodyKind {
    Text,
    Html,
}

fn media_type(head: &ResponseHead) -> String {
    match head.header("content-type") {
        None => "text/plain".to_string(),
        Some(raw) => {
            let media = raw
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            if media.is_empty() {
                "text/plain".to_string()
            } else {
                media
            }
        }
    }
}

fn classify_media(media: &str) -> Option<BodyKind> {
    if media == "text/html" || media == "application/xhtml+xml" {
        return Some(BodyKind::Html);
    }
    if media.starts_with("text/")
        || matches!(
            media,
            "application/json"
                | "application/xml"
                | "application/javascript"
                | "application/ld+json"
                | "application/x-ndjson"
        )
    {
        return Some(BodyKind::Text);
    }
    None
}

fn charset_supported(head: &ResponseHead) -> Result<(), String> {
    let Some(raw) = head.header("content-type") else {
        return Ok(());
    };
    for param in raw.split(';').skip(1) {
        let Some((name, value)) = param.split_once('=') else {
            continue;
        };
        if name.trim().eq_ignore_ascii_case("charset") {
            let charset = value.trim().trim_matches('"').to_ascii_lowercase();
            if !charset.is_empty()
                && charset != "utf-8"
                && charset != "utf8"
                && charset != "us-ascii"
            {
                return Err(format!(
                    "web_fetch refuses charset {charset:?}: UTF-8 is the only supported charset"
                ));
            }
        }
    }
    Ok(())
}

fn content_encoding_identity(head: &ResponseHead) -> Result<(), String> {
    for (name, value) in &head.headers {
        if name.eq_ignore_ascii_case("content-encoding") {
            let encoding = value.trim().to_ascii_lowercase();
            if !encoding.is_empty() && encoding != "identity" {
                return Err(format!(
                    "web_fetch refuses content-encoding {encoding:?}: no decompressor ships; only identity is supported"
                ));
            }
        }
    }
    Ok(())
}

fn format_response(
    requested: &str,
    final_url: &ParsedUrl,
    response: &ExchangeResponse,
) -> Result<String, String> {
    let status = response.head.status;
    let media = media_type(&response.head);
    let kind = classify_media(&media);
    if !(200..300).contains(&status) {
        let mut out = format!("HTTP {status}");
        if let Some(kind) = kind {
            if charset_supported(&response.head).is_ok()
                && content_encoding_identity(&response.head).is_ok()
            {
                if let Ok(raw_text) = std::str::from_utf8(&response.body) {
                    let extracted = extract_text(kind, raw_text);
                    let (bounded, _) = truncate_text(&extracted, MAX_TEXT_BYTES);
                    if !bounded.is_empty() {
                        out.push_str("\n\n");
                        out.push_str(&bounded);
                    }
                }
            }
        }
        return Ok(out);
    }
    let kind = kind.ok_or_else(|| {
        format!("unsupported content type {media:?}: web_fetch returns text only")
    })?;
    charset_supported(&response.head)?;
    content_encoding_identity(&response.head)?;
    let raw_text = std::str::from_utf8(&response.body)
        .map_err(|_| "response body is not valid UTF-8".to_string())?;
    let extracted = extract_text(kind, raw_text);
    let (text, text_cut) = truncate_text(&extracted, MAX_TEXT_BYTES);
    let truncated = response.truncated || text_cut;
    Ok(format!(
        "{{\"url\":{},\"final_url\":{},\"status\":{},\"content_type\":{},\"truncated\":{},\"text\":{}}}",
        esc(requested),
        esc(&final_url.canonical()),
        status,
        esc(&media),
        if truncated { "true" } else { "false" },
        esc(&text)
    ))
}

fn extract_text(kind: BodyKind, raw: &str) -> String {
    match kind {
        BodyKind::Html => html_to_text(raw),
        BodyKind::Text => sanitize_plain_text(raw),
    }
}

fn sanitize_plain_text(raw: &str) -> String {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let mut out = String::with_capacity(normalized.len());
    for ch in normalized.chars() {
        if ch == '\n' || ch == '\t' || !ch.is_control() {
            out.push(ch);
        } else {
            out.push(' ');
        }
    }
    out
}

fn truncate_text(text: &str, max: usize) -> (String, bool) {
    if text.len() <= max {
        return (text.to_string(), false);
    }
    let mut end = max;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    (text[..end].to_string(), true)
}

/// Deterministic HTML-to-text: drops comments, scripts, styles, and
/// noscript blocks; turns block/line-break tags into newlines; strips
/// remaining tags; decodes common named and numeric entities; normalizes
/// whitespace and controls. No DOM, CSS, or JavaScript runs.
pub(crate) fn html_to_text(html: &str) -> String {
    let mut raw = String::with_capacity(html.len());
    let bytes = html.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] != b'<' {
            let next = bytes[index..]
                .iter()
                .position(|byte| *byte == b'<')
                .map(|offset| index + offset)
                .unwrap_or(bytes.len());
            decode_entities_into(&html[index..next], &mut raw);
            index = next;
            continue;
        }
        if html[index..].starts_with("<!--") {
            match html[index + 4..].find("-->") {
                Some(end) => index = index + 4 + end + 3,
                None => break,
            }
            continue;
        }
        let Some(close_offset) = html[index..].find('>') else {
            break;
        };
        let tag_body = &html[index + 1..index + close_offset];
        index = index + close_offset + 1;
        let trimmed = tag_body.trim_start();
        let (closing, rest) = match trimmed.strip_prefix('/') {
            Some(rest) => (true, rest),
            None => (false, trimmed),
        };
        let rest = rest.trim_start();
        let name_len = rest
            .bytes()
            .take_while(|byte| byte.is_ascii_alphanumeric())
            .count();
        let name = rest[..name_len].to_ascii_lowercase();
        if matches!(name.as_str(), "script" | "style" | "noscript") && !closing {
            let needle = format!("</{name}");
            match find_ascii_case_insensitive(&html[index..], &needle) {
                Some(offset) => {
                    let after = index + offset + needle.len();
                    match html[after..].find('>') {
                        Some(gt) => index = after + gt + 1,
                        None => break,
                    }
                }
                None => break,
            }
            continue;
        }
        if is_block_tag(&name) {
            raw.push('\n');
        }
    }
    normalize_text(&raw)
}

fn find_ascii_case_insensitive(haystack: &str, needle: &str) -> Option<usize> {
    let hay = haystack.as_bytes();
    let needle = needle.as_bytes();
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    (0..=hay.len() - needle.len())
        .find(|start| hay[*start..*start + needle.len()].eq_ignore_ascii_case(needle))
}

fn is_block_tag(name: &str) -> bool {
    matches!(
        name,
        "p" | "div"
            | "li"
            | "tr"
            | "br"
            | "hr"
            | "pre"
            | "blockquote"
            | "section"
            | "article"
            | "header"
            | "footer"
            | "table"
            | "ul"
            | "ol"
            | "dt"
            | "dd"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
    )
}

fn decode_entities_into(text: &str, out: &mut String) {
    let bytes = text.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'&' {
            if let Some(relative) = bytes[index + 1..].iter().take(10).position(|b| *b == b';') {
                let semi = index + 1 + relative;
                let entity = &text[index + 1..semi];
                if let Some(decoded) = decode_entity(entity) {
                    out.push_str(&decoded);
                    index = semi + 1;
                    continue;
                }
            }
        }
        match text[index..].chars().next() {
            Some(ch) => {
                out.push(ch);
                index += ch.len_utf8();
            }
            None => break,
        }
    }
}

fn decode_entity(entity: &str) -> Option<String> {
    match entity {
        "amp" => Some("&".to_string()),
        "lt" => Some("<".to_string()),
        "gt" => Some(">".to_string()),
        "quot" => Some("\"".to_string()),
        "apos" => Some("'".to_string()),
        "nbsp" => Some(" ".to_string()),
        _ => {
            let code = if let Some(hex) = entity
                .strip_prefix("#x")
                .or_else(|| entity.strip_prefix("#X"))
            {
                u32::from_str_radix(hex, 16).ok()?
            } else {
                let decimal = entity.strip_prefix('#')?;
                decimal.parse::<u32>().ok()?
            };
            if code == 0 {
                return None;
            }
            char::from_u32(code)
                .filter(|ch| !ch.is_control() || matches!(ch, '\n' | '\t'))
                .map(|ch| ch.to_string())
        }
    }
}

fn normalize_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut pending_space = false;
    let mut newlines = 0usize;
    for ch in raw.chars() {
        match ch {
            '\r' => {}
            '\n' => {
                pending_space = false;
                newlines += 1;
                if newlines <= 2 {
                    out.push('\n');
                }
            }
            ' ' | '\t' | '\u{00a0}' => {
                pending_space = true;
            }
            ch if ch.is_control() => {
                pending_space = true;
            }
            ch => {
                if pending_space {
                    if !out.is_empty() && !out.ends_with('\n') {
                        out.push(' ');
                    }
                    pending_space = false;
                }
                newlines = 0;
                out.push(ch);
            }
        }
    }
    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ssrf::FixedResolver;
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpListener};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread::{self, JoinHandle};

    struct TestServer {
        addr: SocketAddr,
        requests: Arc<Mutex<Vec<String>>>,
        connections: Arc<AtomicUsize>,
        stop: Arc<AtomicBool>,
        handle: Option<JoinHandle<()>>,
    }

    impl TestServer {
        fn start(route: impl Fn(&str) -> Vec<u8> + Send + Sync + 'static) -> Self {
            let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind fixture");
            let addr = listener.local_addr().expect("fixture address");
            listener
                .set_nonblocking(true)
                .expect("nonblocking fixture listener");
            let requests: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
            let connections = Arc::new(AtomicUsize::new(0));
            let stop = Arc::new(AtomicBool::new(false));
            let route: Arc<dyn Fn(&str) -> Vec<u8> + Send + Sync> = Arc::new(route);
            let recorded = Arc::clone(&requests);
            let counter = Arc::clone(&connections);
            let halt = Arc::clone(&stop);
            let handle = thread::spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(30);
                while !halt.load(Ordering::SeqCst) && Instant::now() < deadline {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            counter.fetch_add(1, Ordering::SeqCst);
                            let route = Arc::clone(&route);
                            let recorded = Arc::clone(&recorded);
                            thread::spawn(move || {
                                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                                let mut raw = Vec::new();
                                let mut buffer = [0u8; 4096];
                                loop {
                                    match stream.read(&mut buffer) {
                                        Ok(0) => break,
                                        Ok(count) => {
                                            raw.extend_from_slice(&buffer[..count]);
                                            if raw.windows(4).any(|w| w == b"\r\n\r\n") {
                                                break;
                                            }
                                        }
                                        Err(_) => break,
                                    }
                                }
                                let text = String::from_utf8_lossy(&raw).into_owned();
                                let path = text
                                    .lines()
                                    .next()
                                    .and_then(|line| line.split_whitespace().nth(1))
                                    .unwrap_or("/")
                                    .to_string();
                                recorded.lock().expect("requests lock").push(text);
                                let route_ref: &(dyn Fn(&str) -> Vec<u8> + Send + Sync) = &*route;
                                let response = route_ref(&path);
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
                stop,
                handle: Some(handle),
            }
        }

        fn base_url(&self) -> String {
            format!("http://{}", self.addr)
        }

        fn requests(&self) -> Vec<String> {
            self.requests.lock().expect("requests lock").clone()
        }

        fn connections(&self) -> usize {
            self.connections.load(Ordering::SeqCst)
        }
    }

    impl Drop for TestServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    fn http_response(status: &str, headers: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
        let mut out = format!("HTTP/1.1 {status}\r\n");
        for (name, value) in headers {
            out.push_str(name);
            out.push_str(": ");
            out.push_str(value);
            out.push_str("\r\n");
        }
        out.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
        let mut bytes = out.into_bytes();
        bytes.extend_from_slice(body);
        bytes
    }

    fn parse_body(result: &str) -> provider::JVal {
        provider::parse_json(result.as_bytes()).expect("fetch result is JSON")
    }

    fn text_field(result: &str) -> String {
        parse_body(result)
            .get("text")
            .and_then(|value| value.as_str())
            .expect("text field")
            .to_string()
    }

    fn fetch_with(
        url: &str,
        policy: WebUrlPolicy,
        seen: &SeenUrls,
        resolver: &FixedResolver,
        loopback: bool,
        timeout: Duration,
    ) -> Result<String, String> {
        let guard = if loopback {
            SsrfGuard::loopback_for_tests(resolver)
        } else {
            SsrfGuard::new(resolver)
        };
        let mut stop = || false;
        fetch_url(
            url,
            &policy,
            seen,
            &guard,
            Instant::now() + timeout,
            &mut stop,
        )
    }

    #[test]
    fn fetches_text_json_and_html_with_no_credential_headers() {
        let server = TestServer::start(|path| {
            match path {
            "/html" => http_response(
                "200 OK",
                &[("Content-Type", "text/html; charset=utf-8")],
                b"<html><head><title>T</title><style>p{color:red}</style><script>alert(1)</script></head><body><!-- note --><h1>Hello &amp; welcome</h1><p>First   line</p><p>Second&nbsp;line &#39;ok&#39;</p></body></html>",
            ),
            "/plain" => http_response(
                "200 OK",
                &[("Content-Type", "text/plain")],
                b"plain body\r\nsecond line",
            ),
            "/json" => http_response(
                "200 OK",
                &[("Content-Type", "application/json")],
                br#"{"ok":true}"#,
            ),
            _ => http_response("404 Not Found", &[("Content-Type", "text/plain")], b"missing"),
        }
        });
        let resolver = FixedResolver::default();
        let seen = SeenUrls::default();
        let base = server.base_url();

        let html = fetch_with(
            &format!("{base}/html"),
            WebUrlPolicy::Any,
            &seen,
            &resolver,
            true,
            Duration::from_secs(3),
        )
        .expect("html fetch");
        let parsed = parse_body(&html);
        assert_eq!(
            parsed.get("status").and_then(provider::JVal::as_u64),
            Some(200)
        );
        assert_eq!(
            parsed.get("content_type").and_then(provider::JVal::as_str),
            Some("text/html")
        );
        let expected_final = format!("{base}/html");
        assert_eq!(
            parsed.get("final_url").and_then(provider::JVal::as_str),
            Some(expected_final.as_str())
        );
        assert_eq!(
            parsed.get("truncated").and_then(|value| match value {
                provider::JVal::Bool(flag) => Some(*flag),
                _ => None,
            }),
            Some(false)
        );
        let text = text_field(&html);
        assert!(text.contains("Hello & welcome"), "{text}");
        assert!(text.contains("First line"), "{text}");
        assert!(text.contains("Second line 'ok'"), "{text}");
        assert!(!text.contains("alert"), "{text}");
        assert!(!text.contains("color:red"), "{text}");
        assert!(!text.contains("note"), "{text}");

        let plain = fetch_with(
            &format!("{base}/plain"),
            WebUrlPolicy::Any,
            &seen,
            &resolver,
            true,
            Duration::from_secs(3),
        )
        .expect("plain fetch");
        assert_eq!(text_field(&plain), "plain body\nsecond line");

        let json = fetch_with(
            &format!("{base}/json"),
            WebUrlPolicy::Any,
            &seen,
            &resolver,
            true,
            Duration::from_secs(3),
        )
        .expect("json fetch");
        assert_eq!(text_field(&json), "{\"ok\":true}");

        let not_found = fetch_with(
            &format!("{base}/missing"),
            WebUrlPolicy::Any,
            &seen,
            &resolver,
            true,
            Duration::from_secs(3),
        )
        .expect("non-success returns text");
        assert_eq!(not_found, "HTTP 404\n\nmissing");

        let requests = server.requests();
        assert_eq!(requests.len(), 4);
        for request in &requests {
            let lower = request.to_ascii_lowercase();
            assert!(!lower.contains("authorization:"), "{request}");
            assert!(!lower.contains("cookie:"), "{request}");
            assert!(!lower.contains("proxy-authorization:"), "{request}");
            assert!(
                request.contains("User-Agent: wisp web_fetch\r\n"),
                "{request}"
            );
            assert!(
                request.contains("Accept-Encoding: identity\r\n"),
                "{request}"
            );
        }
    }

    #[test]
    fn redirect_chains_recheck_every_hop_and_enforce_the_limit() {
        let server = TestServer::start(|path| match path {
            "/start" => http_response("302 Found", &[("Location", "/middle")], b""),
            "/middle" => http_response("301 Moved", &[("Location", "/final?ok=1#frag")], b""),
            "/final?ok=1" => http_response("200 OK", &[("Content-Type", "text/plain")], b"done"),
            "/to-private" => {
                http_response("302 Found", &[("Location", "http://10.0.0.1/secret")], b"")
            }
            "/to-metadata" => http_response(
                "302 Found",
                &[("Location", "http://169.254.169.254/latest/meta-data")],
                b"",
            ),
            "/loop" => http_response("302 Found", &[("Location", "/loop")], b""),
            _ => http_response("404 Not Found", &[("Content-Type", "text/plain")], b"no"),
        });
        let resolver = FixedResolver::default();
        let seen = SeenUrls::default();
        let base = server.base_url();

        let result = fetch_with(
            &format!("{base}/start"),
            WebUrlPolicy::Any,
            &seen,
            &resolver,
            true,
            Duration::from_secs(5),
        )
        .expect("redirect chain succeeds");
        let parsed = parse_body(&result);
        let expected_url = format!("{base}/start");
        let expected_final = format!("{base}/final?ok=1");
        assert_eq!(
            parsed.get("url").and_then(provider::JVal::as_str),
            Some(expected_url.as_str())
        );
        assert_eq!(
            parsed.get("final_url").and_then(provider::JVal::as_str),
            Some(expected_final.as_str())
        );
        assert_eq!(text_field(&result), "done");

        let before = server.requests().len();
        let error = fetch_with(
            &format!("{base}/to-private"),
            WebUrlPolicy::Any,
            &seen,
            &resolver,
            true,
            Duration::from_secs(5),
        )
        .expect_err("redirect to private address refused");
        assert!(error.contains("non-public address 10.0.0.1"), "{error}");
        let error = fetch_with(
            &format!("{base}/to-metadata"),
            WebUrlPolicy::Any,
            &seen,
            &resolver,
            true,
            Duration::from_secs(5),
        )
        .expect_err("redirect to metadata refused");
        assert!(
            error.contains("non-public address 169.254.169.254"),
            "{error}"
        );
        let after = server.requests().len();
        assert_eq!(
            after - before,
            2,
            "each refused hop stops after the first request"
        );

        let before = server.requests().len();
        let error = fetch_with(
            &format!("{base}/loop"),
            WebUrlPolicy::Any,
            &seen,
            &resolver,
            true,
            Duration::from_secs(10),
        )
        .expect_err("redirect loop refused");
        assert!(error.contains("exceeded 10 redirects"), "{error}");
        assert_eq!(
            server.requests().len() - before,
            11,
            "initial plus ten hops"
        );
    }

    #[test]
    fn caps_content_types_and_timeouts_follow_the_contract() {
        let server = TestServer::start(|path| match path {
            "/large" => http_response(
                "200 OK",
                &[("Content-Type", "text/plain")],
                &vec![b'a'; MAX_BODY_BYTES + 4096],
            ),
            "/binary" => http_response("200 OK", &[("Content-Type", "image/png")], b"fakepng"),
            "/bad-utf8" => http_response(
                "200 OK",
                &[("Content-Type", "text/plain")],
                &[0xff, 0xfe, 0xfd],
            ),
            "/latin1" => http_response(
                "200 OK",
                &[("Content-Type", "text/plain; charset=iso-8859-1")],
                b"caf\xe9",
            ),
            "/gzip" => http_response(
                "200 OK",
                &[("Content-Type", "text/plain"), ("Content-Encoding", "gzip")],
                b"not really gzip",
            ),
            "/slow" => {
                thread::sleep(Duration::from_millis(400));
                http_response("200 OK", &[("Content-Type", "text/plain")], b"late")
            }
            _ => http_response("404 Not Found", &[("Content-Type", "text/plain")], b"no"),
        });
        let resolver = FixedResolver::default();
        let seen = SeenUrls::default();
        let base = server.base_url();

        let large = fetch_with(
            &format!("{base}/large"),
            WebUrlPolicy::Any,
            &seen,
            &resolver,
            true,
            Duration::from_secs(5),
        )
        .expect("oversize truncates");
        let parsed = parse_body(&large);
        assert_eq!(
            parsed.get("truncated").and_then(|value| match value {
                provider::JVal::Bool(flag) => Some(*flag),
                _ => None,
            }),
            Some(true)
        );
        assert_eq!(text_field(&large).len(), MAX_TEXT_BYTES);
        assert!(
            large.len() < 256 * 1024,
            "result stays under admission: {}",
            large.len()
        );

        for (path, needle) in [
            ("/binary", "unsupported content type \"image/png\""),
            ("/bad-utf8", "not valid UTF-8"),
            ("/latin1", "charset"),
            ("/gzip", "content-encoding"),
        ] {
            let error = fetch_with(
                &format!("{base}{path}"),
                WebUrlPolicy::Any,
                &seen,
                &resolver,
                true,
                Duration::from_secs(3),
            )
            .expect_err("content policy refuses");
            assert!(error.contains(needle), "{path}: {error}");
        }

        let error = fetch_with(
            &format!("{base}/slow"),
            WebUrlPolicy::Any,
            &seen,
            &resolver,
            true,
            Duration::from_millis(150),
        )
        .expect_err("timeout");
        assert!(error.contains("timed out"), "{error}");
    }

    #[test]
    fn production_guard_refuses_before_any_socket_opens() {
        let server = TestServer::start(|_| {
            http_response("200 OK", &[("Content-Type", "text/plain")], b"secret")
        });
        let resolver = FixedResolver::new(&[
            ("localhost", &["127.0.0.1"]),
            ("metadata.example", &["169.254.169.254"]),
            ("mixed.example", &["93.184.216.34", "127.0.0.1"]),
        ]);
        let seen = SeenUrls::default();
        let base = server.base_url();
        for (url, needle) in [
            (format!("{base}/secret"), "non-public address 127.0.0.1"),
            (
                "http://[::ffff:127.0.0.1]/".to_string(),
                "non-public address ::ffff:127.0.0.1",
            ),
            (
                "http://localhost/".to_string(),
                "non-public address 127.0.0.1",
            ),
            (
                "http://metadata.example/".to_string(),
                "non-public address 169.254.169.254",
            ),
            (
                "http://mixed.example/".to_string(),
                "non-public address 127.0.0.1",
            ),
        ] {
            let error = fetch_with(
                &url,
                WebUrlPolicy::Any,
                &seen,
                &resolver,
                false,
                Duration::from_secs(2),
            )
            .expect_err("production guard refuses");
            assert!(error.contains(needle), "{url}: {error}");
        }
        let scheme = fetch_with(
            "file:///etc/passwd",
            WebUrlPolicy::Any,
            &seen,
            &resolver,
            false,
            Duration::from_secs(2),
        )
        .expect_err("scheme refused");
        assert!(scheme.contains("http:// or https://"), "{scheme}");
        thread::sleep(Duration::from_millis(40));
        assert_eq!(
            server.connections(),
            0,
            "the guard refuses before any socket is opened"
        );
        assert!(server.requests().is_empty());
    }

    #[test]
    fn seen_only_guard_blocks_unseen_and_unseen_redirect_targets() {
        let server = TestServer::start(|path| match path {
            "/allowed" => http_response("302 Found", &[("Location", "/other")], b""),
            "/other" => http_response("200 OK", &[("Content-Type", "text/plain")], b"other"),
            _ => http_response("200 OK", &[("Content-Type", "text/plain")], b"ok"),
        });
        let resolver = FixedResolver::default();
        let base = server.base_url();
        let mut seen = SeenUrls::default();
        seen.record_text(&format!("please fetch {base}/seen and {base}/allowed"));

        let allowed = fetch_with(
            &format!("{base}/seen"),
            WebUrlPolicy::SeenOnly,
            &seen,
            &resolver,
            true,
            Duration::from_secs(3),
        )
        .expect("user-seen URL passes the seen gate");
        assert_eq!(text_field(&allowed), "ok");

        let error = fetch_with(
            &format!("{base}/unseen"),
            WebUrlPolicy::SeenOnly,
            &seen,
            &resolver,
            true,
            Duration::from_secs(3),
        )
        .expect_err("unseen URL refused");
        assert!(error.contains("seen-URL"), "{error}");
        assert!(error.contains("seen-only"), "{error}");

        let error = fetch_with(
            &format!("{base}/allowed"),
            WebUrlPolicy::SeenOnly,
            &seen,
            &resolver,
            true,
            Duration::from_secs(3),
        )
        .expect_err("redirect target unseen");
        assert!(error.contains("seen-URL"), "{error}");
        let requests = server.requests();
        assert_eq!(
            requests.len(),
            2,
            "only the seen first request and the allowed fetch reached the server: {requests:?}"
        );
        assert!(requests[0].starts_with("GET /seen "), "{:?}", requests[0]);
        assert!(
            requests[1].starts_with("GET /allowed "),
            "the seen redirect source is requested and its unseen target never is: {:?}",
            requests[1]
        );
    }

    #[test]
    fn html_conversion_and_arg_validation_are_deterministic() {
        assert_eq!(
            html_to_text("<div>a<br>b</div><p>c &lt; d &amp; e</p>"),
            "a\nb\n\nc < d & e"
        );
        assert_eq!(
            html_to_text("<script>evil()</script><style>x{}</style>OK<!-- hidden -->"),
            "OK"
        );
        assert_eq!(html_to_text("<p>one</p><p></p><p>two</p>"), "one\n\ntwo");
        assert_eq!(html_to_text("<span>a</span><span>b</span>"), "ab");

        assert_eq!(
            parse_args(br#"{"url":"https://example.com/a"}"#).expect("parses"),
            "https://example.com/a"
        );
        assert!(parse_args(br#"{"url":"https://example.com","extra":1}"#)
            .expect_err("unknown field")
            .contains("extra"));
        assert!(parse_args(br#"{"url":5}"#)
            .expect_err("wrong type")
            .contains("string"));
        assert!(parse_args(br#"{}"#)
            .expect_err("missing url")
            .contains("url"));
        assert!(parse_args(br#"{not json"#)
            .expect_err("bad json")
            .contains("JSON"));
    }

    #[test]
    fn run_parses_and_refuses_loopback_with_the_production_guard() {
        let settings = WebSettings::default();
        let seen = SeenUrls::default();
        let mut stop = || false;
        let error = run(
            br#"{"url":"http://127.0.0.1:9/"}"#,
            &settings,
            &seen,
            &mut stop,
        )
        .expect_err("loopback refused");
        assert!(error.contains("non-public address 127.0.0.1"), "{error}");
        let error = run(
            br#"{"url":"ftp://example.com/"}"#,
            &settings,
            &seen,
            &mut stop,
        )
        .expect_err("scheme refused");
        assert!(error.contains("scheme"), "{error}");
    }
}
