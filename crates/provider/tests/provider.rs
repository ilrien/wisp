//! Adapter fixtures against a loopback mock endpoint: no paid
//! APIs, no user credentials, no sleeps. Every mock accepts exactly
//! one connection, captures the raw request for assertion, and
//! serves canned bytes (immediate write+flush sequences —
//! determinism comes from framing, never timing).
//!
//! The fixtures at the end are the exception, and they earn it: a
//! peer that is *quiet* cannot be served with bytes, so those
//! mocks hold the connection open and say nothing. Their waits are
//! bounded by the idle deadline the fixture sets, not by a sleep
//! that hopes for the best.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use provider::{
    CancelFlag, ChatMessage, ChatRequest, ChatRole, Chunk, FinishReason, OpenAiAdapter,
    ProviderConfig, ProviderError, ProviderEvent, SseParser, ThinkingLevel, ToolDef,
};

const API_KEY: &str = "test-key-that-must-never-leak";
const RECV_BOUND: Duration = Duration::from_secs(10);

struct Mock {
    base_url: String,
    request: mpsc::Receiver<String>,
}

/// Serves one connection: captures the raw request, then runs
/// `respond` with the captured head and the live stream.
fn serve(respond: impl FnOnce(String, &mut TcpStream) + Send + 'static) -> Mock {
    let listener = TcpListener::bind("127.0.0.1:0").expect("mock binds loopback");
    let port = listener.local_addr().expect("mock has addr").port();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("mock accepts");
        stream
            .set_read_timeout(Some(RECV_BOUND))
            .expect("mock timeout");
        let mut head = Vec::new();
        let mut piece = [0u8; 1024];
        loop {
            let n = stream.read(&mut piece).expect("mock reads head");
            assert!(n > 0, "client closed before sending head");
            head.extend_from_slice(&piece[..n]);
            if let Some(i) = head.windows(4).position(|w| w == b"\r\n\r\n") {
                let mut body = head.split_off(i + 4);
                let head_text = String::from_utf8(head).expect("head is ASCII");
                let length = content_length(&head_text);
                while body.len() < length {
                    let n = stream.read(&mut piece).expect("mock reads body");
                    assert!(n > 0, "client closed mid-body");
                    body.extend_from_slice(&piece[..n]);
                }
                let raw = head_text.clone() + &String::from_utf8(body).expect("body is UTF-8");
                tx.send(raw).expect("harness receives");
                respond(head_text, &mut stream);
                return;
            }
        }
    });
    Mock {
        base_url: format!("http://127.0.0.1:{port}"),
        request: rx,
    }
}

fn content_length(head: &str) -> usize {
    head.lines()
        .filter_map(|line| {
            let lower = line.to_lowercase();
            lower
                .strip_prefix("content-length:")
                .and_then(|v| v.trim().parse().ok())
        })
        .next()
        .unwrap_or(0)
}

fn adapter(mock: &Mock) -> OpenAiAdapter {
    OpenAiAdapter::new(&ProviderConfig::new(&mock.base_url, API_KEY, "mock-model"))
        .expect("mock config binds")
}

fn request() -> ChatRequest {
    ChatRequest {
        thinking: ThinkingLevel::Off,
        model: String::new(), // config model applies
        messages: vec![
            ChatMessage {
                role: ChatRole::System,
                content: "be brief".to_string(),
                tool_call_id: None,
                tool_calls: Vec::new(),
                images: Vec::new(),
            },
            ChatMessage {
                role: ChatRole::User,
                content: "hi".to_string(),
                tool_call_id: None,
                tool_calls: Vec::new(),
                images: Vec::new(),
            },
        ],
        tools: Vec::new(),
    }
}

fn collect(
    adapter: &OpenAiAdapter,
    request: &ChatRequest,
    cancel: &CancelFlag,
) -> (Vec<Chunk>, Result<FinishReason, ProviderError>) {
    let mut chunks = Vec::new();
    let outcome = adapter.stream(request, cancel, &mut |chunk| chunks.push(chunk));
    (chunks, outcome)
}

fn sse_data(json: &str) -> String {
    format!("data: {json}\n\n")
}

