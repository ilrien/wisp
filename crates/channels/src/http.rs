//! Outbound HTTP for channel replies: an injected transport, so adapters
//! take their sender from the host and the gate suite never reaches a
//! provider.
//!
//! The crate ships no HTTP client of its own. The real sender is the
//! host's (the CLI's existing TLS stack, which is already in the lock
//! file); what lives here is the contract every sender implements, a
//! bounded response type, and wire-form helpers the adapters share.
use std::time::Duration;

/// The largest response body a sender may hand back.
pub const MAX_RESPONSE_BYTES: usize = 256 * 1024;
/// The connect and read deadline a sender applies to one send.
pub const SEND_TIMEOUT: Duration = Duration::from_secs(10);
/// The largest request body a sender may carry.
pub const MAX_REQUEST_BYTES: usize = 256 * 1024;

/// One header a request carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    pub name: String,
    pub value: String,
}

impl Header {
    pub fn new(name: &str, value: impl Into<String>) -> Self {
        Self {
            name: name.to_string(),
            value: value.into(),
        }
    }

    /// Whether this header can be written onto a request line without a
    /// header-injection seam. A newline in a name or value is a refused
    /// request, never a smuggled header.
    pub fn is_writable(&self) -> bool {
        !self.name.is_empty()
            && !self.name.contains(['\r', '\n', ':'])
            && !self.value.contains(['\r', '\n'])
    }
}

/// A response a sender read: status and the body that followed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub body: String,
}

impl HttpResponse {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// Whether the body parses as a JSON object claiming success.
    ///
    /// Slack answers `200` with `{"ok":false,"error":"..."}`, so a
    /// transport that only checked the status would report a refused
    /// send as delivered.
    pub fn json_ok(&self) -> bool {
        match serde_json::from_str::<serde_json::Value>(&self.body) {
            Ok(value) => value.get("ok").and_then(|ok| ok.as_bool()).unwrap_or(false),
            Err(_) => false,
        }
    }

    /// The `error` member Slack puts in a failed JSON answer.
    pub fn json_error(&self) -> Option<String> {
        serde_json::from_str::<serde_json::Value>(&self.body)
            .ok()
            .and_then(|value| {
                value
                    .get("error")
                    .and_then(|error| error.as_str())
                    .map(|error| error.to_string())
            })
    }
}

/// Sends JSON somewhere and reads the bounded answer.
///
/// Adapters take this, never a URL of their own: the host decides where
/// a reply goes, and a fixture records what was asked. `Send + Sync`
/// because a `Channel` handle can hold one across its loop thread.
pub trait HttpTransport: core::fmt::Debug + Send + Sync {
    fn post_json(&self, url: &str, headers: &[Header], body: &str) -> Result<HttpResponse, String>;
    /// Sends a form-encoded POST (`application/x-www-form-urlencoded`).
    /// Twilio's Messages API requires form encoding, so the transport —
    /// not the adapter — owns the content type here too.
    fn post_form(&self, url: &str, headers: &[Header], body: &str) -> Result<HttpResponse, String>;
}

/// Percent-encodes one `application/x-www-form-urlencoded` name or value:
/// ASCII alphanumerics and `*-._` stay literal, a space is `+`, every
/// other byte is `%XX` uppercase hex.
pub fn form_encode_value(value: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(value.len());
    for &byte in value.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => {
                out.push(byte as char);
            }
            b' ' => out.push('+'),
            other => {
                let _ = write!(out, "%{other:02X}");
            }
        }
    }
    out
}

/// Encodes `name=value` pairs in the given order into a form body.
pub fn form_encode_pairs(pairs: &[(&str, &str)]) -> String {
    let mut out = String::new();
    for (index, (name, value)) in pairs.iter().enumerate() {
        if index > 0 {
            out.push('&');
        }
        out.push_str(&form_encode_value(name));
        out.push('=');
        out.push_str(&form_encode_value(value));
    }
    out
}

/// Decodes an `application/x-www-form-urlencoded` body into its pairs in
/// order. `+` is a space, `%XX` is decoded, and the result must be UTF-8.
pub fn form_decode_pairs(body: &str) -> Result<Vec<(String, String)>, String> {
    if body.is_empty() {
        return Ok(Vec::new());
    }
    let mut pairs = Vec::new();
    for piece in body.split('&') {
        if piece.is_empty() {
            continue;
        }
        let (name, value) = match piece.split_once('=') {
            Some((name, value)) => (name, value),
            None => (piece, ""),
        };
        pairs.push((percent_decode(name)?, percent_decode(value)?));
    }
    Ok(pairs)
}

