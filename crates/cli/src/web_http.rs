//! Minimal std+rustls HTTP/1.1 client for the built-in web tools
//! (`docs/design/web-tools-v0.md`).
//!
//! Dials caller-supplied `SocketAddr`s only — the SSRF guard resolves
//! and checks every address first — bounds headers and bodies, supports
//! plain HTTP and rustls HTTPS with the compiled-in webpki roots, and
//! never reads proxy settings, cookies, or ambient credentials.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

/// Response header cap, matching the provider transport's ceiling.
pub(crate) const MAX_HEAD_BYTES: usize = 16 * 1024;
const MAX_HEADER_LINES: usize = 128;
const MAX_LINE_BYTES: usize = 8 * 1024;
const READ_CHUNK_BYTES: usize = 8192;

/// Parsed response head: status plus lowercase-preserved header pairs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResponseHead {
    pub(crate) status: u16,
    pub(crate) reason: String,
    pub(crate) headers: Vec<(String, String)>,
}

impl ResponseHead {
    /// First value for a header name (case-insensitive).
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// One bounded exchange result.
#[derive(Debug)]
pub(crate) struct ExchangeResponse {
    pub(crate) head: ResponseHead,
    pub(crate) body: Vec<u8>,
    pub(crate) truncated: bool,
}

/// One request over the minimal client. The caller supplies the exact
/// resolved addresses to dial; this module never resolves hostnames.
#[derive(Debug)]
pub(crate) struct ExchangeRequest<'a> {
    pub(crate) method: &'a str,
    pub(crate) scheme: &'a str,
    /// Host name (or IP literal) for TLS SNI/certificate verification.
    pub(crate) tls_name: &'a str,
    /// Value of the `Host` header (may carry a non-default port).
    pub(crate) host_header: &'a str,
    /// Request target: path plus query, starting with `/`.
    pub(crate) path: &'a str,
    pub(crate) user_agent: &'a str,
    /// Guard-checked addresses to dial in order.
    pub(crate) addrs: &'a [SocketAddr],
    /// Caller headers (name, value); transport-owned headers are added
    /// by this module.
    pub(crate) headers: &'a [(&'a str, &'a str)],
    /// Request body (adds `Content-Type` and `Content-Length`); `None`
    /// sends no body.
    pub(crate) body: Option<&'a [u8]>,
    /// Content type for the body; `None` uses `application/json`.
    pub(crate) content_type: Option<&'a str>,
    pub(crate) max_body: usize,
    /// When true an oversize body is cut at `max_body` and reported as
    /// `truncated`; when false it is an error.
    pub(crate) truncate_body: bool,
    pub(crate) deadline: Instant,
}