/// A hostile stream cannot make the host allocate without bound, and the
/// cap is provably the thing that refuses it.
///
/// `provider-v0.md` caps the streaming path at `MAX_RESPONSE_BYTES`
/// (1 MiB total) and `MAX_LINE_BYTES` (64 KiB per SSE line), and
/// justifies the reader: "no `read_to_end` or read-to-end demand
/// unbounded reads on close-delimited bodies". Neither cap had a fixture
/// — both appeared only in the implementation and the doc, and the one
/// oversize fixture covers a non-2xx *error* body, not the success path a
/// real provider streams on.
///
/// Each pair below serves **identical framing** and differs only in size,
/// and asserts the small case is accepted and the large one refused.
/// Without the small case a refusal could come from the framing rather
/// than the cap, and the fixture would pass for the wrong reason — the
/// first draft of this test did exactly that.
#[test]
fn the_response_cap_refuses_a_stream_the_same_framing_accepts_small() {
    // A legal stream: N content chunks, then a finish chunk, then [DONE].
    let serve_stream = |chunks: usize| {
        let body = [
            sse_data(r#"{"choices":[{"delta":{"content":"0123456789"},"finish_reason":null}]}"#)
                .repeat(chunks),
            sse_data(r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#).to_string(),
            "data: [DONE]\n\n".to_string(),
        ]
        .concat();
        serve(move |_, stream| {
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(head.as_bytes()).unwrap();
            // Segmented writes, so the total is only knowable by counting.
            let (a, b) = body.as_bytes().split_at(body.len() / 2);
            stream.write_all(a).unwrap();
            stream.flush().unwrap();
            stream.write_all(b).unwrap();
            stream.flush().unwrap();
        })
    };

    // Small, same framing: accepted, so the refusal below is the cap.
    let small = serve_stream(3);
    let (_chunks, outcome) = collect(&adapter(&small), &request(), &CancelFlag::new());
    assert_eq!(
        outcome,
        Ok(FinishReason::Stop),
        "the same stream, small, streams fine: {outcome:?}"
    );

    // 40_000 content chunks is comfortably past 1 MiB, each chunk legal
    // on its own, so only the running total can refuse it.
    let large = serve_stream(40_000);
    let (_chunks, outcome) = collect(&adapter(&large), &request(), &CancelFlag::new());
    assert!(
        outcome.is_err(),
        "the same stream past the response cap is refused, not buffered: {outcome:?}"
    );
}

#[test]
fn the_line_cap_refuses_one_line_the_same_stream_accepts_small() {
    // One content line of the given length, then a finish chunk and
    // [DONE] — the same shape in both cases, differing only in size.
    let serve_one_line = |content_len: usize| {
        let payload = "x".repeat(content_len);
        let body = [
            format!(
                "data: {}\n\n",
                format!(
                    r#"{{"choices":[{{"delta":{{"content":"{payload}"}},"finish_reason":null}}]}}"#
                )
            ),
            sse_data(r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#).to_string(),
            "data: [DONE]\n\n".to_string(),
        ]
        .concat();
        serve(move |_, stream| {
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(head.as_bytes()).unwrap();
            stream.write_all(body.as_bytes()).unwrap();
            stream.flush().unwrap();
        })
    };

    // A short line, same shape: accepted, so a refusal below is the cap.
    let small = serve_one_line(32);
    let (chunks, outcome) = collect(&adapter(&small), &request(), &CancelFlag::new());
    assert_eq!(
        outcome,
        Ok(FinishReason::Stop),
        "a short content line streams: {outcome:?}"
    );
    assert!(
        chunks
            .iter()
            .any(|chunk| matches!(chunk, Chunk::Text(text) if text.contains("xxxx"))),
        "and its content arrived: {chunks:?}"
    );

    // One line past 64 KiB: refused, though its JSON is otherwise valid.
    let huge = serve_one_line(70 * 1024);
    let (_chunks, outcome) = collect(&adapter(&huge), &request(), &CancelFlag::new());
    assert!(
        outcome.is_err(),
        "one line past the cap is refused rather than buffered: {outcome:?}"
    );
}

#[test]
fn streams_text_usage_and_finish_over_content_length() {
    let body = [
        sse_data(r#"{"choices":[{"delta":{"content":"Hello, "},"finish_reason":null}]}"#),
        sse_data(r#"{"choices":[{"delta":{"content":"world"},"finish_reason":null}]}"#),
        sse_data(r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#),
        sse_data(r#"{"usage":{"prompt_tokens":3,"completion_tokens":5,"total_tokens":8}}"#),
        "data: [DONE]\n\n".to_string(),
    ]
    .concat();
    let mock = serve(move |_, stream| {
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(head.as_bytes()).unwrap();
        // Segmented writes: the client must reassemble regardless.
        let (a, b) = body.as_bytes().split_at(body.len() / 2);
        stream.write_all(a).unwrap();
        stream.flush().unwrap();
        stream.write_all(b).unwrap();
    });
    let adapter = adapter(&mock);
    let (chunks, outcome) = collect(&adapter, &request(), &CancelFlag::new());
    assert_eq!(outcome, Ok(FinishReason::Stop));
    let text: String = chunks
        .iter()
        .filter_map(|c| match c {
            Chunk::Text(t) => Some(t.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(text, "Hello, world");
    assert!(chunks.contains(&Chunk::Finish(FinishReason::Stop)));
    assert!(
        chunks.iter().any(|c| matches!(
            c,
            Chunk::Usage(u) if u.prompt_tokens == 3 && u.completion_tokens == 5 && u.total_tokens == 8
        )),
        "usage reported, got {chunks:?}"
    );
    // Request contract asserted on the captured bytes.
    let raw = mock.request.recv_timeout(RECV_BOUND).expect("request sent");
    assert!(
        raw.starts_with("POST /chat/completions HTTP/1.1\r\n"),
        "got {raw:?}"
    );
    assert!(raw.contains("Authorization: Bearer test-key-that-must-never-leak\r\n"));
    assert!(raw.contains("\"stream\":true"));
    assert!(raw.contains("\"include_usage\":true"));
    assert!(raw.contains("\"model\":\"mock-model\""));
}

#[test]
fn streams_tool_call_deltas_over_chunked_framing() {
    let frames = [
        sse_data(
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"fs_read","arguments":""}}]}}]}"#,
        ),
        sse_data(
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"path\":"}}]}}]}"#,
        ),
        sse_data(
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"a.txt\"}"}}]}}]}"#,
        ),
        sse_data(r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#),
        "data: [DONE]\n\n".to_string(),
    ]
    .concat();
    let mock = serve(move |_, stream| {
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n")
            .unwrap();
        // One SSE frame per chunk, plus a split chunk proving
        // chunk-boundary reassembly.
        let (a, b) = frames.as_bytes().split_at(30);
        for piece in [a, b] {
            stream
                .write_fmt(format_args!("{:X}\r\n", piece.len()))
                .unwrap();
            stream.write_all(piece).unwrap();
            stream.write_all(b"\r\n").unwrap();
        }
        stream.write_all(b"0\r\n\r\n").unwrap();
    });
    let adapter = adapter(&mock);
    let (chunks, outcome) = collect(
        &adapter,
        &ChatRequest {
            thinking: ThinkingLevel::Off,
            tools: vec![ToolDef {
                name: "fs_read".to_string(),
                description: "read a file".to_string(),
                parameters_json: r#"{"type":"object"}"#.to_string(),
            }],
            ..request()
        },
        &CancelFlag::new(),
    );
    assert_eq!(outcome, Ok(FinishReason::ToolCalls));
    let deltas: Vec<&Chunk> = chunks
        .iter()
        .filter(|c| matches!(c, Chunk::ToolCallDelta { .. }))
        .collect();
    assert_eq!(deltas.len(), 3, "got {chunks:?}");
    let args: String = deltas
        .iter()
        .map(|c| match c {
            Chunk::ToolCallDelta { arguments, .. } => arguments.clone(),
            _ => unreachable!(),
        })
        .collect();
    assert_eq!(args, r#"{"path":"a.txt"}"#);
    assert!(matches!(
        deltas[0],
        Chunk::ToolCallDelta { id, name, .. } if id == "call_1" && name == "fs_read"
    ));
}

