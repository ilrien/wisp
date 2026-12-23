//! `fixture-good`: healthy plugin double for the conformance
//! runner's own matrix. Argv-selected mode (no env, no sleeps,
//! parallel-safe):
//!
//! - `echo`: handshake, `tool/echo` echo, exit 0 at EOF.
//! - `cancel-ack`: hold one call; settle cooperatively when
//!   `eve/cancel` arrives, remembering an early notify (either
//!   pipe interleaving settles — the EVE-16 proof).
//! - `provider`: poll1 text, poll2 finish/stop, then run_end;
//!   cancel arms `finish`/`cancelled`.
//! - `stubborn`: handshake, drain stdin, park (passes
//!   `kill-after-grace`, fails `clean-eof` by design).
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

fn main() {
    let mode = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "echo".to_string());
    let input = std::io::stdin();
    let mut input = input.lock();
    let output = std::io::stdout();
    let mut out = output.lock();
    match mode.as_str() {
        "echo" => {
            let mut protocol = serve_handshake(&mut input, &mut out);
            loop {
                let Some(line) = read_line(&mut input, "fixture reads call") else {
                    std::process::exit(0);
                };
                let frame = decode_frame(&line).expect("call decodes");
                let reply = protocol
                    .receive(&frame, &["tool/echo"], |_, params| Ok(params.to_vec()))
                    .expect("call dispatched");
                if let Some(reply) = reply {
                    write_frame(&mut out, &reply);
                }
            }
        }
        "cancel-ack" => {
            serve_handshake(&mut input, &mut out);
            let mut pending: Option<String> = None;
            let mut cancelled_early = false;
            loop {
                let Some(line) = read_line(&mut input, "fixture reads signal") else {
                    std::process::exit(0);
                };
                let frame = decode_frame(&line).expect("signal decodes");
                match frame.payload {
                    Payload::Call { id, .. } if pending.is_none() => {
                        pending = Some(id);
                        if cancelled_early {
                            break;
                        }
                    }
                    Payload::Call { .. } => std::process::exit(64),
                    Payload::Event { name, .. } if name == "eve/cancel" => {
                        if pending.is_some() {
                            break;
                        }
                        cancelled_early = true;
                    }
                    _ => {}
                }
            }
            let id = pending.expect("cancel-ack settles a pending call");
            let frame = Frame::new(
                FrameKind::Response,
                Payload::Result {
                    id,
                    outcome: Err(pluginapi::RpcError {
                        code: -32000,
                        message: "cancelled".to_string(),
                    }),
                },
            )
            .expect("cancel reply fits");
            write_frame(&mut out, &frame);
            std::process::exit(0);
        }
        "provider" => {
            serve_handshake(&mut input, &mut out);
            let mut polls: u64 = 0;
            let mut cancelled = false;
            loop {
                let Some(line) = read_line(&mut input, "fixture reads call") else {
                    std::process::exit(0);
                };
                let frame = decode_frame(&line).expect("call decodes");
                match frame.payload {
                    Payload::Call { id, method, params } => match method.as_str() {
                        "provider/poll" => {
                            if !params.windows(8).any(|w| w == b"\"now_ms\"") {
                                let frame = Frame::new(
                                    FrameKind::Response,
                                    Payload::Result {
                                        id,
                                        outcome: Err(pluginapi::RpcError {
                                            code: conformance::PROVIDER_MISSING_NOW_MS.0,
                                            message: conformance::PROVIDER_MISSING_NOW_MS
                                                .1
                                                .to_string(),
                                        }),
                                    },
                                )
                                .expect("error fits");
                                write_frame(&mut out, &frame);
                                continue;
                            }
                            polls += 1;
                            let body = if cancelled {
                                cancelled = false;
                                "{\"event\":\"finish\",\"reason\":\"cancelled\"}"
                                    .as_bytes()
                                    .to_vec()
                            } else {
                                match polls {
                                    1 => {
                                        "{\"event\":\"text\",\"data\":\"aGk=\"}".as_bytes().to_vec()
                                    }
                                    2 => "{\"event\":\"finish\",\"reason\":\"stop\"}"
                                        .as_bytes()
                                        .to_vec(),
                                    _ => "{\"event\":\"run_end\"}".as_bytes().to_vec(),
                                }
                            };
                            reply_ok(&mut out, id, body);
                        }
                        "provider/cancel" => {
                            cancelled = true;
                            reply_ok(&mut out, id, br#"{"cancelled":true}"#.to_vec());
                        }
                        _ => {
                            let frame = Frame::new(
                                FrameKind::Response,
                                Payload::Result {
                                    id,
                                    outcome: Err(pluginapi::RpcError::unknown_method()),
                                },
                            )
                            .expect("error fits");
                            write_frame(&mut out, &frame);
                        }
                    },
                    Payload::Event { name, .. } if name == "eve/cancel" => {
                        cancelled = true;
                    }
                    Payload::Event { .. } => {}
                    _ => std::process::exit(64),
                }
            }
        }
        "stubborn" => {
            serve_handshake(&mut input, &mut out);
            let mut sink = Vec::new();
            use std::io::Read;
            let _ = input.read_to_end(&mut sink);
            std::thread::park();
        }
        other => {
            eprintln!("unknown fixture-good mode {other:?}");
            std::process::exit(65);
        }
    }
}