/// Performs one HTTP/1.1 exchange against `request.addrs`.
pub(crate) fn exchange(request: &ExchangeRequest<'_>) -> Result<ExchangeResponse, String> {
    if !matches!(request.method, "GET" | "POST" | "PUT" | "PATCH" | "DELETE") {
        return Err(format!("unsupported HTTP method {:?}", request.method));
    }
    if request.max_body == 0 {
        return Err("response body cap must be positive".to_string());
    }
    if request.path.is_empty()
        || !request.path.starts_with('/')
        || !request
            .path
            .bytes()
            .all(|byte| (0x21..=0x7e).contains(&byte))
    {
        return Err("request path is not writable".to_string());
    }
    if !visible_ascii(request.host_header) {
        return Err("request host is not writable".to_string());
    }
    if !visible_ascii(request.tls_name) {
        return Err("request tls name is not writable".to_string());
    }
    if !valid_header_value(request.user_agent) {
        return Err("request user agent is not writable".to_string());
    }
    for &(name, value) in request.headers {
        if !valid_header(name, value) {
            return Err(format!("request header {name:?} is not writable"));
        }
    }
    if let Some(content_type) = request.content_type {
        if !valid_header_value(content_type) {
            return Err("request content type is not writable".to_string());
        }
    }
    let tcp = connect_with_deadline(request.addrs, request.deadline)?;
    let mut stream = if request.scheme == "https" {
        Stream::Tls(upgrade_tls(tcp, request.tls_name, request.deadline)?)
    } else if request.scheme == "http" {
        Stream::Plain(tcp)
    } else {
        return Err(format!("unsupported scheme {:?}", request.scheme));
    };
    let mut head = String::new();
    head.push_str(request.method);
    head.push(' ');
    head.push_str(request.path);
    head.push_str(" HTTP/1.1\r\nHost: ");
    head.push_str(request.host_header);
    head.push_str("\r\nUser-Agent: ");
    head.push_str(request.user_agent);
    head.push_str("\r\n");
    for &(name, value) in request.headers {
        head.push_str(name);
        head.push_str(": ");
        head.push_str(value);
        head.push_str("\r\n");
    }
    if let Some(body) = request.body {
        head.push_str("Content-Type: ");
        head.push_str(request.content_type.unwrap_or("application/json"));
        head.push_str("\r\nContent-Length: ");
        head.push_str(&body.len().to_string());
        head.push_str("\r\n");
    }
    head.push_str("Connection: close\r\n\r\n");
    write_bytes(&mut stream, head.as_bytes(), request.deadline)?;
    if let Some(body) = request.body {
        write_bytes(&mut stream, body, request.deadline)?;
    }
    stream
        .flush()
        .map_err(|error| io_failure("write request", error))?;

    let mut reader = Reader::new(&mut stream, request.deadline);
    let status_line = reader
        .read_line(1024)?
        .ok_or_else(|| "empty response".to_string())?;
    let head = parse_response_head(&status_line, &mut reader)?;
    let mut body = Vec::new();
    let truncated = read_body(
        &mut reader,
        &head,
        request.max_body,
        request.truncate_body,
        &mut body,
    )?;
    Ok(ExchangeResponse {
        head,
        body,
        truncated,
    })
}

fn visible_ascii(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
}

fn valid_header_value(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte == b'\t' || (0x20..=0x7e).contains(&byte))
}

