//! The real outbound `HttpTransport` for channel replies
//! (`docs/design/channels-host-v0.md`).
//!
//! One absolute `http://` or `https://` JSON POST per reply, with one
//! overall deadline, the provider's locked rustls/webpki-roots stack for
//! TLS, and the bounded response reader `channels::http` defines. There
//! is no retry, no redirect, and no custom root environment.

use channels::http::{self, Header, HttpResponse, HttpTransport, Target};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

/// Response header cap, matching the provider transport's ceiling.
const MAX_HEAD_BYTES: usize = 16 * 1024;
/// Raw read ceiling: the head plus the bounded body plus room for chunk
/// framing. `channels::http::parse_response` enforces the body bound.
const MAX_RAW_BYTES: usize = MAX_HEAD_BYTES + http::MAX_RESPONSE_BYTES + 64 * 1024;

const RESERVED_HEADERS: [&str; 5] = [
    "host",
    "content-type",
    "content-length",
    "connection",
    "transfer-encoding",
];

/// The production sender: std TCP, rustls for `https://`, one deadline.
#[derive(Debug)]
pub(crate) struct RealHttpTransport {
    timeout: Duration,
}

impl RealHttpTransport {
    pub(crate) fn new() -> Self {
        Self {
            timeout: http::SEND_TIMEOUT,
        }
    }

    #[cfg(test)]
    fn with_timeout(timeout: Duration) -> Self {
        Self { timeout }
    }
}

impl Default for RealHttpTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl HttpTransport for RealHttpTransport {
    fn post_json(&self, url: &str, headers: &[Header], body: &str) -> Result<HttpResponse, String> {
        self.send(url, headers, body, "application/json")
    }

    fn post_form(&self, url: &str, headers: &[Header], body: &str) -> Result<HttpResponse, String> {
        self.send(url, headers, body, "application/x-www-form-urlencoded")
    }
}

impl RealHttpTransport {
    fn send(
        &self,
        url: &str,
        headers: &[Header],
        body: &str,
        content_type: &str,
    ) -> Result<HttpResponse, String> {
        let target = validate_url(url)?;
        if body.len() > http::MAX_REQUEST_BYTES {
            return Err(format!(
                "request body exceeds {} bytes",
                http::MAX_REQUEST_BYTES
            ));
        }
        for header in headers {
            if !header.is_writable()
                || !valid_header_name(&header.name)
                || !valid_header_value(&header.value)
            {
                return Err(format!("request header {:?} is not writable", header.name));
            }
            if RESERVED_HEADERS
                .iter()
                .any(|reserved| header.name.eq_ignore_ascii_case(reserved))
            {
                return Err(format!(
                    "request header {:?} is owned by the transport",
                    header.name
                ));
            }
        }
        let request = build_request(&target, headers, body, content_type);
        let deadline = Instant::now() + self.timeout;
        let addrs = resolve_with_deadline(&target.host, target.port, deadline)?;
        let tcp = connect_with_deadline(&addrs, deadline)?;
        let mut stream = if target.scheme == "https" {
            Stream::Tls(upgrade_tls(tcp, &target.host, deadline)?)
        } else {
            Stream::Plain(tcp)
        };
        write_request(&mut stream, request.as_bytes(), deadline)?;
        let raw = read_response(&mut stream, deadline)?;
        http::parse_response(&raw)
    }
}

fn validate_url(url: &str) -> Result<Target, String> {
    if url.is_empty() {
        return Err("request url is empty".to_string());
    }
    if url.bytes().any(|byte| byte <= b' ' || byte == 0x7f) {
        return Err("request url contains whitespace or control characters".to_string());
    }
    if url.contains('#') {
        return Err("request url contains a fragment".to_string());
    }
    let target = Target::parse(url)?;
    if target.host.is_empty()
        || !target
            .host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_'))
    {
        return Err(format!(
            "request url host is not a plain host name: {:?}",
            target.host
        ));
    }
    if target.path.contains('\\') {
        return Err("request url path contains a backslash".to_string());
    }
    Ok(target)
}