fn percent_decode(raw: &str) -> Result<String, String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            b'%' => {
                if index + 2 >= bytes.len() {
                    return Err("truncated percent escape".to_string());
                }
                let high =
                    hex_nibble(bytes[index + 1]).ok_or_else(|| "bad percent escape".to_string())?;
                let low =
                    hex_nibble(bytes[index + 2]).ok_or_else(|| "bad percent escape".to_string())?;
                out.push((high << 4) | low);
                index += 3;
            }
            other => {
                out.push(other);
                index += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|_| "form value is not UTF-8".to_string())
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Parses one raw HTTP/1.1 response: status and body.
///
/// Kept here rather than in a client because it is the wire contract a
/// host sender and the loopback fixture both have to agree on, and it
/// is fixture-tested directly.
pub fn parse_response(raw: &[u8]) -> Result<HttpResponse, String> {
    let split = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or_else(|| "response has no header terminator".to_string())?;
    let head = String::from_utf8_lossy(&raw[..split]);
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or_default();
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| format!("bad status line {status_line:?}"))?;
    let mut chunked = false;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("transfer-encoding")
                && value.trim().eq_ignore_ascii_case("chunked")
            {
                chunked = true;
            }
        }
    }
    let body = if chunked {
        dechunk(&raw[split + 4..])?
    } else {
        raw[split + 4..].to_vec()
    };
    if body.len() > MAX_RESPONSE_BYTES {
        return Err("response exceeds the bound".to_string());
    }
    Ok(HttpResponse {
        status,
        body: String::from_utf8_lossy(&body).into_owned(),
    })
}

fn dechunk(raw: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut rest = raw;
    loop {
        let line_end = rest
            .windows(2)
            .position(|window| window == b"\r\n")
            .ok_or_else(|| "chunk has no length line".to_string())?;
        let size_text = String::from_utf8_lossy(&rest[..line_end]);
        let size_text = size_text.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_text, 16)
            .map_err(|_| format!("bad chunk size {size_text:?}"))?;
        if size == 0 {
            return Ok(out);
        }
        let start = line_end + 2;
        let end = start
            .checked_add(size)
            .filter(|end| *end <= rest.len())
            .ok_or_else(|| "chunk runs past the body".to_string())?;
        out.extend_from_slice(&rest[start..end]);
        if out.len() > MAX_RESPONSE_BYTES {
            return Err("response exceeds the bound".to_string());
        }
        rest = rest.get(end + 2..).unwrap_or(&[]);
        if rest.is_empty() {
            return Ok(out);
        }
    }
}

/// A URL split into the parts a sender needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub scheme: String,
    pub host: String,
    pub port: u16,
    pub path: String,
}

impl Target {
    pub fn parse(url: &str) -> Result<Self, String> {
        let (scheme, rest) = match url.split_once("://") {
            Some((scheme, rest)) if scheme == "http" || scheme == "https" => (scheme, rest),
            _ => return Err(format!("unsupported scheme in {url:?}")),
        };
        let (authority, path) = match rest.find('/') {
            Some(index) => (&rest[..index], &rest[index..]),
            None => (rest, "/"),
        };
        if authority.is_empty() || path.contains(' ') {
            return Err(format!("bad url {url:?}"));
        }
        let default_port = if scheme == "https" { 443 } else { 80 };
        let (host, port) = match authority.rsplit_once(':') {
            Some((host, port)) if !host.is_empty() => {
                let port = port
                    .parse::<u16>()
                    .map_err(|_| format!("bad port in {url:?}"))?;
                (host.to_string(), port)
            }
            _ => (authority.to_string(), default_port),
        };
        Ok(Self {
            scheme: scheme.to_string(),
            host,
            port,
            path: path.to_string(),
        })
    }

