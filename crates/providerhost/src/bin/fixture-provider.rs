//! `fixture-provider`: scripted provider plugin speaking the
//! provider wire contract over the standard stdio framing.
//! Argv-driven (parallel-safe — no process env is read):
//!
//! ```text
//! fixture-provider <script-file> [die-after=N] [big] [endpoint=host:port]
//! ```
//!
//! - `die-after=N`: `exit(1)` on poll N+1 without replying
//!   (transport-death fixture).
//! - `big`: every poll returns a 128 KiB text event: frame-legal
//!   but over the 64 KiB call-output budget, so the supervisor
//!   kills us with `CallOutputLimit`.
//! - `endpoint=host:port`: the provider's own wire. A request the
//!   host hands over is written in this fixture's own request shape
//!   and put on this endpoint, which is what a contributed provider
//!   does with it.
//!
//! Script exhaustion yields `idle` forever. `eve/cancel`
//! notifications and `provider/cancel` calls both arm the
//! cancelled flag; the next poll then finishes `cancelled`.
//! The provider/cancel acknowledgement is the exact v0 success
//! object `{"cancelled":true}`.

use pluginapi::{decode_frame, encode_frame, Frame, FrameKind, Payload, PluginProtocol, RpcError};
use providerhost::wire;
use std::io::{BufRead as _, Read as _, Write as _};
use std::net::TcpStream;

const MAX_LINE: u64 = 1_048_576;
const BIG_EVENT_BYTES: usize = 128 * 1024;

struct Fixture {
    script: Vec<String>,
    pos: usize,
    polls: u64,
    die_after: Option<u64>,
    big_event: bool,
    cancelled: bool,
    endpoint: Option<String>,
}

impl Fixture {
    fn poll(&mut self, params: &[u8]) -> Result<Vec<u8>, RpcError> {
        wire::parse_poll_params(params).map_err(|message| RpcError {
            code: -32602,
            message,
        })?;
        self.polls += 1;
        if let Some(limit) = self.die_after {
            if self.polls > limit {
                std::process::exit(1);
            }
        }
        if self.big_event {
            return Ok(wire::text_event(&"e".repeat(BIG_EVENT_BYTES)));
        }
        if self.cancelled {
            return Ok(wire::finish_event("cancelled"));
        }
        let Some(line) = self.script.get(self.pos) else {
            return Ok(wire::idle_event());
        };
        self.pos += 1;
        let event = wire::parse_script(line.as_bytes()).map_err(|message| RpcError {
            code: -32602,
            message: format!("bad script: {message}"),
        })?;
        Ok(match event {
            wire::ScriptEvent::Text(data) => wire::text_event(&data),
            wire::ScriptEvent::ToolCall { id, name, args } => {
                wire::tool_call_event(&id, &name, &args)
            }
            wire::ScriptEvent::Finish(reason) => wire::finish_event(&reason),
            wire::ScriptEvent::Usage {
                prompt,
                completion,
                total,
                cache_read,
                cache_write,
            } => wire::usage_event(prompt, completion, total, cache_read, cache_write),
            wire::ScriptEvent::Idle => wire::idle_event(),
            wire::ScriptEvent::RunEnd => wire::run_end_event(),
        })
    }

    /// Takes the request the host hands over and puts it on this
    /// provider's own wire, in this provider's own request shape.
    ///
    /// A fixture with no endpoint has nowhere to put the request, so
    /// it refuses it: a provider that cannot answer says so rather
    /// than accepting a request it will drop.
    fn request(&mut self, params: &[u8]) -> Result<Vec<u8>, RpcError> {
        let request = wire::parse_request(params).map_err(|message| RpcError {
            code: -32602,
            message,
        })?;
        let Some(endpoint) = self.endpoint.clone() else {
            return Ok(wire::request_refused());
        };
        let rendered = render(&request);
        put_on_the_wire(&endpoint, &rendered)?;
        Ok(wire::request_ack())
    }

    fn cancel(&mut self) -> Vec<u8> {
        self.cancelled = true;
        wire::cancel_ack()
    }
}

/// This provider's own request shape.
///
/// Deliberately not the host's: a contributed provider writes the
/// request the way its endpoint wants it, and this endpoint wants
/// this.
fn render(request: &wire::Request) -> Vec<u8> {
    let mut out = String::new();
    out.push_str("{\"fixture-v1\":{\"model\":");
    out.push_str(&wire::esc(&request.model));
    out.push_str(",\"turns\":[");
    for (index, message) in request.messages.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str("{\"who\":");
        out.push_str(&wire::esc(&message.role));
        out.push_str(",\"text\":");
        out.push_str(&wire::esc(&message.content));
        if let Some(call) = &message.tool_call_id {
            out.push_str(",\"call\":");
            out.push_str(&wire::esc(call));
        }
        out.push('}');
    }
    out.push_str("],\"tools\":[");
    for (index, tool) in request.tools.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str("{\"name\":");
        out.push_str(&wire::esc(&tool.name));
        out.push_str(",\"about\":");
        out.push_str(&wire::esc(&tool.description));
        out.push_str(",\"schema\":");
        out.push_str(&wire::esc(&tool.schema));
        out.push('}');
    }
    out.push_str("]}}");
    out.into_bytes()
}