#[test]
fn tool_call_delta_without_index_is_a_protocol_error() {
    let body = [
        sse_data(
            r#"{"choices":[{"delta":{"tool_calls":[{"id":"call_1","function":{"name":"fs_read","arguments":"{}"}}]}}]}"#,
        ),
        "data: [DONE]\n\n".to_string(),
    ]
    .concat();
    let mock = serve(move |_, stream| {
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(head.as_bytes()).unwrap();
        stream.write_all(body.as_bytes()).unwrap();
    });
    let adapter = adapter(&mock);
    let (_, outcome) = collect(&adapter, &request(), &CancelFlag::new());
    assert!(
        matches!(outcome, Err(ProviderError::Protocol(ref detail)) if detail.contains("requires"))
    );
}

#[test]
fn malformed_tool_delta_fields_are_protocol_errors() {
    let cases = [
        (
            "tool_calls must be an array",
            r#"{"choices":[{"delta":{"tool_calls":{"index":0}}}]}"#,
        ),
        (
            "id must be a string",
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":7,"function":{"name":"x","arguments":"{}"}}]}}]}"#,
        ),
        (
            "function must be an object",
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":"x"}]}}]}"#,
        ),
        (
            "arguments must be a string",
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":7}}]}}]}"#,
        ),
    ];
    for (expected, payload) in cases {
        let body = [sse_data(payload), "data: [DONE]\n\n".to_string()].concat();
        let mock = serve(move |_, stream| {
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(head.as_bytes()).unwrap();
            stream.write_all(body.as_bytes()).unwrap();
        });
        let adapter = adapter(&mock);
        let (_, outcome) = collect(&adapter, &request(), &CancelFlag::new());
        assert!(
            matches!(outcome, Err(ProviderError::Protocol(ref detail)) if detail.contains(expected)),
            "expected {expected:?}, got {outcome:?}"
        );
    }
}