fn valid_header(name: &str, value: &str) -> bool {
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
        && valid_header_value(value)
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

fn connect_with_deadline(addrs: &[SocketAddr], deadline: Instant) -> Result<TcpStream, String> {
    if addrs.is_empty() {
        return Err("cannot connect: no addresses".to_string());
    }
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

fn write_bytes(stream: &mut Stream, mut bytes: &[u8], deadline: Instant) -> Result<(), String> {
    while !bytes.is_empty() {
        let left = remaining(deadline)?;
        stream
            .set_write_timeout(Some(left))
            .map_err(|error| format!("cannot arm deadline: {error}"))?;
        match stream.write(bytes) {
            Ok(0) => return Err("connection closed while writing request".to_string()),
            Ok(count) => bytes = &bytes[count..],
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(io_failure("write request", error)),
        }
    }
    Ok(())
}

/// Incremental bounded reader over the connected stream.
struct Reader<'a> {
    stream: &'a mut Stream,
    buffer: Vec<u8>,
    position: usize,
    deadline: Instant,
}

impl<'a> Reader<'a> {
    fn new(stream: &'a mut Stream, deadline: Instant) -> Self {
        Self {
            stream,
            buffer: Vec::new(),
            position: 0,
            deadline,
        }
    }

    fn ensure_buffered(&mut self) -> Result<bool, String> {
        if self.position < self.buffer.len() {
            return Ok(true);
        }
        self.fill_more()
    }

    fn fill_more(&mut self) -> Result<bool, String> {
        if self.position >= self.buffer.len() {
            self.buffer.clear();
            self.position = 0;
        } else if self.position > 0 {
            self.buffer.copy_within(self.position.., 0);
            let pending = self.buffer.len() - self.position;
            self.buffer.truncate(pending);
            self.position = 0;
        }
        let left = remaining(self.deadline)?;
        self.stream
            .set_read_timeout(Some(left))
            .map_err(|error| format!("cannot arm deadline: {error}"))?;
        let mut chunk = [0u8; READ_CHUNK_BYTES];
        loop {
            match self.stream.read(&mut chunk) {
                Ok(0) => return Ok(false),
                Ok(count) => {
                    self.buffer.extend_from_slice(&chunk[..count]);
                    return Ok(true);
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(io_failure("read response", error)),
            }
        }
    }

    fn read_line(&mut self, max: usize) -> Result<Option<Vec<u8>>, String> {
        loop {
            if let Some(offset) = self.buffer[self.position..]
                .iter()
                .position(|byte| *byte == b'\n')
            {
                let end = self.position + offset;
                let length = end - self.position;
                if length > max + 1 {
                    return Err("response line exceeds the cap".to_string());
                }
                let mut line = self.buffer[self.position..end].to_vec();
                self.position = end + 1;
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                return Ok(Some(line));
            }
            let pending = self.buffer.len() - self.position;
            if pending > max + 1 {
                return Err("response line exceeds the cap".to_string());
            }
            if !self.fill_more()? {
                if self.position < self.buffer.len() {
                    return Err("response ended mid-line".to_string());
                }
                return Ok(None);
            }
        }
    }

    fn read_up_to(&mut self, limit: usize, out: &mut Vec<u8>) -> Result<usize, String> {
        if limit == 0 {
            return Ok(0);
        }
        if !self.ensure_buffered()? {
            return Ok(0);
        }
        let available = self.buffer.len() - self.position;
        let take = available.min(limit);
        out.extend_from_slice(&self.buffer[self.position..self.position + take]);
        self.position += take;
        Ok(take)
    }

    fn read_exact(&mut self, mut count: usize, out: &mut Vec<u8>) -> Result<(), String> {
        while count > 0 {
            let read = self.read_up_to(count, out)?;
            if read == 0 {
                return Err("response ended mid-body".to_string());
            }
            count -= read;
        }
        Ok(())
    }
}

fn parse_response_head(
    status_line: &[u8],
    reader: &mut Reader<'_>,
) -> Result<ResponseHead, String> {
    let status_text = String::from_utf8_lossy(status_line);
    let mut parts = status_text.split(' ');
    let version = parts.next().unwrap_or("");
    if version != "HTTP/1.0" && version != "HTTP/1.1" {
        return Err("bad response status line".to_string());
    }
    let code_text = parts.next().unwrap_or("");
    if code_text.len() != 3 || !code_text.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err("bad response status line".to_string());
    }
    let status: u16 = code_text
        .parse()
        .map_err(|_| "bad response status line".to_string())?;
    if !(100..=599).contains(&status) {
        return Err("bad response status code".to_string());
    }
    if status < 200 {
        return Err("informational responses are not supported".to_string());
    }
    let reason = parts.collect::<Vec<_>>().join(" ").trim().to_string();
    let mut headers = Vec::new();
    let mut head_bytes = status_line.len() + 2;
    loop {
        let Some(line) = reader.read_line(MAX_LINE_BYTES)? else {
            return Err("response ended before headers".to_string());
        };
        head_bytes += line.len() + 2;
        if head_bytes > MAX_HEAD_BYTES {
            return Err("response header exceeds the cap".to_string());
        }
        if line.is_empty() {
            break;
        }
        if line[0] == b' ' || line[0] == b'\t' {
            return Err("folded response headers are not supported".to_string());
        }
        let text = String::from_utf8_lossy(&line);
        let Some((name, value)) = text.split_once(':') else {
            return Err("malformed response header".to_string());
        };
        let name = name.trim();
        if !valid_header(name, value.trim()) {
            return Err("malformed response header".to_string());
        }
        headers.push((name.to_string(), value.trim().to_string()));
        if headers.len() > MAX_HEADER_LINES {
            return Err("too many response headers".to_string());
        }
    }
    Ok(ResponseHead {
        status,
        reason,
        headers,
    })
}

enum Framing {
    ContentLength(usize),
    Chunked,
    UntilClose,
}

fn framing(head: &ResponseHead) -> Result<Framing, String> {
    let mut content_length: Option<usize> = None;
    let mut chunked = false;
    for (name, value) in &head.headers {
        if name.eq_ignore_ascii_case("content-length") {
            let parsed: usize = value
                .trim()
                .parse()
                .map_err(|_| "bad content-length header".to_string())?;
            if content_length.is_some_and(|previous| previous != parsed) {
                return Err("conflicting content-length headers".to_string());
            }
            content_length = Some(parsed);
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            for token in value.split(',') {
                let token = token.trim().to_ascii_lowercase();
                if token == "chunked" {
                    chunked = true;
                } else if !token.is_empty() && token != "identity" {
                    return Err(format!("unsupported transfer-encoding {token:?}"));
                }
            }
        }
    }
    if chunked {
        Ok(Framing::Chunked)
    } else if let Some(length) = content_length {
        Ok(Framing::ContentLength(length))
    } else {
        Ok(Framing::UntilClose)
    }
}

fn read_body(
    reader: &mut Reader<'_>,
    head: &ResponseHead,
    max_body: usize,
    truncate: bool,
    out: &mut Vec<u8>,
) -> Result<bool, String> {
    match framing(head)? {
        Framing::ContentLength(length) => {
            if length > max_body {
                if !truncate {
                    return Err("response body exceeds the bound".to_string());
                }
                reader.read_exact(max_body, out)?;
                return Ok(true);
            }
            reader.read_exact(length, out)?;
            Ok(false)
        }
        Framing::UntilClose => loop {
            let room = max_body.saturating_sub(out.len());
            if room == 0 {
                let mut probe_vec = Vec::new();
                let read = reader.read_up_to(1, &mut probe_vec)?;
                if read > 0 {
                    if truncate {
                        return Ok(true);
                    }
                    return Err("response body exceeds the bound".to_string());
                }
                return Ok(false);
            }
            let read = reader.read_up_to(room.min(READ_CHUNK_BYTES), out)?;
            if read == 0 {
                return Ok(false);
            }
        },
        Framing::Chunked => read_chunked(reader, max_body, truncate, out),
    }
}

fn read_chunked(
    reader: &mut Reader<'_>,
    max_body: usize,
    truncate: bool,
    out: &mut Vec<u8>,
) -> Result<bool, String> {
    loop {
        let Some(line) = reader.read_line(4096)? else {
            return Err("response ended mid-chunk".to_string());
        };
        let text = String::from_utf8_lossy(&line);
        let size_text = text.split(';').next().unwrap_or("").trim();
        if size_text.is_empty() || !size_text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err("bad chunk size".to_string());
        }
        let size =
            usize::from_str_radix(size_text, 16).map_err(|_| "bad chunk size".to_string())?;
        if size == 0 {
            for _ in 0..=MAX_HEADER_LINES {
                let Some(trailer) = reader.read_line(MAX_LINE_BYTES)? else {
                    return Err("response ended before chunk trailers".to_string());
                };
                if trailer.is_empty() {
                    return Ok(false);
                }
            }
            return Err("too many response trailers".to_string());
        }
        let room = max_body.saturating_sub(out.len());
        if size > room {
            if !truncate {
                return Err("response body exceeds the bound".to_string());
            }
            reader.read_exact(room, out)?;
            return Ok(true);
        }
        reader.read_exact(size, out)?;
        let Some(terminator) = reader.read_line(2)? else {
            return Err("response ended mid-chunk".to_string());
        };
        if !terminator.is_empty() {
            return Err("bad chunk terminator".to_string());
        }
    }
}

