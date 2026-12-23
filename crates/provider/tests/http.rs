//! One-shot HTTP tests: `http_get`/`http_post_form` against
//! loopback mocks. No paid APIs, no sleeps; each mock accepts
//! exactly one connection, captures the raw request, and serves
//! canned bytes.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use provider::{http_get, http_post_form, HttpResponse, ProviderError, MAX_HTTP_BODY_BYTES};

const BOUND: Duration = Duration::from_secs(10);

/// Serves one connection: captures head + body (per
/// Content-Length), replies with `response`, and hands the raw
/// request back over the channel.
fn serve_once(response: &'static str) -> (String, mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("mock binds loopback");
    let port = listener.local_addr().expect("mock has addr").port();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("mock accepts");
        stream.set_read_timeout(Some(BOUND)).expect("timeout");
        let mut head = Vec::new();
        let mut piece = [0u8; 1024];
        loop {
            let n = stream.read(&mut piece).expect("mock reads head");
            assert!(n > 0, "client closed before sending head");
            head.extend_from_slice(&piece[..n]);
            if let Some(i) = head.windows(4).position(|w| w == b"\r\n\r\n") {
                let mut body = head.split_off(i + 4);
                let head_text = String::from_utf8(head).expect("head is ASCII");
                let length = head_text
                    .lines()
                    .find_map(|line| {
                        line.strip_prefix("Content-Length:")
                            .or_else(|| line.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse::<usize>().ok())
                    })
                    .unwrap_or(0);
                while body.len() < length {
                    let n = stream.read(&mut piece).expect("mock reads body");
                    assert!(n > 0, "client closed mid-body");
                    body.extend_from_slice(&piece[..n]);
                }
                let raw = head_text.clone() + &String::from_utf8(body).expect("body is UTF-8");
                tx.send(raw).expect("harness receives");
                stream.write_all(response.as_bytes()).expect("mock writes");
                stream.flush().expect("mock flushes");
                return;
            }
        }
    });
    (format!("http://127.0.0.1:{port}"), rx)
}

fn timeouts() -> (Duration, Duration) {
    (Duration::from_secs(5), Duration::from_secs(5))
}

#[test]
fn get_returns_status_and_body() {
    let body = r#"{"ids":["reg-a","reg-b"]}"#;
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    // Leaking a 'static response through the closure: build once.
    let response: &'static str = Box::leak(response.into_boxed_str());
    let (base, rx) = serve_once(response);
    let (ct, it) = timeouts();
    let got = http_get(
        &format!("{base}/registry/models"),
        &[],
        MAX_HTTP_BODY_BYTES,
        ct,
        it,
    )
    .expect("GET works");
    assert_eq!(got.status, 200);
    assert_eq!(got.body, body.as_bytes());
    let raw = rx.recv_timeout(BOUND).expect("request captured");
    assert!(
        raw.starts_with("GET /registry/models HTTP/1.1\r\n"),
        "{raw}"
    );
    assert!(raw.contains("Connection: close"), "{raw}");
}