fn valid_header_name(name: &str) -> bool {
    !name.is_empty()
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

fn valid_header_value(value: &str) -> bool {
    value
        .bytes()
        .all(|byte| byte == b'\t' || (0x20..=0x7e).contains(&byte))
}

fn build_request(target: &Target, headers: &[Header], body: &str, content_type: &str) -> String {
    let mut request = String::new();
    request.push_str("POST ");
    request.push_str(&target.path);
    request.push_str(" HTTP/1.1\r\nHost: ");
    request.push_str(&target.host_header());
    request.push_str("\r\nContent-Type: ");
    request.push_str(content_type);
    request.push_str("\r\nContent-Length: ");
    request.push_str(&body.len().to_string());
    request.push_str("\r\nConnection: close\r\n");
    for header in headers {
        request.push_str(&header.name);
        request.push_str(": ");
        request.push_str(&header.value);
        request.push_str("\r\n");
    }
    request.push_str("\r\n");
    request.push_str(body);
    request
}

fn remaining(deadline: Instant) -> Result<Duration, String> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        Err("request timed out".to_string())
    } else {
        Ok(left)
    }
}

fn io_failure(context: &str, error: std::io::Error) -> String {
    if matches!(
        error.kind(),
        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
    ) {
        "request timed out".to_string()
    } else {
        format!("{context}: {error}")
    }
}

fn resolve_with_deadline(
    host: &str,
    port: u16,
    deadline: Instant,
) -> Result<Vec<SocketAddr>, String> {
    let host_owned = host.to_string();
    let (tx, rx) = std::sync::mpsc::sync_channel::<Result<Vec<SocketAddr>, String>>(1);
    std::thread::Builder::new()
        .name("wisp-channel-resolve".to_string())
        .spawn(move || {
            let resolved = (host_owned.as_str(), port)
                .to_socket_addrs()
                .map(|addrs| addrs.collect::<Vec<_>>())
                .map_err(|error| format!("cannot resolve {host_owned}:{port}: {error}"));
            let _ = tx.send(resolved);
        })
        .map_err(|error| format!("cannot start resolver: {error}"))?;
    let left = remaining(deadline)?;
    match rx.recv_timeout(left) {
        Ok(result) => {
            let addrs = result?;
            if addrs.is_empty() {
                Err(format!("{host}:{port} resolved no addresses"))
            } else {
                Ok(addrs)
            }
        }
        Err(_) => Err("request timed out".to_string()),
    }
}

fn connect_with_deadline(addrs: &[SocketAddr], deadline: Instant) -> Result<TcpStream, String> {
    let mut last_error = None;
    for addr in addrs {
        let left = remaining(deadline)?;
        match TcpStream::connect_timeout(addr, left) {
            Ok(stream) => return Ok(stream),
            Err(error) if error.kind() == std::io::ErrorKind::TimedOut => {
                return Err("request timed out".to_string());
            }
            Err(error) => last_error = Some(error),
        }
    }
    Err(match last_error {
        Some(error) => format!("cannot connect: {error}"),
        None => "cannot connect: no addresses".to_string(),
    })
}

enum Stream {
    Plain(TcpStream),
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
}

impl Stream {
    fn set_read_timeout(&mut self, timeout: Option<Duration>) -> std::io::Result<()> {
        match self {
            Stream::Plain(stream) => stream.set_read_timeout(timeout),
            Stream::Tls(stream) => stream.sock.set_read_timeout(timeout),
        }
    }

    fn set_write_timeout(&mut self, timeout: Option<Duration>) -> std::io::Result<()> {
        match self {
            Stream::Plain(stream) => stream.set_write_timeout(timeout),
            Stream::Tls(stream) => stream.sock.set_write_timeout(timeout),
        }
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Stream::Plain(stream) => stream.read(buf),
            Stream::Tls(stream) => stream.read(buf),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Stream::Plain(stream) => stream.write(buf),
            Stream::Tls(stream) => stream.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Stream::Plain(stream) => stream.flush(),
            Stream::Tls(stream) => stream.flush(),
        }
    }
}