/// One streaming exchange result for callers that consume a line-framed 2xx
/// body incrementally (remote agents' NDJSON stream). For a non-2xx response
/// `on_line` is never called and the bounded error body head is returned in
/// the second tuple element; for a 2xx response that element is empty.
pub(crate) fn exchange_lines(
    request: &ExchangeRequest<'_>,
    max_line: usize,
    max_total: usize,
    max_error_body: usize,
    on_line: &mut dyn FnMut(&[u8]) -> Result<bool, String>,
) -> Result<(ResponseHead, Vec<u8>), String> {
    if !matches!(request.method, "GET" | "POST" | "PUT" | "PATCH" | "DELETE") {
        return Err(format!("unsupported HTTP method {:?}", request.method));
    }
    if request.max_body == 0 {
        return Err("response body cap must be positive".to_string());
    }
    if max_line == 0 || max_total == 0 || max_error_body == 0 {
        return Err("stream caps must be positive".to_string());
    }
    if request.path.is_empty()
        || !request.path.starts_with('/')
        || !request
            .path
            .bytes()
            .all(|byte| (0x21..=0x7e).contains(&byte))
    {
        return Err("request path is not writable".to_string());
    }
    if !visible_ascii(request.host_header) {
        return Err("request host is not writable".to_string());
    }
    if !visible_ascii(request.tls_name) {
        return Err("request tls name is not writable".to_string());
    }
    if !valid_header_value(request.user_agent) {
        return Err("request user agent is not writable".to_string());
    }
    for &(name, value) in request.headers {
        if !valid_header(name, value) {
            return Err(format!("request header {name:?} is not writable"));
        }
    }
    if let Some(content_type) = request.content_type {
        if !valid_header_value(content_type) {
            return Err("request content type is not writable".to_string());
        }
    }
    let tcp = connect_with_deadline(request.addrs, request.deadline)?;
    let mut stream = if request.scheme == "https" {
        Stream::Tls(upgrade_tls(tcp, request.tls_name, request.deadline)?)
    } else if request.scheme == "http" {
        Stream::Plain(tcp)
    } else {
        return Err(format!("unsupported scheme {:?}", request.scheme));
    };
    let mut head = String::new();
    head.push_str(request.method);
    head.push(' ');
    head.push_str(request.path);
    head.push_str(" HTTP/1.1\r\nHost: ");
    head.push_str(request.host_header);
    head.push_str("\r\nUser-Agent: ");
    head.push_str(request.user_agent);
    head.push_str("\r\n");
    for &(name, value) in request.headers {
        head.push_str(name);
        head.push_str(": ");
        head.push_str(value);
        head.push_str("\r\n");
    }
    if let Some(body) = request.body {
        head.push_str("Content-Type: ");
        head.push_str(request.content_type.unwrap_or("application/json"));
        head.push_str("\r\nContent-Length: ");
        head.push_str(&body.len().to_string());
        head.push_str("\r\n");
    }
    head.push_str("Connection: close\r\n\r\n");
    write_bytes(&mut stream, head.as_bytes(), request.deadline)?;
    if let Some(body) = request.body {
        write_bytes(&mut stream, body, request.deadline)?;
    }
    stream
        .flush()
        .map_err(|error| io_failure("write request", error))?;

    let mut reader = Reader::new(&mut stream, request.deadline);
    let status_line = reader
        .read_line(1024)?
        .ok_or_else(|| "empty response".to_string())?;
    let head = parse_response_head(&status_line, &mut reader)?;
    let mut state = StreamFraming::from_head(&head)?;
    if !(200..=299).contains(&head.status) {
        let mut body = Vec::new();
        while body.len() < max_error_body {
            let Some(chunk) = next_stream_chunk(&mut reader, &mut state)? else {
                break;
            };
            let room = max_error_body - body.len();
            let take = room.min(chunk.len());
            body.extend_from_slice(&chunk[..take]);
        }
        return Ok((head, body));
    }
    let mut line: Vec<u8> = Vec::new();
    let mut total: usize = 0;
    loop {
        let Some(chunk) = next_stream_chunk(&mut reader, &mut state)? else {
            if !line.is_empty() {
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                if line.len() > max_line {
                    return Err("response line exceeds the cap".to_string());
                }
                on_line(&line)?;
            }
            break;
        };
        total = total.saturating_add(chunk.len());
        if total > max_total {
            return Err("response body exceeds the cap".to_string());
        }
        for byte in chunk {
            if byte == b'\n' {
                let mut emitted = std::mem::take(&mut line);
                if emitted.last() == Some(&b'\r') {
                    emitted.pop();
                }
                if emitted.len() > max_line {
                    return Err("response line exceeds the cap".to_string());
                }
                if on_line(&emitted)? {
                    return Ok((head, Vec::new()));
                }
            } else {
                line.push(byte);
                if line.len() > max_line + 1 {
                    return Err("response line exceeds the cap".to_string());
                }
            }
        }
    }
    Ok((head, Vec::new()))
}