    pub fn host_header(&self) -> String {
        let default_port = if self.scheme == "https" { 443 } else { 80 };
        if self.port == default_port {
            self.host.clone()
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    /// The origin, with no path.
    pub fn origin(&self) -> String {
        let prefix = if self.scheme == "https" {
            "https"
        } else {
            "http"
        };
        if (self.port == 443 && prefix == "https") || (self.port == 80 && prefix == "http") {
            format!("{prefix}://{}", self.host)
        } else {
            format!("{prefix}://{}:{}", self.host, self.port)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_split_into_scheme_host_port_and_path() {
        let target = Target::parse("https://slack.com/api/chat.postMessage").expect("a url");
        assert_eq!(target.scheme, "https");
        assert_eq!(target.host, "slack.com");
        assert_eq!(target.port, 443);
        assert_eq!(target.path, "/api/chat.postMessage");
        assert_eq!(target.host_header(), "slack.com");
        assert_eq!(target.origin(), "https://slack.com");
        let local = Target::parse("http://127.0.0.1:8080/x?y=1").expect("a url");
        assert_eq!(local.port, 8080);
        assert_eq!(local.host_header(), "127.0.0.1:8080");
        assert_eq!(local.path, "/x?y=1");
        assert_eq!(local.origin(), "http://127.0.0.1:8080");
        assert!(Target::parse("ftp://x").is_err());
        assert!(Target::parse("https://").is_err());
        assert!(Target::parse("https://h:bad/").is_err());
    }

    #[test]
    fn a_response_parses_status_and_body() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}";
        let response = parse_response(raw).expect("a response");
        assert_eq!(response.status, 200);
        assert_eq!(response.body, "{}");
        assert!(response.ok());
        let not_found = parse_response(b"HTTP/1.1 404 Not Found\r\n\r\n").expect("a response");
        assert_eq!(not_found.status, 404);
        assert!(!not_found.ok());
        assert!(parse_response(b"garbage").is_err());
    }

    #[test]
    fn a_chunked_body_is_reassembled() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\n{\"ok\r\n3\r\n\":1\r\n0\r\n\r\n";
        let response = parse_response(raw).expect("a response");
        assert_eq!(response.body, "{\"ok\":1");
    }

    #[test]
    fn slack_style_json_errors_are_not_delivered() {
        let refused = HttpResponse {
            status: 200,
            body: r#"{"ok":false,"error":"channel_not_found"}"#.to_string(),
        };
        assert!(refused.ok());
        assert!(!refused.json_ok());
        assert_eq!(refused.json_error().as_deref(), Some("channel_not_found"));
        let delivered = HttpResponse {
            status: 200,
            body: r#"{"ok":true}"#.to_string(),
        };
        assert!(delivered.json_ok());
        let not_json = HttpResponse {
            status: 200,
            body: "ok".to_string(),
        };
        assert!(!not_json.json_ok());
    }

    #[test]
    fn a_header_with_a_newline_is_not_writable() {
        assert!(Header::new("Authorization", "Bearer x").is_writable());
        assert!(!Header::new("Authorization", "Bearer x\r\nX-Evil: 1").is_writable());
        assert!(!Header::new("X:Evil", "v").is_writable());
        assert!(!Header::new("", "v").is_writable());
    }

    #[test]
    fn form_values_encode_and_decode_by_the_form_contract() {
        assert_eq!(form_encode_value("hello world"), "hello+world");
        assert_eq!(form_encode_value("+15550001111"), "%2B15550001111");
        assert_eq!(form_encode_value("a&b=c/d"), "a%26b%3Dc%2Fd");
        assert_eq!(form_encode_value("é"), "%C3%A9");
        assert_eq!(
            form_encode_pairs(&[("To", "+15550001111"), ("Body", "hi there")]),
            "To=%2B15550001111&Body=hi+there"
        );
        assert_eq!(
            form_decode_pairs("To=%2B15550001111&Body=hi+there").expect("valid form"),
            vec![
                ("To".to_string(), "+15550001111".to_string()),
                ("Body".to_string(), "hi there".to_string())
            ]
        );
        assert_eq!(
            form_decode_pairs("a=1%202&b=%C3%A9&flag").expect("valid form"),
            vec![
                ("a".to_string(), "1 2".to_string()),
                ("b".to_string(), "é".to_string()),
                ("flag".to_string(), String::new())
            ]
        );
        assert_eq!(form_decode_pairs("").expect("empty form"), Vec::new());
        for bad in ["a=%", "a=%2", "a=%zz", "a=%FF"] {
            assert!(form_decode_pairs(bad).is_err(), "{bad:?}");
        }
    }
}
