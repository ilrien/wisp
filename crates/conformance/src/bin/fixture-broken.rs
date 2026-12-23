//! `fixture-broken`: deliberately broken plugin doubles, one
//! argv-selected fault per process (no env, no sleeps):
//!
//! - `bad-version`: handshake answers protocol `9.9.9`.
//! - `garbage`: one garbage line, then park.
//! - `hang-handshake`: park before reading the handshake.
//! - `exit-early [code]`: exit before reading anything.
//! - `exit-on-call [code]`: handshake, read one call, exit.
//! - `hang-call`: handshake, then park on calls.
//! - `oversize`: 70 KiB success to any call (frame-legal,
//!   over the 64 KiB host call budget — must kill).
//! - `wrong-id`: every reply carries an uncorrelated id.
//! - `error-always`: every `tool/*` call fails `-32000`.
//! - `provider-false-ack`: provider cancel returns false.
//! - `provider-nested-event`: event name occurs only in a nested value.
//! - `provider-trailing-event`: event object has trailing JSON.
use pluginapi::{decode_frame, encode_frame, Frame, FrameKind, Payload, PluginProtocol};
use std::io::{BufRead, Read, Write};

const MAX_LINE: u64 = 1_048_576;

fn read_line(input: &mut impl BufRead, what: &str) -> Option<Vec<u8>> {
    let mut line = Vec::new();
    let read = input
        .take(MAX_LINE)
        .read_until(b'\n', &mut line)
        .expect(what);
    if read == 0 {
        return None;
    }
    if line.last() != Some(&b'\n') {
        std::process::exit(64);
    }
    Some(line)
}

fn write_frame(out: &mut impl Write, frame: &Frame) {
    let line = encode_frame(frame).expect("fixture builds valid frames");
    out.write_all(line.as_bytes())
        .expect("fixture writes frame");
    out.flush().expect("fixture flushes frame");
}

fn reply_ok(out: &mut impl Write, id: String, body: Vec<u8>) {
    let frame = Frame::new(
        FrameKind::Response,
        Payload::Result {
            id,
            outcome: Ok(body),
        },
    )
    .expect("reply fits the wire cap");
    write_frame(out, &frame);
}

fn error_reply(out: &mut impl Write, id: String, code: i32, message: &str) {
    let frame = Frame::new(
        FrameKind::Response,
        Payload::Result {
            id,
            outcome: Err(pluginapi::RpcError {
                code,
                message: message.to_string(),
            }),
        },
    )
    .expect("error fits");
    write_frame(out, &frame);
}

/// Extracts the handshake id with a minimal string scan (the
/// host id is an opaque simple string; anything fancier exits
/// 64 rather than guessing).
fn handshake_id(line: &[u8]) -> String {
    let text = String::from_utf8(line.to_vec()).unwrap_or_default();
    let key = text
        .find("\"id\"")
        .unwrap_or_else(|| std::process::exit(64));
    let rest = &text[key + 4..];
    let colon = rest.find(':').unwrap_or_else(|| std::process::exit(64));
    let value = rest[colon + 1..].trim_start();
    let body = value
        .strip_prefix('"')
        .unwrap_or_else(|| std::process::exit(64));
    let mut id = String::new();
    let mut chars = body.chars();
    loop {
        match chars.next() {
            None => std::process::exit(64),
            Some('"') => break,
            Some('\\') => match chars.next() {
                None => std::process::exit(64),
                Some(c) => id.push(c),
            },
            Some(c) => id.push(c),
        }
    }
    if id.is_empty() || id.len() > 128 {
        std::process::exit(64);
    }
    id
}

fn serve_handshake(input: &mut impl BufRead, out: &mut impl Write) -> PluginProtocol {
    let mut protocol = PluginProtocol::default();
    let line = read_line(input, "fixture reads handshake").expect("handshake line");
    let frame = decode_frame(&line).expect("handshake decodes");
    let reply = protocol
        .receive(&frame, &[], |_, _| Ok(Vec::new()))
        .expect("handshake accepted")
        .expect("handshake replies");
    write_frame(out, &reply);
    protocol
}

fn code_arg(position: usize, default: i32) -> i32 {
    std::env::args()
        .nth(position)
        .and_then(|code| code.parse::<i32>().ok())
        .unwrap_or(default)
}