enum StreamFraming {
    UntilClose,
    ContentLength { remaining: usize },
    Chunked { remaining: usize, finished: bool },
}

impl StreamFraming {
    fn from_head(head: &ResponseHead) -> Result<Self, String> {
        Ok(match framing(head)? {
            Framing::UntilClose => Self::UntilClose,
            Framing::ContentLength(length) => Self::ContentLength { remaining: length },
            Framing::Chunked => Self::Chunked {
                remaining: 0,
                finished: false,
            },
        })
    }
}

fn next_stream_chunk(
    reader: &mut Reader<'_>,
    state: &mut StreamFraming,
) -> Result<Option<Vec<u8>>, String> {
    match state {
        StreamFraming::UntilClose => {
            let mut out = Vec::new();
            let read = reader.read_up_to(READ_CHUNK_BYTES, &mut out)?;
            if read == 0 {
                Ok(None)
            } else {
                Ok(Some(out))
            }
        }
        StreamFraming::ContentLength { remaining } => {
            if *remaining == 0 {
                return Ok(None);
            }
            let mut out = Vec::new();
            let read = reader.read_up_to((*remaining).min(READ_CHUNK_BYTES), &mut out)?;
            if read == 0 {
                return Err("response ended mid-body".to_string());
            }
            *remaining -= read;
            Ok(Some(out))
        }
        StreamFraming::Chunked {
            remaining,
            finished,
        } => {
            if *finished {
                return Ok(None);
            }
            if *remaining == 0 {
                let Some(size_line) = reader.read_line(4096)? else {
                    return Err("response ended mid-chunk".to_string());
                };
                let text = String::from_utf8_lossy(&size_line);
                let size_text = text.split(';').next().unwrap_or("").trim();
                if size_text.is_empty() || !size_text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                    return Err("bad chunk size".to_string());
                }
                let size = usize::from_str_radix(size_text, 16)
                    .map_err(|_| "bad chunk size".to_string())?;
                if size == 0 {
                    for _ in 0..=MAX_HEADER_LINES {
                        let Some(trailer) = reader.read_line(MAX_LINE_BYTES)? else {
                            return Err("response ended before chunk trailers".to_string());
                        };
                        if trailer.is_empty() {
                            *finished = true;
                            return Ok(None);
                        }
                    }
                    return Err("too many response trailers".to_string());
                }
                *remaining = size;
            }
            let limit = (*remaining).min(READ_CHUNK_BYTES);
            let mut out = Vec::new();
            let read = reader.read_up_to(limit, &mut out)?;
            if read == 0 {
                return Err("response ended mid-chunk".to_string());
            }
            *remaining -= read;
            if *remaining == 0 {
                let mut terminator = Vec::new();
                reader.read_exact(2, &mut terminator)?;
                if terminator.as_slice() != b"\r\n" {
                    return Err("bad chunk terminator".to_string());
                }
            }
            Ok(Some(out))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::thread;

    fn read_request(stream: &mut TcpStream) -> String {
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
                        let head = String::from_utf8_lossy(&request[..head_end]);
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

    fn serve_once(
        response: Vec<u8>,
    ) -> (SocketAddr, mpsc::Receiver<String>, thread::JoinHandle<()>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind loopback");
        let addr = listener.local_addr().expect("listener address");
        let (tx, rx) = mpsc::channel();
        let handle = thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let request = read_request(&mut stream);
                let _ = tx.send(request);
                let _ = stream.write_all(&response);
                let _ = stream.flush();
            }
        });
        (addr, rx, handle)
    }

    fn exchange_request<'a>(
        addrs: &'a [SocketAddr],
        host: &'a str,
        method: &'a str,
        path: &'a str,
        user_agent: &'a str,
        headers: &'a [(&'a str, &'a str)],
        body: Option<&'a [u8]>,
        max_body: usize,
        truncate_body: bool,
        timeout: Duration,
    ) -> ExchangeRequest<'a> {
        ExchangeRequest {
            method,
            scheme: "http",
            tls_name: "127.0.0.1",
            host_header: host,
            path,
            user_agent,
            addrs,
            headers,
            body,
            content_type: None,
            max_body,
            truncate_body,
            deadline: Instant::now() + timeout,
        }
    }

    #[test]
    fn get_reads_content_length_and_sends_only_safe_headers() {
        let (addr, requests, handle) = serve_once(
            b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\nContent-Type: text/plain\r\n\r\nhello world"
                .to_vec(),
        );
        let host = format!("{addr}");
        let addrs = [addr];
        let request = exchange_request(
            &addrs,
            &host,
            "GET",
            "/hello?x=1",
            "wisp web_fetch",
            &[("Accept", "text/plain"), ("Accept-Encoding", "identity")],
            None,
            1024,
            true,
            Duration::from_secs(2),
        );
        let response = exchange(&request).expect("exchange succeeds");
        handle.join().expect("server thread");
        assert_eq!(response.head.status, 200);
        assert_eq!(response.head.header("content-type"), Some("text/plain"));
        assert_eq!(response.body, b"hello world");
        assert!(!response.truncated);
        let raw = requests.recv().expect("recorded request");
        assert!(raw.starts_with("GET /hello?x=1 HTTP/1.1\r\n"), "{raw}");
        assert!(raw.contains(&format!("Host: {host}\r\n")), "{raw}");
        assert!(raw.contains("User-Agent: wisp web_fetch\r\n"), "{raw}");
        assert!(raw.contains("Accept-Encoding: identity\r\n"), "{raw}");
        assert!(
            !raw.to_ascii_lowercase().contains("authorization:"),
            "{raw}"
        );
        assert!(!raw.to_ascii_lowercase().contains("cookie:"), "{raw}");
    }

    #[test]
    fn post_sends_json_body_and_reads_chunked() {
        let (addr, requests, handle) = serve_once(
            b"HTTP/1.1 201 Created\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n"
                .to_vec(),
        );
        let host = format!("{addr}");
        let addrs = [addr];
        let body = br#"{"query":"wisp","limit":2}"#;
        let request = exchange_request(
            &addrs,
            &host,
            "POST",
            "/search",
            "wisp web_search",
            &[("Accept", "application/json")],
            Some(body),
            1024,
            false,
            Duration::from_secs(2),
        );
        let response = exchange(&request).expect("exchange succeeds");
        handle.join().expect("server thread");
        assert_eq!(response.head.status, 201);
        assert_eq!(response.body, b"hello world");
        let raw = requests.recv().expect("recorded request");
        assert!(raw.starts_with("POST /search HTTP/1.1\r\n"), "{raw}");
        assert!(raw.contains("Content-Type: application/json\r\n"), "{raw}");
        assert!(
            raw.contains(&format!("Content-Length: {}\r\n", body.len())),
            "{raw}"
        );
        assert!(raw.ends_with("{\"query\":\"wisp\",\"limit\":2}"), "{raw}");
    }

    #[test]
    fn oversize_bodies_truncate_or_refuse_per_contract() {
        let response =
            b"HTTP/1.1 200 OK\r\nContent-Length: 20\r\n\r\n0123456789abcdefghij".to_vec();
        let (addr, _requests, handle) = serve_once(response.clone());
        let host = format!("{addr}");
        let addrs = [addr];
        let request = exchange_request(
            &addrs,
            &host,
            "GET",
            "/",
            "wisp web_fetch",
            &[],
            None,
            10,
            true,
            Duration::from_secs(2),
        );
        let result = exchange(&request).expect("truncated exchange");
        handle.join().expect("server thread");
        assert_eq!(result.body, b"0123456789");
        assert!(result.truncated);

        let (addr, _requests, handle) = serve_once(response);
        let host = format!("{addr}");
        let addrs = [addr];
        let request = exchange_request(
            &addrs,
            &host,
            "GET",
            "/",
            "wisp web_fetch",
            &[],
            None,
            10,
            false,
            Duration::from_secs(2),
        );
        let error = exchange(&request).expect_err("oversize refused");
        let _ = handle.join();
        assert!(error.contains("exceeds the bound"), "{error}");

        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nabcd\r\n4\r\nefgh\r\n0\r\n\r\n".to_vec();
        let (addr, _requests, handle) = serve_once(chunked);
        let host = format!("{addr}");
        let addrs = [addr];
        let request = exchange_request(
            &addrs,
            &host,
            "GET",
            "/",
            "wisp web_fetch",
            &[],
            None,
            5,
            true,
            Duration::from_secs(2),
        );
        let result = exchange(&request).expect("chunked truncated");
        handle.join().expect("server thread");
        assert_eq!(result.body, b"abcde");
        assert!(result.truncated);
    }

    #[test]
    fn until_close_and_header_caps_and_timeouts_are_bounded() {
        let (addr, _requests, handle) =
            serve_once(b"HTTP/1.1 200 OK\r\n\r\nuntil the close".to_vec());
        let host = format!("{addr}");
        let addrs = [addr];
        let request = exchange_request(
            &addrs,
            &host,
            "GET",
            "/",
            "wisp web_fetch",
            &[],
            None,
            1024,
            false,
            Duration::from_secs(2),
        );
        let result = exchange(&request).expect("until-close works");
        handle.join().expect("server thread");
        assert_eq!(result.body, b"until the close");

        let mut oversized_head = b"HTTP/1.1 200 OK\r\nX-Pad: ".to_vec();
        oversized_head.extend(std::iter::repeat(b'a').take(MAX_HEAD_BYTES + 64));
        oversized_head.extend_from_slice(b"\r\n\r\n");
        let (addr, _requests, handle) = serve_once(oversized_head);
        let host = format!("{addr}");
        let addrs = [addr];
        let request = exchange_request(
            &addrs,
            &host,
            "GET",
            "/",
            "wisp web_fetch",
            &[],
            None,
            1024,
            false,
            Duration::from_secs(2),
        );
        let error = exchange(&request).expect_err("header cap enforced");
        let _ = handle.join();
        assert!(
            error.contains("header exceeds") || error.contains("line exceeds"),
            "{error}"
        );

        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind slow server");
        let slow_addr = listener.local_addr().expect("slow address");
        let slow = thread::spawn(move || {
            if let Ok((_stream, _)) = listener.accept() {
                thread::sleep(Duration::from_millis(350));
            }
        });
        let host = format!("{slow_addr}");
        let addrs = [slow_addr];
        let request = exchange_request(
            &addrs,
            &host,
            "GET",
            "/",
            "wisp web_fetch",
            &[],
            None,
            1024,
            false,
            Duration::from_millis(120),
        );
        let error = exchange(&request).expect_err("timeout");
        slow.join().expect("slow server");
        assert!(error.contains("timed out"), "{error}");
    }
}