/// Puts the rendered request on the provider's own wire.
fn put_on_the_wire(endpoint: &str, body: &[u8]) -> Result<(), RpcError> {
    let mut stream = TcpStream::connect(endpoint).map_err(|error| RpcError {
        code: -32000,
        message: format!("endpoint refused: {error}"),
    })?;
    let head = format!(
        "POST /v1/chat HTTP/1.1\r\nHost: {endpoint}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    stream
        .write_all(head.as_bytes())
        .and_then(|()| stream.write_all(body))
        .and_then(|()| stream.flush())
        .map_err(|error| RpcError {
            code: -32000,
            message: format!("endpoint write failed: {error}"),
        })
}

fn read_line(input: &mut std::io::StdinLock<'_>, what: &str) -> Option<Vec<u8>> {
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

fn write_frame(out: &mut std::io::StdoutLock<'_>, frame: &Frame) {
    let line = encode_frame(frame).expect("fixture builds valid frames");
    out.write_all(line.as_bytes())
        .expect("fixture writes frame");
    out.flush().expect("fixture flushes frame");
}

fn reply(out: &mut std::io::StdoutLock<'_>, id: String, outcome: Result<Vec<u8>, RpcError>) {
    // Unencodable handler output still settles the call: a small
    // `-32603 invalid_handler_output` replaces the oversize bytes
    // under the SAME correlation id (mirrors the transport
    // fallback), so the outstanding call settles and the child
    // stays alive.
    let line = encode_frame(
        &Frame::new(
            FrameKind::Response,
            Payload::Result {
                id: id.clone(),
                outcome,
            },
        )
        .expect("reply frame validates"),
    )
    .unwrap_or_else(|_| {
        encode_frame(
            &Frame::new(
                FrameKind::Response,
                Payload::Result {
                    id,
                    outcome: Err(RpcError {
                        code: -32603,
                        message: "invalid_handler_output".into(),
                    }),
                },
            )
            .expect("fallback reply encodes"),
        )
        .expect("fallback reply encodes")
    });
    out.write_all(line.as_bytes())
        .expect("fixture writes frame");
    out.flush().expect("fixture flushes frame");
}

fn main() {
    let mut args = std::env::args().skip(1);
    let script_path = args
        .next()
        .expect("usage: fixture-provider <script> [die-after=N] [big]");
    let mut die_after = None;
    let mut big_event = false;
    let mut endpoint = None;
    for flag in args {
        if let Some(n) = flag.strip_prefix("die-after=") {
            die_after = Some(n.parse::<u64>().expect("die-after=N is an integer"));
        } else if let Some(address) = flag.strip_prefix("endpoint=") {
            endpoint = Some(address.to_string());
        } else if flag == "big" {
            big_event = true;
        } else {
            panic!("unknown fixture flag: {flag}");
        }
    }
    let script_text = std::fs::read_to_string(&script_path).expect("fixture reads its script file");
    let script: Vec<String> = script_text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect();
    let mut fixture = Fixture {
        script,
        pos: 0,
        polls: 0,
        die_after,
        big_event,
        cancelled: false,
        endpoint,
    };
    // Synchronous handshake (no calls exist before it).
    let output = std::io::stdout();
    let mut out = output.lock();
    {
        let input = std::io::stdin();
        let mut input = input.lock();
        let line = read_line(&mut input, "fixture reads handshake").expect("handshake line");
        let frame = decode_frame(&line).unwrap_or_else(|_| std::process::exit(64));
        let reply_frame = PluginProtocol::default()
            .receive(&frame, &[], |_, _| Ok(Vec::new()))
            .unwrap_or_else(|_| std::process::exit(64))
            .expect("handshake replies");
        write_frame(&mut out, &reply_frame);
    }
    // Sequential dispatch: handlers answer instantly, so the loop
    // never stalls cancel delivery (no worker thread needed).
    let input = std::io::stdin();
    let mut input = input.lock();
    loop {
        let Some(line) = read_line(&mut input, "fixture reads call") else {
            std::process::exit(0);
        };
        let frame = decode_frame(&line).unwrap_or_else(|_| std::process::exit(64));
        match frame.payload {
            Payload::Call { id, method, params } => match method.as_str() {
                "provider/poll" => reply(&mut out, id, fixture.poll(&params)),
                "provider/request" => reply(&mut out, id, fixture.request(&params)),
                "provider/cancel" => reply(&mut out, id, Ok(fixture.cancel())),
                _ => reply(&mut out, id, Err(RpcError::unknown_method())),
            },
            Payload::Event { name, .. } if name == "eve/cancel" => {
                fixture.cancelled = true;
            }
            Payload::Event { .. } => {}
            _ => std::process::exit(64),
        }
    }
}