fn upgrade_tls(
    mut stream: TcpStream,
    host: &str,
    deadline: Instant,
) -> Result<Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>, String> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let config = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let name: rustls::pki_types::ServerName = host
        .to_owned()
        .try_into()
        .map_err(|_| format!("bad TLS host: {host:?}"))?;
    let mut connection = rustls::ClientConnection::new(std::sync::Arc::new(config), name)
        .map_err(|error| format!("TLS setup failed: {error}"))?;
    let left = remaining(deadline)?;
    stream
        .set_read_timeout(Some(left))
        .map_err(|error| format!("cannot arm deadline: {error}"))?;
    stream
        .set_write_timeout(Some(left))
        .map_err(|error| format!("cannot arm deadline: {error}"))?;
    connection
        .complete_io(&mut stream)
        .map_err(|error| io_failure("TLS handshake", error))?;
    Ok(Box::new(rustls::StreamOwned::new(connection, stream)))
}

fn write_request(stream: &mut Stream, request: &[u8], deadline: Instant) -> Result<(), String> {
    let mut written = 0;
    while written < request.len() {
        let left = remaining(deadline)?;
        stream
            .set_write_timeout(Some(left))
            .map_err(|error| format!("cannot arm deadline: {error}"))?;
        match stream.write(&request[written..]) {
            Ok(0) => return Err("connection closed while writing request".to_string()),
            Ok(count) => written += count,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(io_failure("write request", error)),
        }
    }
    stream
        .flush()
        .map_err(|error| io_failure("write request", error))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Framing {
    UntilClose,
    ContentLength(usize),
    Chunked,
}

fn parse_head_framing(head: &[u8]) -> Result<Framing, String> {
    let text = String::from_utf8_lossy(head);
    let mut content_length: Option<usize> = None;
    let mut chunked = false;
    for line in text.split("\r\n").skip(1) {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if name.eq_ignore_ascii_case("content-length") {
            let length = value
                .parse::<usize>()
                .map_err(|_| "bad content-length header".to_string())?;
            if content_length.is_some_and(|previous| previous != length) {
                return Err("conflicting content-length headers".to_string());
            }
            content_length = Some(length);
        } else if name.eq_ignore_ascii_case("transfer-encoding")
            && value.eq_ignore_ascii_case("chunked")
        {
            chunked = true;
        }
    }
    if chunked {
        Ok(Framing::Chunked)
    } else if let Some(length) = content_length {
        if length > http::MAX_RESPONSE_BYTES {
            return Err("response exceeds the bound".to_string());
        }
        Ok(Framing::ContentLength(length))
    } else {
        Ok(Framing::UntilClose)
    }
}

fn read_response(stream: &mut Stream, deadline: Instant) -> Result<Vec<u8>, String> {
    let mut raw = Vec::new();
    let mut buffer = [0u8; 8192];
    let mut head_parsed = false;
    let mut expected_total: Option<usize> = None;
    let mut chunked = false;
    loop {
        if let Some(total) = expected_total {
            if raw.len() >= total {
                raw.truncate(total);
                break;
            }
        }
        if raw.len() > MAX_RAW_BYTES {
            return Err("response exceeds the bound".to_string());
        }
        let left = remaining(deadline)?;
        stream
            .set_read_timeout(Some(left))
            .map_err(|error| format!("cannot arm deadline: {error}"))?;
        match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => raw.extend_from_slice(&buffer[..count]),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(io_failure("read response", error)),
        }
        if head_parsed {
            if let Some(total) = expected_total {
                if raw.len() >= total {
                    raw.truncate(total);
                    break;
                }
            }
        } else if let Some(split) = raw.windows(4).position(|window| window == b"\r\n\r\n") {
            if split > MAX_HEAD_BYTES {
                return Err("response header exceeds the cap".to_string());
            }
            let framing = parse_head_framing(&raw[..split])?;
            head_parsed = true;
            chunked = matches!(framing, Framing::Chunked);
            if let Framing::ContentLength(length) = framing {
                let total = split
                    .checked_add(4)
                    .and_then(|start| start.checked_add(length))
                    .ok_or_else(|| "response exceeds the bound".to_string())?;
                if raw.len() >= total {
                    raw.truncate(total);
                    break;
                }
                expected_total = Some(total);
            }
        } else if raw.len() > MAX_HEAD_BYTES + 3 {
            return Err("response header exceeds the cap".to_string());
        }
        if raw.len() > MAX_RAW_BYTES {
            return Err("response exceeds the bound".to_string());
        }
    }
    if !head_parsed {
        return Err("response has no header terminator".to_string());
    }
    if let Some(total) = expected_total {
        if raw.len() < total {
            return Err("response body truncated".to_string());
        }
    }
    if chunked {
        let split = raw
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .ok_or_else(|| "response has no header terminator".to_string())?;
        if !chunked_complete(&raw[split + 4..]) {
            return Err("response body truncated".to_string());
        }
    }
    Ok(raw)
}