#[test]
fn post_form_sends_body_and_keeps_error_status() {
    // A 400 with a JSON body is data (OAuth device polling
    // answers `authorization_pending` exactly this way), so the
    // exchange resolves Ok — status mapping is the caller's job.
    let body = r#"{"error":"authorization_pending"}"#;
    let response = format!(
        "HTTP/1.1 400 Bad Request\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let response: &'static str = Box::leak(response.into_boxed_str());
    let (base, rx) = serve_once(response);
    let (ct, it) = timeouts();
    let got = http_post_form(
        &format!("{base}/token"),
        &[],
        b"grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Adevice_code&device_code=d",
        MAX_HTTP_BODY_BYTES,
        ct,
        it,
    )
    .expect("POST works");
    assert_eq!(got.status, 400);
    assert_eq!(got.body, body.as_bytes());
    let raw = rx.recv_timeout(BOUND).expect("request captured");
    assert!(raw.starts_with("POST /token HTTP/1.1\r\n"), "{raw}");
    assert!(
        raw.contains("Content-Type: application/x-www-form-urlencoded"),
        "{raw}"
    );
    assert!(raw.contains("device_code=d"), "{raw}");
}

#[test]
fn crafted_urls_and_headers_are_refused_before_dial() {
    let (ct, it) = timeouts();
    // Whitespace in the path would smuggle a request line.
    assert!(http_get("http://127.0.0.1:9/a b", &[], 64, ct, it).is_err());
    // Non-http(s) schemes never dial.
    assert!(http_get("gopher://127.0.0.1:9/x", &[], 64, ct, it).is_err());
    // CRLF in a header value is injection, refused locally.
    assert!(http_get(
        "http://127.0.0.1:9/x",
        &["X-Test: a\r\nInjected: yes"],
        64,
        ct,
        it
    )
    .is_err());
    // Transport-owned headers are never caller-set.
    assert!(http_get("http://127.0.0.1:9/x", &["Host: evil"], 64, ct, it).is_err());
    assert!(http_get("http://127.0.0.1:9/x", &["Content-Length: 5"], 64, ct, it).is_err());
}

/// Fetches one canned response; framing verdicts surface here.
fn fetch_once(response: String) -> Result<HttpResponse, ProviderError> {
    let response: &'static str = Box::leak(response.into_boxed_str());
    let (base, _rx) = serve_once(response);
    let (ct, it) = timeouts();
    http_get(&format!("{base}/x"), &[], MAX_HTTP_BODY_BYTES, ct, it)
}

/// The exchange must fail closed with a stable marker.
fn refused_as(response: &str, marker: &str) {
    let err = fetch_once(response.to_string()).expect_err("ambiguous framing is refused");
    let text = err.to_string();
    assert!(text.contains(marker), "want {marker:?} in {text:?}");
}

#[test]
fn conflicting_content_lengths_are_refused() {
    refused_as(
        "HTTP/1.1 200 OK\r\nContent-Length: 4\r\nContent-Length: 5\r\nConnection: close\r\n\r\n01234",
        "duplicate content-length",
    );
}

#[test]
fn repeated_content_length_is_refused() {
    // Even agreement is ambiguous about which line a proxy
    // honored, so any duplicate singleton fails closed.
    refused_as(
        "HTTP/1.1 200 OK\r\nContent-Length: 4\r\nContent-Length: 4\r\nConnection: close\r\n\r\n0123",
        "duplicate content-length",
    );
}

#[test]
fn content_length_must_be_plain_digits() {
    // `usize` parsing accepts a leading `+`; framing does not.
    refused_as(
        "HTTP/1.1 200 OK\r\nContent-Length: +4\r\nConnection: close\r\n\r\n0123",
        "bad content-length",
    );
}

#[test]
fn chunked_with_content_length_is_refused() {
    refused_as(
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Length: 4\r\nConnection: close\r\n\r\n0\r\n\r\n",
        "transfer-encoding conflicts with content-length",
    );
}

#[test]
fn duplicate_transfer_encoding_is_refused() {
    refused_as(
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n0\r\n\r\n",
        "duplicate transfer-encoding",
    );
}

#[test]
fn transfer_coding_must_be_an_exact_token() {
    // Substring matching would read framing here; exact-token
    // matching refuses the unknown coding instead.
    refused_as(
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: xchunked\r\nConnection: close\r\n\r\n",
        "unsupported transfer-encoding",
    );
    refused_as(
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip\r\nConnection: close\r\n\r\n",
        "unsupported transfer-encoding",
    );
}

#[test]
fn identity_transfer_coding_is_accepted() {
    // `identity` means no transformation, so the length stands.
    let got = fetch_once(
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: identity\r\nContent-Length: 4\r\nConnection: close\r\n\r\n0123"
            .to_string(),
    )
    .expect("identity framing works");
    assert_eq!(got.status, 200);
    assert_eq!(got.body, b"0123");
}
