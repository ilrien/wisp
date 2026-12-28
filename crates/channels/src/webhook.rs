//! Shared loopback HTTP receiver plumbing for the webhook adapters
//! (`docs/design/channels-v0.md`, `docs/design/channels-v1.md`,
//! `docs/design/channels-v2.md`): a bounded HTTP/1.1 request reader,
//! response writer, and the `127.0.0.1` accept loops the Slack, Telegram,
//! GitHub, Linear, and Twilio receivers share.
//!
//! Every request is bounded (16 KiB head, 256 KiB body, 5 second read and
//! write deadline) and transfer-encoding is refused, so a chunked body or
//! an oversized declaration never reaches a payload parser.
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// The largest request body accepted, in bytes.
pub const MAX_BODY_BYTES: usize = 256 * 1024;
/// The largest request head accepted, in bytes.
pub const MAX_HEAD_BYTES: usize = 16 * 1024;
/// The read and write deadline for one request.
pub const READ_TIMEOUT: Duration = Duration::from_secs(5);

/// One parsed request head plus body.
#[derive(Debug, Clone)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// Binds `127.0.0.1:<port>` with a non-blocking listener; port `0` asks
/// for an ephemeral one.
pub fn bind_loopback(port: u16, label: &str) -> Result<TcpListener, String> {
    let listener =
        TcpListener::bind(("127.0.0.1", port)).map_err(|error| format!("{label}: {error}"))?;
    listener
        .set_nonblocking(true)
        .map_err(|error| format!("{label}: {error}"))?;
    Ok(listener)
}

/// The port a bound listener is actually listening on.
pub fn bound_port(listener: &TcpListener) -> Result<u16, String> {
    listener
        .local_addr()
        .map(|addr| addr.port())
        .map_err(|error| error.to_string())
}

/// Serves accepted connections until `stop` is set; each connection gets
/// its own read/write deadline inside `handle`.
pub fn serve_loop(
    listener: TcpListener,
    stop: Arc<AtomicBool>,
    label: &str,
    mut handle: impl FnMut(TcpStream),
) -> Result<(), String> {
    while !stop.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, _)) => handle(stream),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(error) => return Err(format!("{label}: {error}")),
        }
    }
    Ok(())
}

/// Serves at most `limit` connections, for tests that drive a known
/// script and do not want to race a background thread.
pub fn serve_n(
    listener: TcpListener,
    limit: usize,
    mut handle: impl FnMut(TcpStream),
) -> Result<(), String> {
    listener
        .set_nonblocking(false)
        .map_err(|error| error.to_string())?;
    for _ in 0..limit {
        let Ok((stream, _)) = listener.accept() else {
            return Ok(());
        };
        handle(stream);
    }
    Ok(())
}

pub fn arm_timeouts(stream: &mut TcpStream) {
    let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
    let _ = stream.set_write_timeout(Some(READ_TIMEOUT));
}

/// Reads one HTTP/1.1 request. `Ok(None)` is a peer that said nothing
/// useful; `Err(code)` is a request refused before routing.
pub fn read_request(stream: &mut TcpStream) -> Result<Option<Request>, &'static str> {
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 4096];
    let head_end = loop {
        if let Some(index) = find_head_end(&buffer) {
            break index;
        }
        if buffer.len() > MAX_HEAD_BYTES {
            return Err("headers_too_large");
        }
        match stream.read(&mut chunk) {
            Ok(0) => return Ok(None),
            Ok(read) => buffer.extend_from_slice(&chunk[..read]),
            Err(_) => return Ok(None),
        }
    };
    let head = String::from_utf8_lossy(&buffer[..head_end]).into_owned();
    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split(' ');
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();
    let version = parts.next().unwrap_or("");
    if method.is_empty() || !path.starts_with('/') || !version.starts_with("HTTP/1.") {
        return Err("bad_request");
    }
    let mut headers = Vec::new();
    let mut content_length: Option<usize> = None;
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err("bad_request");
        };
        let value = value.trim().to_string();
        if name.eq_ignore_ascii_case("content-length") {
            let Ok(length) = value.parse::<usize>() else {
                return Err("bad_request");
            };
            if length > MAX_BODY_BYTES {
                return Err("payload_too_large");
            }
            content_length = Some(length);
        }
        if name.eq_ignore_ascii_case("transfer-encoding") {
            return Err("bad_request");
        }
        headers.push((name.to_string(), value));
    }
    let length = content_length.unwrap_or(0);
    let body_start = head_end + 4;
    let mut body = buffer.get(body_start..).unwrap_or(&[]).to_vec();
    while body.len() < length {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => body.extend_from_slice(&chunk[..read]),
            Err(_) => return Err("bad_request"),
        }
        if body.len() > MAX_BODY_BYTES {
            return Err("payload_too_large");
        }
    }
    body.truncate(length);
    Ok(Some(Request {
        method,
        path,
        headers,
        body,
    }))
}

fn find_head_end(buffer: &[u8]) -> Option<usize> {
    buffer.windows(4).position(|window| window == b"\r\n\r\n")
}

pub fn write_reply(stream: &mut TcpStream, status: u16, body: &str) -> std::io::Result<()> {
    let response = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n{}",
        status,
        reason(status),
        body.len(),
        body
    );
    stream.write_all(response.as_bytes())?;
    stream.flush()
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Payload Too Large",
        _ => "Internal Server Error",
    }
}