fn chunked_complete(body: &[u8]) -> bool {
    let mut rest = body;
    loop {
        let Some(line_end) = rest.windows(2).position(|window| window == b"\r\n") else {
            return false;
        };
        let size_text = String::from_utf8_lossy(&rest[..line_end]);
        let size_text = size_text.split(';').next().unwrap_or("").trim();
        let Ok(size) = usize::from_str_radix(size_text, 16) else {
            return false;
        };
        let start = line_end + 2;
        if size == 0 {
            let tail = &rest[start..];
            return tail.is_empty()
                || tail == b"\r\n"
                || tail.windows(4).any(|window| window == b"\r\n\r\n");
        }
        let Some(end) = start
            .checked_add(size)
            .and_then(|end| end.checked_add(2))
            .filter(|end| *end <= rest.len())
        else {
            return false;
        };
        if &rest[end - 2..end] != b"\r\n" {
            return false;
        }
        rest = &rest[end..];
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use channels::{SlackChannel, TwilioChannel};
    use looplib::channel::{Channel, ChannelReply};
    use std::net::TcpListener;
    use std::sync::Arc;

    const TWILIO_FIXTURE_SID: &str = concat!("AC", "0123456789abcdef", "0123456789abcdef");

    fn raw_response(status: &str, body: &str) -> Vec<u8> {
        format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .into_bytes()
    }

    fn read_request(stream: &mut TcpStream) -> Vec<u8> {
        let mut raw = Vec::new();
        let mut buffer = [0u8; 4096];
        let mut expected: Option<usize> = None;
        loop {
            let count = stream.read(&mut buffer).expect("read request");
            if count == 0 {
                break;
            }
            raw.extend_from_slice(&buffer[..count]);
            if expected.is_none() {
                if let Some(split) = raw.windows(4).position(|window| window == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&raw[..split]);
                    let length = head
                        .split("\r\n")
                        .skip(1)
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            if name.eq_ignore_ascii_case("content-length") {
                                value.trim().parse::<usize>().ok()
                            } else {
                                None
                            }
                        })
                        .unwrap_or(0);
                    expected = Some(split + 4 + length);
                }
            }
            if let Some(total) = expected {
                if raw.len() >= total {
                    break;
                }
            }
        }
        raw
    }

    fn respond_once(response: Vec<u8>) -> (u16, std::thread::JoinHandle<Vec<u8>>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind loopback");
        let port = listener.local_addr().expect("local addr").port();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .expect("read timeout");
            let request = read_request(&mut stream);
            stream.write_all(&response).expect("write response");
            let _ = stream.flush();
            request
        });
        (port, handle)
    }

    struct EnvVar {
        name: &'static str,
    }

    impl EnvVar {
        fn set(name: &'static str, value: &str) -> Self {
            std::env::set_var(name, value);
            Self { name }
        }
    }

    impl Drop for EnvVar {
        fn drop(&mut self) {
            std::env::remove_var(self.name);
        }
    }

    #[test]
    fn posts_json_with_transport_headers_and_reads_a_2xx_response() {
        let body = r#"{"channel":"C1","text":"hi"}"#;
        let (port, server) = respond_once(raw_response("200 OK", r#"{"ok":true}"#));
        let transport = RealHttpTransport::new();
        let headers = [
            Header::new("Authorization", "Bearer fixture-token"),
            Header::new("X-Trace", "abc"),
        ];
        let url = format!("http://127.0.0.1:{port}/api/chat.postMessage?x=1");
        let response = transport
            .post_json(&url, &headers, body)
            .expect("loopback answers");
        assert_eq!(response.status, 200);
        assert_eq!(response.body, r#"{"ok":true}"#);
        assert!(response.ok());
        assert!(response.json_ok());

        let request = server.join().expect("server joins");
        let text = String::from_utf8_lossy(&request);
        let (head, sent_body) = text.split_once("\r\n\r\n").expect("head split");
        assert_eq!(sent_body, body);
        assert!(
            head.starts_with("POST /api/chat.postMessage?x=1 HTTP/1.1\r\n"),
            "{head}"
        );
        assert!(
            head.contains(&format!("Host: 127.0.0.1:{port}\r\n")),
            "{head}"
        );
        assert!(
            head.contains("Content-Type: application/json\r\n"),
            "{head}"
        );
        assert!(
            head.contains(&format!("Content-Length: {}\r\n", body.len())),
            "{head}"
        );
        assert!(head.contains("Connection: close\r\n"), "{head}");
        let lines: Vec<&str> = head.split("\r\n").collect();
        assert!(
            lines.contains(&"Authorization: Bearer fixture-token"),
            "{head}"
        );
        assert!(lines.contains(&"X-Trace: abc"), "{head}");
    }

    #[test]
    fn posts_form_bodies_with_the_form_content_type() {
        let body = "To=%2B15550001111&From=%2B15552223333&Body=hi+there";
        let (port, server) = respond_once(raw_response("201 Created", r#"{"sid":"SM1"}"#));
        let headers = [Header::new("Authorization", "Basic Zml4dHVyZQ==")];
        let url = format!(
            "http://127.0.0.1:{port}/2010-04-01/Accounts/{TWILIO_FIXTURE_SID}/Messages.json"
        );
        let response = RealHttpTransport::new()
            .post_form(&url, &headers, body)
            .expect("loopback answers");
        assert_eq!(response.status, 201);
        assert!(response.ok());
        let request = server.join().expect("server joins");
        let text = String::from_utf8_lossy(&request);
        let (head, sent_body) = text.split_once("\r\n\r\n").expect("head split");
        assert_eq!(sent_body, body);
        assert!(
            head.starts_with(&format!(
                "POST /2010-04-01/Accounts/{TWILIO_FIXTURE_SID}/Messages.json HTTP/1.1\r\n"
            )),
            "{head}"
        );
        assert!(
            head.contains("Content-Type: application/x-www-form-urlencoded\r\n"),
            "{head}"
        );
        assert!(
            head.contains(&format!("Content-Length: {}\r\n", body.len())),
            "{head}"
        );
        let lines: Vec<&str> = head.split("\r\n").collect();
        assert!(
            lines.contains(&"Authorization: Basic Zml4dHVyZQ=="),
            "{head}"
        );
    }

    #[test]
    fn non_2xx_status_and_slack_json_refusal_stay_distinct() {
        let (port, server) = respond_once(raw_response("500 Internal Server Error", "no"));
        let response = RealHttpTransport::new()
            .post_json(&format!("http://127.0.0.1:{port}/api"), &[], "{}")
            .expect("a status is a response");
        assert_eq!(response.status, 500);
        assert!(!response.ok());
        server.join().expect("server joins");

        let refused = r#"{"ok":false,"error":"channel_not_found"}"#;
        let (port, server) = respond_once(raw_response("200 OK", refused));
        let response = RealHttpTransport::new()
            .post_json(&format!("http://127.0.0.1:{port}/api"), &[], "{}")
            .expect("a JSON refusal is a response");
        assert_eq!(response.status, 200);
        assert!(response.ok());
        assert!(!response.json_ok());
        assert_eq!(response.json_error().as_deref(), Some("channel_not_found"));
        server.join().expect("server joins");
    }

    #[test]
    fn malformed_oversized_and_truncated_responses_are_errors() {
        let (port, server) = respond_once(b"garbage".to_vec());
        assert!(RealHttpTransport::new()
            .post_json(&format!("http://127.0.0.1:{port}/api"), &[], "{}")
            .is_err());
        server.join().expect("server joins");

        let oversized = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\nx",
            http::MAX_RESPONSE_BYTES + 1
        );
        let (port, server) = respond_once(oversized.into_bytes());
        let error = RealHttpTransport::new()
            .post_json(&format!("http://127.0.0.1:{port}/api"), &[], "{}")
            .expect_err("over the body cap");
        assert!(error.contains("exceeds the bound"), "{error}");
        server.join().expect("server joins");

        let truncated = "HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\nabc";
        let (port, server) = respond_once(truncated.as_bytes().to_vec());
        let error = RealHttpTransport::new()
            .post_json(&format!("http://127.0.0.1:{port}/api"), &[], "{}")
            .expect_err("short body is truncated");
        assert!(error.contains("truncated"), "{error}");
        server.join().expect("server joins");
    }

    #[test]
    fn a_body_over_the_cap_and_a_bad_header_refuse_before_connecting() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind loopback");
        let port = listener.local_addr().expect("local addr").port();
        listener.set_nonblocking(true).expect("nonblocking");
        let url = format!("http://127.0.0.1:{port}/api");
        let transport = RealHttpTransport::new();

        let body = "x".repeat(http::MAX_REQUEST_BYTES + 1);
        let error = transport
            .post_json(&url, &[], &body)
            .expect_err("body over cap");
        assert!(error.contains("exceeds"), "{error}");

        let header = [Header::new("Authorization", "Bearer x\r\nX-Evil: 1")];
        let error = transport
            .post_json(&url, &header, "{}")
            .expect_err("newline header");
        assert!(error.contains("header"), "{error}");

        let reserved = [Header::new("content-length", "1")];
        let error = transport
            .post_json(&url, &reserved, "{}")
            .expect_err("reserved header");
        assert!(error.contains("owned"), "{error}");

        for bad in [
            "ftp://127.0.0.1/x",
            "http://127.0.0.1/a b",
            "http://127.0.0.1/a#frag",
            "http://user@127.0.0.1/x",
            "http://[::1]:80/x",
        ] {
            assert!(transport.post_json(bad, &[], "{}").is_err(), "{bad:?}");
        }
        assert!(
            listener.accept().is_err(),
            "a refused request opens no socket"
        );
    }

    #[test]
    fn a_short_deadline_times_out_against_a_silent_listener() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind loopback");
        let port = listener.local_addr().expect("local addr").port();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            std::thread::sleep(Duration::from_millis(300));
            drop(stream);
        });
        let transport = RealHttpTransport::with_timeout(Duration::from_millis(60));
        let error = transport
            .post_json(&format!("http://127.0.0.1:{port}/api"), &[], "{}")
            .expect_err("a silent listener times out");
        assert!(error.contains("timed out"), "{error}");
        server.join().expect("server joins");
    }

    #[test]
    fn the_real_transport_delivers_a_slack_post_and_reports_a_json_refusal() {
        let _token = EnvVar::set("WISP_TEST_CHANNEL_HTTP_SLACK_TOKEN", "fixture-slack-token");
        let (port, server) = respond_once(raw_response("200 OK", r#"{"ok":true}"#));
        let mut channel = SlackChannel {
            signing_secret_env: "WISP_TEST_UNSET_SLACK_SECRET_HTTP".to_string(),
            bot_token_env: "WISP_TEST_CHANNEL_HTTP_SLACK_TOKEN".to_string(),
            owner_id_env: "WISP_TEST_UNSET_SLACK_OWNER_HTTP".to_string(),
            bot_id_env: "WISP_TEST_UNSET_SLACK_BOT_ID_HTTP".to_string(),
            sink: None,
            post: Some(Arc::new(RealHttpTransport::new()) as Arc<dyn HttpTransport>),
            api_base: Some(format!("http://127.0.0.1:{port}")),
            port: 0,
            log: None,
            bound_port: None,
        };
        let reply = ChannelReply {
            conversation: "slack:thread:C1.1700".to_string(),
            session_id: "slack-thread-test".to_string(),
            route: "C1:1700".to_string(),
            text: "hello from the host".to_string(),
        };
        channel.deliver(&reply).expect("slack accepts the post");
        let request = server.join().expect("server joins");
        let text = String::from_utf8_lossy(&request);
        let (head, body) = text.split_once("\r\n\r\n").expect("head split");
        assert!(
            head.starts_with("POST /api/chat.postMessage HTTP/1.1\r\n"),
            "{head}"
        );
        assert!(
            head.split("\r\n")
                .any(|line| line == "Authorization: Bearer fixture-slack-token"),
            "{head}"
        );
        let parsed = provider::parse_json(body.as_bytes()).expect("json body");
        let field = |key: &str| parsed.get(key).and_then(provider::JVal::as_str);
        assert_eq!(field("channel"), Some("C1"));
        assert_eq!(field("text"), Some("hello from the host"));
        assert_eq!(field("thread_ts"), Some("1700"));

        let refused = r#"{"ok":false,"error":"channel_not_found"}"#;
        let (port, server) = respond_once(raw_response("200 OK", refused));
        channel.api_base = Some(format!("http://127.0.0.1:{port}"));
        let error = channel
            .deliver(&reply)
            .expect_err("a JSON refusal is an error");
        assert!(error.contains("channel_not_found"), "{error}");
        server.join().expect("server joins");
    }

    #[test]
    fn the_real_transport_delivers_a_twilio_reply_as_a_form_post() {
        let _auth = EnvVar::set("WISP_TEST_CHANNEL_HTTP_TWILIO_AUTH", "twilio-fixture-token");
        let _sid = EnvVar::set("WISP_TEST_CHANNEL_HTTP_TWILIO_SID", TWILIO_FIXTURE_SID);
        let (port, server) = respond_once(raw_response("201 Created", r#"{"sid":"SM1"}"#));
        let mut channel = TwilioChannel {
            auth_token_env: "WISP_TEST_CHANNEL_HTTP_TWILIO_AUTH".to_string(),
            account_sid_env: "WISP_TEST_CHANNEL_HTTP_TWILIO_SID".to_string(),
            owner_phone_env: "WISP_TEST_UNSET_TWILIO_OWNER_HTTP".to_string(),
            webhook_url_env: "WISP_TEST_UNSET_TWILIO_URL_HTTP".to_string(),
            sink: None,
            post: Some(Arc::new(RealHttpTransport::new()) as Arc<dyn HttpTransport>),
            api_base: Some(format!("http://127.0.0.1:{port}")),
            port: 0,
            log: None,
            bound_port: None,
        };
        let reply = ChannelReply {
            conversation: "twilio:dm:+15550001111.+15552223333".to_string(),
            session_id: "twilio-dm-test".to_string(),
            route: "+15550001111.+15552223333".to_string(),
            text: "hello from the host".to_string(),
        };
        channel
            .deliver(&reply)
            .expect("twilio accepts the form post");
        let request = server.join().expect("server joins");
        let text = String::from_utf8_lossy(&request);
        let (head, body) = text.split_once("\r\n\r\n").expect("head split");
        assert!(
            head.starts_with(&format!(
                "POST /2010-04-01/Accounts/{TWILIO_FIXTURE_SID}/Messages.json HTTP/1.1\r\n"
            )),
            "{head}"
        );
        let expected_auth = format!(
            "Authorization: Basic {}",
            channels::sign::base64_encode(
                format!("{TWILIO_FIXTURE_SID}:twilio-fixture-token").as_bytes()
            )
        );
        assert!(
            head.split("\r\n").any(|line| line == expected_auth),
            "{head}"
        );
        assert!(
            head.contains("Content-Type: application/x-www-form-urlencoded\r\n"),
            "{head}"
        );
        let decoded = channels::http::form_decode_pairs(body).expect("form body");
        assert_eq!(
            decoded,
            vec![
                ("To".to_string(), "+15550001111".to_string()),
                ("From".to_string(), "+15552223333".to_string()),
                ("Body".to_string(), "hello from the host".to_string())
            ]
        );

        let (port, server) = respond_once(raw_response("401 Unauthorized", "{}"));
        channel.api_base = Some(format!("http://127.0.0.1:{port}"));
        let error = channel
            .deliver(&reply)
            .expect_err("a non-2xx Messages API answer is an error");
        assert!(error.contains("401"), "{error}");
        server.join().expect("server joins");
    }
}
