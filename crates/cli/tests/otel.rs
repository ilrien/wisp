//! Offline OTel export tests (`docs/design/otel-instrumentation-v0.md`):
//! a loopback OTLP/HTTP receiver captures the JSON body of a scripted
//! demo turn, and disabled/unreachable configurations never fail a turn.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;

fn wisp() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_wisp"))
}

fn root(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "wisp-otel-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    root
}

struct Capture {
    bodies: Arc<Mutex<Vec<String>>>,
    paths: Arc<Mutex<Vec<String>>>,
    endpoint: String,
    handle: Option<thread::JoinHandle<()>>,
}

/// Loopback OTLP/HTTP receiver capturing `requests` POSTs.
fn listen(requests: usize) -> Capture {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let paths = Arc::new(Mutex::new(Vec::new()));
    let store = Arc::clone(&bodies);
    let path_store = Arc::clone(&paths);
    let handle = thread::spawn(move || {
        for _ in 0..requests {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            let mut complete: Option<(usize, usize)> = None;
            loop {
                match stream.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => raw.extend_from_slice(&buf[..n]),
                }
                if complete.is_none() {
                    if let Some(at) = raw
                        .windows(4)
                        .position(|window| window.iter().eq(b"\r\n\r\n".iter()))
                    {
                        let head = String::from_utf8_lossy(&raw[..at]).to_string();
                        let length = head
                            .lines()
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                if name.eq_ignore_ascii_case("content-length") {
                                    value.trim().parse::<usize>().ok()
                                } else {
                                    None
                                }
                            })
                            .unwrap_or(0);
                        let path = head
                            .lines()
                            .next()
                            .and_then(|line| line.split_whitespace().nth(1))
                            .unwrap_or("")
                            .to_string();
                        path_store.lock().unwrap().push(path);
                        complete = Some((at + 4, length));
                    }
                }
                if let Some((body_at, length)) = complete {
                    if raw.len() >= body_at + length {
                        let body = raw[body_at..body_at + length].to_vec();
                        store
                            .lock()
                            .unwrap()
                            .push(String::from_utf8_lossy(&body).to_string());
                        break;
                    }
                }
            }
            let _ = stream.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
            );
            let _ = stream.flush();
        }
    });
    Capture {
        bodies,
        paths,
        endpoint: format!("http://{addr}"),
        handle: Some(handle),
    }
}

fn run_headless(root: &PathBuf, session: &str, envs: &[(&str, &str)]) -> std::process::Output {
    let mut command = Command::new(wisp());
    command
        .args(["run", "--headless"])
        .arg(root)
        .arg(session)
        .env_remove("OTEL_EXPORTER_OTLP_ENDPOINT")
        .env_remove("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT")
        .env_remove("OTEL_EXPORTER_OTLP_HEADERS")
        .env_remove("OTEL_EXPORTER_OTLP_TRACES_HEADERS")
        .env_remove("OTEL_EXPORTER_OTLP_PROTOCOL")
        .env_remove("OTEL_EXPORTER_OTLP_TRACES_PROTOCOL")
        .env_remove("OTEL_TRACES_SAMPLER")
        .env_remove("OTEL_TRACES_SAMPLER_ARG");
    for (key, value) in envs {
        command.env(key, value);
    }
    command.output().expect("wisp runs")
}

fn field_after<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let marker = format!("\"{key}\":\"");
    let at = text.find(&marker)?;
    let rest = &text[at + marker.len()..];
    Some(&rest[..rest.find('"')?])
}

#[derive(Debug)]
struct SpanView {
    name: String,
    trace_id: String,
    span_id: String,
    parent: Option<String>,
}

fn extract_spans(body: &str) -> Vec<SpanView> {
    body.split("{\"traceId\":\"")
        .skip(1)
        .map(|chunk| {
            let trace_id = chunk[..chunk.find('"').unwrap()].to_string();
            let span_id = field_after(chunk, "spanId").unwrap_or("").to_string();
            let parent = field_after(chunk, "parentSpanId").map(str::to_string);
            let name = field_after(chunk, "name").unwrap_or("").to_string();
            SpanView {
                name,
                trace_id,
                span_id,
                parent,
            }
        })
        .collect()
}