#[test]
fn cancel_mid_stream_reports_cancelled_with_one_chunk() {
    let mock = serve(move |_, stream| {
        stream
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
            )
            .unwrap();
        stream
            .write_all(
                sse_data(r#"{"choices":[{"delta":{"content":"first"},"finish_reason":null}]}"#)
                    .as_bytes(),
            )
            .unwrap();
        stream.flush().unwrap();
        // No more bytes: the client must act on the flag alone.
        // Block until the client drops the socket (EOF), bounded.
        let mut byte = [0u8; 1];
        let _ = stream.read(&mut byte);
    });
    let adapter = adapter(&mock);
    let cancel = CancelFlag::new();
    let mut chunks = Vec::new();
    let outcome = adapter.stream(&request(), &cancel, &mut |chunk| {
        chunks.push(chunk);
        cancel.cancel(); // cancel wins even with the tail pending
    });
    assert_eq!(outcome, Err(ProviderError::Cancelled));
    assert_eq!(chunks.len(), 1, "got {chunks:?}");
}

#[test]
fn http_error_surfaces_status_with_safe_head() {
    let body = r#"{"error":{"message":"invalid key"}}"#;
    let mock = serve(move |_, stream| {
        stream
            .write_all(
                format!(
                    "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .unwrap();
    });
    let adapter = adapter(&mock);
    let (_, outcome) = collect(&adapter, &request(), &CancelFlag::new());
    match outcome {
        Err(ProviderError::Status { code, head }) => {
            assert_eq!(code, 401);
            assert!(head.contains("invalid"), "got {head:?}");
            assert!(!head.contains(API_KEY), "key leaked into head");
        }
        other => panic!("expected Status, got {other:?}"),
    }
}

#[test]
fn oversize_error_body_truncates_to_status() {
    let body = "e".repeat(3000);
    let mock = serve(move |_, stream| {
        stream
            .write_all(
                format!(
                    "HTTP/1.1 500 Internal Error\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .unwrap();
    });
    let adapter = adapter(&mock);
    let (_, outcome) = collect(&adapter, &request(), &CancelFlag::new());
    match outcome {
        Err(ProviderError::Status { code, head }) => {
            assert_eq!(code, 500);
            assert!(head.len() <= 2048, "head capped, got {}", head.len());
            assert!(!head.contains(API_KEY), "key leaked into head");
        }
        other => panic!("expected Status, got {other:?}"),
    }
}

#[test]
fn garbage_status_line_is_protocol_error() {
    let mock = serve(move |_, stream| {
        stream.write_all(b"NOTHTTP 200\r\n\r\n").unwrap();
    });
    let adapter = adapter(&mock);
    let (_, outcome) = collect(&adapter, &request(), &CancelFlag::new());
    assert!(
        matches!(outcome, Err(ProviderError::Protocol(_))),
        "got {outcome:?}"
    );
}

#[test]
fn stream_closing_after_content_is_a_marker_less_finish() {
    // A provider that finishes a turn by closing the stream after
    // the last delta (no `[DONE]`, no `finish_reason`) is a
    // marker-less completion: the parser finished cleanly and
    // content was delivered, so the turn returns `Ok(Stop)`.
    let body = sse_data(r#"{"choices":[{"delta":{"content":"half"},"finish_reason":null}]}"#);
    let mock = serve(move |_, stream| {
        stream
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .unwrap();
    });
    let adapter = adapter(&mock);
    let (chunks, outcome) = collect(&adapter, &request(), &CancelFlag::new());
    assert!(matches!(outcome, Ok(FinishReason::Stop)), "got {outcome:?}");
    assert_eq!(
        chunks,
        vec![Chunk::Text("half".to_string())],
        "got {chunks:?}"
    );
}

#[test]
fn stream_closing_with_no_content_is_still_truncated() {
    // A stream that closes without any deltas and without a
    // finish reason is genuinely truncated: the synthesis only
    // applies when content was already delivered.
    let body = sse_data(r#"{"choices":[{"delta":{},"finish_reason":null}]}"#);
    let mock = serve(move |_, stream| {
        stream
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .unwrap();
    });
    let adapter = adapter(&mock);
    let (chunks, outcome) = collect(&adapter, &request(), &CancelFlag::new());
    assert!(
        matches!(outcome, Err(ProviderError::Transport(_))),
        "got {outcome:?}"
    );
    assert!(chunks.is_empty(), "no content delivered, got {chunks:?}");
}

#[test]
fn unknown_finish_reason_is_protocol_error() {
    let body = [
        sse_data(r#"{"choices":[{"delta":{},"finish_reason":"bogus"}]}"#),
        "data: [DONE]\n\n".to_string(),
    ]
    .concat();
    let mock = serve(move |_, stream| {
        stream
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .unwrap();
    });
    let adapter = adapter(&mock);
    let (_, outcome) = collect(&adapter, &request(), &CancelFlag::new());
    assert!(
        matches!(outcome, Err(ProviderError::Protocol(_))),
        "got {outcome:?}"
    );
}

#[test]
fn broken_tool_schema_fails_before_any_byte_is_sent() {
    let mock = serve(move |_, stream| {
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
            .unwrap();
    });
    let adapter = adapter(&mock);
    let (_, outcome) = collect(
        &adapter,
        &ChatRequest {
            thinking: ThinkingLevel::Off,
            tools: vec![ToolDef {
                name: "bad".to_string(),
                description: "broken".to_string(),
                parameters_json: "{broken".to_string(),
            }],
            ..request()
        },
        &CancelFlag::new(),
    );
    assert!(
        matches!(outcome, Err(ProviderError::Protocol(_))),
        "got {outcome:?}"
    );
    assert!(
        mock.request
            .recv_timeout(Duration::from_millis(200))
            .is_err(),
        "no request may be sent"
    );
}

#[test]
fn path_prefix_is_honored() {
    let mock = serve(move |_, stream| {
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .unwrap();
    });
    let config = ProviderConfig::new(&format!("{}/v1", mock.base_url), API_KEY, "m");
    let adapter = OpenAiAdapter::new(&config).expect("prefix config binds");
    let (_, outcome) = collect(&adapter, &request(), &CancelFlag::new());
    // Empty body with no `[DONE]` is EOF-truncation: Transport.
    assert!(
        matches!(outcome, Err(ProviderError::Transport(_))),
        "got {outcome:?}"
    );
    let raw = mock.request.recv_timeout(RECV_BOUND).expect("request sent");
    assert!(
        raw.starts_with("POST /v1/chat/completions HTTP/1.1\r\n"),
        "got {raw:?}"
    );
}

#[test]
fn config_redaction_and_validation() {
    let config = ProviderConfig::new("http://127.0.0.1:9", API_KEY, "m");
    let debug = format!("{config:?}");
    assert!(!debug.contains(API_KEY), "key in Debug: {debug:?}");
    assert!(
        debug.contains("<redacted>"),
        "no redaction marker: {debug:?}"
    );
    let summary = config.redacted_summary();
    assert!(!summary.contains(API_KEY), "key in summary: {summary:?}");

    // `https://` binds since EVE-54 (vendored rustls upgrades the
    // socket at connect); only garbage schemes/hosts refuse.
    let tls = ProviderConfig::new("https://api.example.com", "k", "m");
    assert!(OpenAiAdapter::new(&tls).is_ok(), "https base refused");
    for base in [
        "ftp://host/x",
        "http://",
        "http:///v1",
        "http://[::1]:80",
        "http://host:abc",
        // Header-injection shapes: whitespace or CRLF in the host
        // or prefix would land in the request head verbatim.
        "http://ho st",
        "http://host\r\nX-Injected: 1",
        "http://user:pass@host",
        "http://host/v1?x=1",
        "http://host/v1#frag",
        "http://host/v1\r\nX-Injected: 1",
        "http://host/v\\1",
    ] {
        let config = ProviderConfig::new(base, "k", "m");
        assert!(
            OpenAiAdapter::new(&config).is_err(),
            "base accepted: {base:?}"
        );
    }
    // A credential carrying whitespace or controls would splice
    // extra headers into the request head; the adapter refuses
    // it before any socket opens.
    for key in ["k ey", "k\r\nX-Injected: 1", "k\u{7f}"] {
        let config = ProviderConfig::new("http://127.0.0.1:9", key, "m");
        assert!(
            OpenAiAdapter::new(&config).is_err(),
            "key accepted: {key:?}"
        );
    }
    let config = ProviderConfig::new("http://127.0.0.1:9", "k", "");
    assert!(OpenAiAdapter::new(&config).is_err(), "empty model accepted");
}

#[test]
fn sse_parser_is_segmentation_independent() {
    let body = b"data: {\"a\":1}\n\ndata: [DONE]\n\n: comment\n";
    let mut reference = SseParser::new();
    let expected = reference.push(body).expect("whole feed parses");
    // Every split point must reproduce the same line sequence.
    for split in 0..body.len() {
        let mut parser = SseParser::new();
        let mut lines = parser.push(&body[..split]).expect("first half parses");
        lines.extend(parser.push(&body[split..]).expect("second half parses"));
        assert_eq!(lines, expected, "split at {split}");
    }
    // Oversize lines and cut tails fail loudly.
    let mut parser = SseParser::new();
    assert!(parser.push(&vec![b'x'; 70 << 10]).is_err());
    let mut parser = SseParser::new();
    parser.push(b"data: partial").expect("buffered");
    assert!(parser.finish().is_err(), "cut tail must fail");
}

#[test]
fn list_models_returns_ids_and_sends_bearer() {
    let mock = serve(|_head, stream| {
        let body = r#"{"object":"list","data":[{"id":"b-model"},{"id":"a-model","owned_by":"x"}]}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(response.as_bytes()).expect("mock writes");
        stream.flush().expect("mock flushes");
    });
    let models = adapter(&mock).list_models().expect("lists");
    assert_eq!(models.len(), 2);
    assert_eq!(models[0].id, "b-model");
    let raw = mock.request.recv_timeout(RECV_BOUND).expect("request seen");
    assert!(raw.starts_with("GET /models HTTP/1.1"), "{raw}");
    assert!(
        raw.contains("Authorization: Bearer test-key-that-must-never-leak"),
        "{raw}"
    );
}

#[test]
fn list_models_401_surfaces_status_without_key() {
    let mock = serve(|_head, stream| {
        let body = r#"{"error":{"message":"bad key","type":"auth"}}"#;
        let response = format!(
            "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(response.as_bytes()).expect("mock writes");
        stream.flush().expect("mock flushes");
    });
    let error = adapter(&mock).list_models().unwrap_err();
    match error {
        ProviderError::Status { code, head } => {
            assert_eq!(code, 401);
            assert!(head.contains("bad key"), "{head}");
            assert!(!head.contains("test-key"), "{head}");
        }
        other => panic!("want Status, got {other:?}"),
    }
}

#[test]
fn parse_models_skips_bad_entries() {
    let body = br#"{"data":[{"id":"ok"},{"owned_by":"x"},{"id":42},{"id":""},{"id":"fine"}]}"#;
    let models = provider::parse_models(body).expect("parses");
    assert_eq!(models.len(), 2);
    assert_eq!(models[0].id, "ok");
    assert!(provider::parse_models(b"{}").is_err());
    assert!(provider::parse_models(b"nope").is_err());
}

#[test]
fn config_debug_redacts_key() {
    let config = ProviderConfig::new("http://127.0.0.1:9/", "sk-live-secret", "m");
    let debug = format!("{config:?}");
    let summary = config.redacted_summary();
    assert!(!debug.contains("sk-live-secret"), "{debug}");
    assert!(!summary.contains("sk-live-secret"), "{summary}");
    assert!(summary.contains("<redacted>"), "{summary}");
}

#[test]
fn trailing_slash_base_url_normalizes_prefix() {
    let mock = serve(move |_, stream| {
        let body = r#"{"object":"list","data":[]}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(response.as_bytes()).expect("mock writes");
        stream.flush().expect("mock flushes");
    });
    let config = ProviderConfig::new(&format!("{}/v1/", mock.base_url), API_KEY, "m");
    let adapter = OpenAiAdapter::new(&config).expect("slash config binds");
    let models = adapter.list_models().expect("lists");
    assert!(models.is_empty());
    let raw = mock.request.recv_timeout(RECV_BOUND).expect("request sent");
    assert!(
        raw.starts_with("GET /v1/models HTTP/1.1\r\n"),
        "got {raw:?}"
    );
}

/// The error body is a diagnostic, not a payload.
///
/// Before the fix the client read the whole declared body and
/// truncated only what it kept, so an endpoint that named a gigabyte
/// held the host there, reading, before it could report the status
/// it already had. The head is now bounded by the head cap and by a
/// peer that closes or stalls.
#[test]
fn an_error_body_is_bounded_by_the_head_not_by_its_declared_length() {
    let mock = serve(move |_, stream| {
        let mut body = b"unauthorized".to_vec();
        body.extend(std::iter::repeat(b'x').take(100_000));
        let head = format!(
            "HTTP/1.1 401 Unauthorized\r\nContent-Type: text/plain\r\nContent-Length: 1000000000\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(head.as_bytes()).unwrap();
        stream.write_all(&body).unwrap();
        stream.flush().unwrap();
        // The rest of the declared body never arrives. The client
        // must report the status it already has rather than wait for
        // a gigabyte.
        let mut byte = [0u8; 1];
        let _ = stream.read(&mut byte);
    });
    let mut config = ProviderConfig::new(&mock.base_url, API_KEY, "mock-model");
    // A short idle timeout keeps the fixture quick: the stall that
    // ends the head arrives at the socket's own deadline.
    config.idle_timeout = Duration::from_secs(2);
    let adapter = OpenAiAdapter::new(&config).expect("mock config binds");
    let (_, outcome) = collect(&adapter, &request(), &CancelFlag::new());
    match outcome {
        Err(ProviderError::Status { code, head }) => {
            assert_eq!(code, 401);
            assert!(head.contains("unauthorized"), "got {head:?}");
        }
        other => panic!("expected Status, got {other:?}"),
    }
}

/// A mock that accepts the connection, reads the request, and then
/// says nothing at all: the peer a provider fixture reaches while the
/// model is thinking, or when the endpoint is wedged. The connection
/// is held open, so the client sees a peer that is *quiet*, not one
/// that is gone — the two are different failures and the client has
/// to tell them apart.
fn serve_silent() -> Mock {
    let listener = TcpListener::bind("127.0.0.1:0").expect("mock binds loopback");
    let port = listener.local_addr().expect("mock has addr").port();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("mock accepts");
        stream
            .set_read_timeout(Some(RECV_BOUND))
            .expect("mock timeout");
        let mut head = Vec::new();
        let mut piece = [0u8; 1024];
        loop {
            let n = stream.read(&mut piece).expect("mock reads head");
            assert!(n > 0, "client closed before sending head");
            head.extend_from_slice(&piece[..n]);
            if head.windows(4).any(|window| window == b"\r\n\r\n") {
                break;
            }
        }
        tx.send(String::from_utf8_lossy(&head).into_owned())
            .expect("harness receives");
        // Hold the connection open without answering. The client is
        // waiting for a peer that never speaks.
        thread::sleep(Duration::from_secs(30));
    });
    Mock {
        base_url: format!("http://127.0.0.1:{port}"),
        request: rx,
    }
}

/// A silent provider hands the turn back instead of freezing the
/// caller: the read yields on a short poll, the heartbeat runs, and
/// the idle deadline still ends the turn.
///
/// The deadline is the point of the fixture. A read that waited out
/// the whole idle deadline froze the surface for as long as the
/// deadline allowed — no repaint, no keyboard, no stop — so the
/// provider's silence was the operator's problem. The read now
/// yields, and the deadline is measured from the last byte received,
/// so a quiet provider costs the caller a repaint and never more.
#[test]
fn a_silent_provider_yields_the_turn_and_still_honours_the_idle_deadline() {
    let mock = serve_silent();
    let mut config = ProviderConfig::new(&mock.base_url, API_KEY, "mock-model");
    // A short idle deadline keeps the fixture quick: the silence is
    // bounded, and the deadline is the one that ends the turn.
    config.idle_timeout = Duration::from_millis(400);
    let adapter = OpenAiAdapter::new(&config).expect("mock config binds");
    let mut heartbeats = 0_u32;
    let started = std::time::Instant::now();
    let outcome = adapter.stream_with_heartbeat(&request(), &CancelFlag::new(), &mut |event| {
        if let ProviderEvent::Heartbeat = event {
            heartbeats += 1;
        }
    });
    assert_eq!(
        outcome,
        Err(ProviderError::Timeout),
        "the idle deadline still ends a silent turn"
    );
    assert!(
        heartbeats >= 2,
        "the read yielded while the provider was silent, more than once: {heartbeats} heartbeats"
    );
    assert!(
        started.elapsed() >= Duration::from_millis(400),
        "the turn waited for the idle deadline, not for the poll: {:?}",
        started.elapsed()
    );
}

/// A stop pressed while the provider is quiet reaches the turn: the
/// read checks the flag on every poll, so the operator's Escape is
/// answered as a cancel and never as the idle timeout it raced with.
#[test]
fn a_cancel_during_the_silence_is_a_cancel_not_a_timeout() {
    let mock = serve_silent();
    let mut config = ProviderConfig::new(&mock.base_url, API_KEY, "mock-model");
    // A deadline far past the test's patience: only the cancel can
    // end this turn.
    config.idle_timeout = Duration::from_secs(30);
    let adapter = OpenAiAdapter::new(&config).expect("mock config binds");
    let cancel = CancelFlag::new();
    let mut heartbeats = 0_u32;
    let outcome = adapter.stream_with_heartbeat(&request(), &cancel, &mut |event| {
        if let ProviderEvent::Heartbeat = event {
            heartbeats += 1;
            cancel.cancel();
        }
    });
    assert_eq!(
        outcome,
        Err(ProviderError::Cancelled),
        "a stop during the silence is a cancel"
    );
    assert_eq!(heartbeats, 1, "the cancel ended the turn at once");
}

/// A provider that goes quiet *mid-stream* yields the same way: the
/// body read polls too, so the turn is not held hostage by a peer
/// that answered and then went quiet.
#[test]
fn a_provider_that_goes_quiet_mid_stream_yields_the_turn() {
    let body = sse_data(r#"{"choices":[{"delta":{"content":"hi"},"finish_reason":null}]}"#);
    let mock = serve(move |_, stream| {
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len() + 64
        );
        stream.write_all(head.as_bytes()).unwrap();
        stream.write_all(body.as_bytes()).unwrap();
        stream.flush().unwrap();
        // Then nothing: the peer stops talking with the turn half
        // answered, and the declared length says more is coming.
        thread::sleep(Duration::from_secs(30));
    });
    let mut config = ProviderConfig::new(&mock.base_url, API_KEY, "mock-model");
    config.idle_timeout = Duration::from_millis(400);
    let adapter = OpenAiAdapter::new(&config).expect("mock config binds");
    let mut chunks = Vec::new();
    let mut heartbeats = 0_u32;
    let outcome =
        adapter.stream_with_heartbeat(&request(), &CancelFlag::new(), &mut |event| match event {
            ProviderEvent::Chunk(chunk) => chunks.push(chunk),
            ProviderEvent::Heartbeat => heartbeats += 1,
        });
    assert_eq!(
        outcome,
        Err(ProviderError::Timeout),
        "the idle deadline ends a stream that went quiet"
    );
    assert!(
        chunks
            .iter()
            .any(|chunk| matches!(chunk, Chunk::Text(text) if text == "hi")),
        "the content that did arrive was delivered: {chunks:?}"
    );
    assert!(
        heartbeats >= 2,
        "the body read yielded while the peer was quiet: {heartbeats} heartbeats"
    );
}

/// A slow provider is not a silent one: the read polls while the
/// peer is thinking, and the pieces still arrive whole.
///
/// This is the regression the poll could have caused. A peer that
/// answers in pieces, with a gap between them, used to be read as one
/// long read; a poll that mistook the gap for a stall would truncate
/// the stream and lose the turn. The idle deadline is measured from
/// the last byte, so a gap shorter than the deadline is not a stall.
#[test]
fn a_slow_provider_is_still_streamed_whole() {
    let pieces = [
        sse_data(r#"{"choices":[{"delta":{"content":"one "},"finish_reason":null}]}"#),
        sse_data(r#"{"choices":[{"delta":{"content":"two "},"finish_reason":null}]}"#),
        sse_data(r#"{"choices":[{"delta":{"content":"three"},"finish_reason":null}]}"#),
        sse_data(r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#),
        "data: [DONE]\n\n".to_string(),
    ]
    .concat();
    let mock = serve(move |_, stream| {
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            pieces.len()
        );
        stream.write_all(head.as_bytes()).unwrap();
        stream.flush().unwrap();
        // The body in pieces, with a gap between them: the peer is
        // thinking, not gone.
        for piece in pieces.as_bytes().chunks(48) {
            stream.write_all(piece).unwrap();
            stream.flush().unwrap();
            thread::sleep(Duration::from_millis(120));
        }
    });
    let mut config = ProviderConfig::new(&mock.base_url, API_KEY, "mock-model");
    // A deadline longer than the whole exchange: the gaps are the
    // provider's pace, not a stall.
    config.idle_timeout = Duration::from_secs(5);
    let adapter = OpenAiAdapter::new(&config).expect("mock config binds");
    let (chunks, outcome) = collect(&adapter, &request(), &CancelFlag::new());
    assert_eq!(
        outcome,
        Ok(FinishReason::Stop),
        "a slow provider still streams to its end"
    );
    let text: String = chunks
        .iter()
        .filter_map(|chunk| match chunk {
            Chunk::Text(text) => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(text, "one two three", "the whole stream arrived: {text:?}");
}