fn main() {
    let mode = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "exit-early".to_string());
    let input = std::io::stdin();
    let mut input = input.lock();
    let output = std::io::stdout();
    let mut out = output.lock();
    match mode.as_str() {
        "bad-version" => {
            let Some(line) = read_line(&mut input, "fixture reads handshake") else {
                std::process::exit(64);
            };
            let id = handshake_id(&line);
            let body = format!(
                "{{\"id\":{:?},\"jsonrpc\":\"2.0\",\"result\":{{\"protocol\":\"9.9.9\"}}}}\n",
                id
            );
            out.write_all(body.as_bytes())
                .expect("fixture writes bad version");
            out.flush().expect("fixture flushes");
            std::process::exit(0);
        }
        "garbage" => {
            out.write_all(b"this is not json\n")
                .expect("fixture writes garbage");
            out.flush().expect("fixture flushes garbage");
            std::thread::park();
        }
        "hang-handshake" => std::thread::park(),
        "exit-early" => {
            std::process::exit(code_arg(2, 3));
        }
        "exit-on-call" => {
            let code = code_arg(2, 7);
            let _protocol = serve_handshake(&mut input, &mut out);
            let _ = read_line(&mut input, "fixture reads doomed call");
            std::process::exit(code);
        }
        "hang-call" => {
            let _protocol = serve_handshake(&mut input, &mut out);
            std::thread::park();
        }
        "oversize" => {
            let _protocol = serve_handshake(&mut input, &mut out);
            loop {
                let Some(line) = read_line(&mut input, "fixture reads call") else {
                    std::process::exit(0);
                };
                let frame = decode_frame(&line).expect("call decodes");
                let Payload::Call { id, .. } = frame.payload else {
                    std::process::exit(64);
                };
                let reply = Frame::new(
                    FrameKind::Response,
                    Payload::Result {
                        id,
                        outcome: Ok(vec![0u8; 70 * 1024]),
                    },
                )
                .expect("70 KiB fits the wire cap");
                write_frame(&mut out, &reply);
            }
        }
        "wrong-id" => {
            let _protocol = serve_handshake(&mut input, &mut out);
            loop {
                let Some(line) = read_line(&mut input, "fixture reads call") else {
                    std::process::exit(0);
                };
                let frame = decode_frame(&line).expect("call decodes");
                let Payload::Call { .. } = frame.payload else {
                    std::process::exit(64);
                };
                let reply = Frame::new(
                    FrameKind::Response,
                    Payload::Result {
                        id: "never-correlates".to_string(),
                        outcome: Ok(b"wrong".to_vec()),
                    },
                )
                .expect("reply fits");
                write_frame(&mut out, &reply);
            }
        }
        "provider-false-ack" | "provider-nested-event" | "provider-trailing-event" => {
            let _protocol = serve_handshake(&mut input, &mut out);
            let mut first = true;
            loop {
                let Some(line) = read_line(&mut input, "provider call") else {
                    std::process::exit(0);
                };
                let frame = decode_frame(&line).expect("provider call decodes");
                let Payload::Call { id, method, .. } = frame.payload else {
                    std::process::exit(64);
                };
                let body = match (method.as_str(), first) {
                    ("provider/poll", true) => {
                        first = false;
                        match mode.as_str() {
                            "provider-nested-event" => {
                                br#"{"data":{"event":"text"},"other":1}"#.to_vec()
                            }
                            "provider-trailing-event" => {
                                br#"{"event":"text"} {"event":"text"}"#.to_vec()
                            }
                            _ => br#"{"event":"text"}"#.to_vec(),
                        }
                    }
                    ("provider/poll", false) => br#"{"event":"finish","reason":"stop"}"#.to_vec(),
                    ("provider/cancel", _) => br#"{"cancelled":false}"#.to_vec(),
                    _ => br#"{"event":"idle"}"#.to_vec(),
                };
                reply_ok(&mut out, id, body);
            }
        }
        "error-always" => {
            let mut protocol = serve_handshake(&mut input, &mut out);
            loop {
                let Some(line) = read_line(&mut input, "fixture reads call") else {
                    std::process::exit(0);
                };
                let frame = decode_frame(&line).expect("call decodes");
                let method_is_tool = matches!(&frame.payload, Payload::Call { method, .. } if method.starts_with("tool/"));
                if method_is_tool {
                    let Payload::Call { id, .. } = frame.payload else {
                        std::process::exit(64);
                    };
                    error_reply(&mut out, id, -32000, "broken");
                    continue;
                }
                let reply = protocol
                    .receive(&frame, &[], |_, _| Ok(Vec::new()))
                    .expect("call dispatched");
                if let Some(reply) = reply {
                    write_frame(&mut out, &reply);
                }
            }
        }
        other => {
            eprintln!("unknown fixture-broken mode {other:?}");
            std::process::exit(65);
        }
    }
}