#[test]
fn scripted_turn_exports_nested_spans_over_otlp_json() {
    let capture = listen(1);
    let root = root("turn");
    let out = run_headless(
        &root,
        "s-otel-1",
        &[("OTEL_EXPORTER_OTLP_ENDPOINT", &capture.endpoint)],
    );
    assert!(
        out.status.success(),
        "run failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    capture.handle.unwrap().join().unwrap();
    assert_eq!(capture.paths.lock().unwrap()[0], "/v1/traces");
    let bodies = capture.bodies.lock().unwrap();
    let body = &bodies[0];
    for expected in [
        "\"service.name\"",
        "\"stringValue\":\"wisp\"",
        "\"name\":\"wisp.session\"",
        "\"name\":\"wisp.turn\"",
        "\"name\":\"wisp.tool_call\"",
        "\"key\":\"session.id\",\"value\":{\"stringValue\":\"s-otel-1\"}",
        "\"key\":\"tool.name\",\"value\":{\"stringValue\":\"tool/read\"}",
        "\"key\":\"outcome\",\"value\":{\"stringValue\":\"settled\"}",
        "\"key\":\"duration_ms\",\"value\":{\"intValue\":",
        "\"key\":\"turn.number\",\"value\":{\"intValue\":\"1\"}",
    ] {
        assert!(body.contains(expected), "missing {expected} in {body}");
    }
    let spans = extract_spans(body);
    let session = spans
        .iter()
        .find(|span| span.name == "wisp.session")
        .expect("session span");
    let turn = spans
        .iter()
        .find(|span| span.name == "wisp.turn")
        .expect("turn span");
    let tool = spans
        .iter()
        .find(|span| span.name == "wisp.tool_call")
        .expect("tool span");
    assert_eq!(session.parent, None);
    assert_eq!(session.trace_id.len(), 32);
    assert_eq!(session.span_id.len(), 16);
    assert_eq!(turn.parent.as_deref(), Some(session.span_id.as_str()));
    assert_eq!(tool.parent.as_deref(), Some(turn.span_id.as_str()));
    assert!(spans.iter().all(|span| span.trace_id == session.trace_id));
}

#[test]
fn traces_endpoint_is_used_verbatim() {
    let capture = listen(1);
    let root = root("traces-env");
    let endpoint = format!("{}/custom/traces", capture.endpoint);
    let out = run_headless(
        &root,
        "s-otel-2",
        &[("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT", &endpoint)],
    );
    assert!(
        out.status.success(),
        "run failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    capture.handle.unwrap().join().unwrap();
    assert_eq!(capture.paths.lock().unwrap()[0], "/custom/traces");
}

#[test]
fn no_endpoint_records_nothing_and_opens_no_socket() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let root = root("off");
    let out = run_headless(&root, "s-otel-3", &[]);
    assert!(
        out.status.success(),
        "run failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    match listener.accept() {
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
        other => panic!("disabled export opened a socket: {other:?}"),
    }
}

#[test]
fn unreachable_endpoint_never_fails_the_turn() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    let root = root("dead");
    let endpoint = format!("http://{addr}");
    let out = run_headless(
        &root,
        "s-otel-4",
        &[("OTEL_EXPORTER_OTLP_ENDPOINT", &endpoint)],
    );
    assert!(
        out.status.success(),
        "turn failed with unreachable exporter: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("outcome=Some(Completed)"), "{stdout}");
}

#[test]
fn span_ids_differ_between_runs() {
    let first = listen(1);
    let root_a = root("ids-a");
    let out_a = run_headless(
        &root_a,
        "s-otel-5a",
        &[("OTEL_EXPORTER_OTLP_ENDPOINT", &first.endpoint)],
    );
    assert!(out_a.status.success());
    first.handle.unwrap().join().unwrap();
    let second = listen(1);
    let root_b = root("ids-b");
    let out_b = run_headless(
        &root_b,
        "s-otel-5b",
        &[("OTEL_EXPORTER_OTLP_ENDPOINT", &second.endpoint)],
    );
    assert!(out_b.status.success());
    second.handle.unwrap().join().unwrap();
    let body_a = first.bodies.lock().unwrap()[0].clone();
    let body_b = second.bodies.lock().unwrap()[0].clone();
    let spans_a = extract_spans(&body_a);
    let spans_b = extract_spans(&body_b);
    let session_a = spans_a
        .iter()
        .find(|span| span.name == "wisp.session")
        .unwrap();
    let session_b = spans_b
        .iter()
        .find(|span| span.name == "wisp.session")
        .unwrap();
    assert_ne!(session_a.span_id, session_b.span_id);
    assert_ne!(session_a.trace_id, session_b.trace_id);
    let turn_a = spans_a
        .iter()
        .find(|span| span.name == "wisp.turn")
        .unwrap();
    let turn_b = spans_b
        .iter()
        .find(|span| span.name == "wisp.turn")
        .unwrap();
    assert_ne!(turn_a.span_id, turn_b.span_id);
}

#[test]
fn grpc_protocol_disables_json_export() {
    let capture = listen(1);
    let root = root("protocol");
    let out = run_headless(
        &root,
        "s-otel-6",
        &[
            ("OTEL_EXPORTER_OTLP_ENDPOINT", &capture.endpoint),
            ("OTEL_EXPORTER_OTLP_PROTOCOL", "grpc"),
        ],
    );
    assert!(out.status.success());
    // No request should arrive; a bounded non-blocking check is enough
    // because the child has already exited.
    thread::sleep(std::time::Duration::from_millis(50));
    assert!(capture.bodies.lock().unwrap().is_empty());
    drop(capture);
}
