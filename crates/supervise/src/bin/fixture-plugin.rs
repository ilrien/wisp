//! Test-only subprocess fixture speaking the production plugin
//! protocol (EVE-16). One argv-selected behavior per process; every mode
//! is explicit and bounded. `park` modes block in `thread::park` (never
//! a sleep) until the supervisor kills them.
use pluginapi::{decode_frame, encode_frame, Frame, FrameKind, Payload, PluginProtocol, RpcError};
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

/// Runs the production handshake + echo dispatch (`tool/echo` only).
/// Returns the protocol state for continued dispatch, or exits the
/// process for terminal modes.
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

fn serve_calls(input: &mut impl BufRead, out: &mut impl Write, protocol: &mut PluginProtocol) -> ! {
    loop {
        let Some(line) = read_line(input, "fixture reads call") else {
            std::process::exit(0);
        };
        let frame = decode_frame(&line).expect("call decodes");
        let reply = protocol
            .receive(&frame, &["tool/echo"], |_, params| Ok(params.to_vec()))
            .expect("call dispatched");
        if let Some(reply) = reply {
            write_frame(out, &reply);
        }
    }
}

fn main() {
    let mode = std::env::args().nth(1).unwrap_or_else(|| "ok".to_string());
    let input = std::io::stdin();
    let mut input = input.lock();
    let output = std::io::stdout();
    let mut out = output.lock();
    match mode.as_str() {
        // Healthy plugin: handshake, then echo `tool/echo` until EOF.
        "ok" => {
            let mut protocol = serve_handshake(&mut input, &mut out);
            serve_calls(&mut input, &mut out, &mut protocol);
        }
        // Emit N notification frames immediately after the handshake,
        // before reading any call. This overfills the host's frame
        // channel, so the host must apply backpressure to the child
        // rather than buffering or dropping frames.
        "burst-notify" => {
            let n: usize = std::env::args()
                .nth(2)
                .and_then(|a| a.parse().ok())
                .expect("burst-notify needs a frame count");
            let mut protocol = serve_handshake(&mut input, &mut out);
            for i in 0..n {
                let frame = pluginapi::Frame::new(
                    pluginapi::FrameKind::Notification,
                    pluginapi::Payload::Event {
                        name: format!("burst/{i}"),
                        body: vec![b'x'; 8],
                    },
                )
                .expect("fixture builds a notification");
                write_frame(&mut out, &frame);
            }
            serve_calls(&mut input, &mut out, &mut protocol);
        }
        // A plugin that reports a *failure* for the first call and stays
        // alive to answer the next one. A refused tool call is an ordinary
        // outcome, not the end of the plugin's lifetime, and only a
        // fixture that outlives its own error can show that.
        "fail-then-ok" => {
            let mut protocol = serve_handshake(&mut input, &mut out);
            let mut failed = false;
            loop {
                let Some(line) = read_line(&mut input, "fixture reads call") else {
                    std::process::exit(0);
                };
                let frame = decode_frame(&line).expect("call decodes");
                let should_fail = !failed;
                let reply = protocol
                    .receive(&frame, &["tool/echo"], |_, params| {
                        if should_fail {
                            failed = true;
                            Err(RpcError {
                                code: -32_001,
                                message: "tool refused".to_string(),
                            })
                        } else {
                            Ok(params.to_vec())
                        }
                    })
                    .expect("call dispatched");
                if let Some(reply) = reply {
                    write_frame(&mut out, &reply);
                }
            }
        }
        // Answer the first call with a raw invalid error frame —
        // written as bytes, so an error message carrying a quote
        // goes out that the frozen token rule would refuse — and
        // keep answering calls afterwards. Proves the host settles
        // the first call as a per-call failure instead of dropping
        // the connection over it.
        "bad-error-then-ok" => {
            let mut protocol = serve_handshake(&mut input, &mut out);
            let mut bad = false;
            loop {
                let Some(line) = read_line(&mut input, "fixture reads call") else {
                    std::process::exit(0);
                };
                if !bad {
                    bad = true;
                    let frame = decode_frame(&line).expect("call decodes");
                    let id = match frame.payload {
                        pluginapi::Payload::Call { id, .. } => id,
                        _ => std::process::exit(6),
                    };
                    let raw = format!(
                        "{{\"error\":{{\"code\":-32000,\"message\":\"bad \\n value\"}},\"id\":\"{}\",\"jsonrpc\":\"2.0\"}}\n",
                        id
                    );
                    out.write_all(raw.as_bytes())
                        .expect("fixture writes raw error frame");
                    out.flush().expect("fixture flushes raw error frame");
                    let _ = &mut protocol;
                } else {
                    let frame = decode_frame(&line).expect("call decodes");
                    let reply = protocol
                        .receive(&frame, &["tool/echo"], |_, params| Ok(params.to_vec()))
                        .expect("call dispatched");
                    if let Some(reply) = reply {
                        write_frame(&mut out, &reply);
                    }
                }
            }
        }
        // Die before reading anything (supervisor sees exit-on-write or EOF).
        "exit-early" => {
            let code = std::env::args()
                .nth(2)
                .and_then(|code| code.parse::<i32>().ok())
                .unwrap_or(3);
            std::process::exit(code);
        }
        // Never answer the handshake: the deadline must fire.
        "hang-handshake" => std::thread::park(),
        // Fork a long-lived grandchild, record its pid at $2, complete the
        // handshake, then park. The supervisor's kill must take the whole
        // process group: a plugin that forks used to leave a descendant
        // running with the user's uid, env, and fds after a timeout, a
        // shutdown, or a Drop.
        "fork-park" => {
            let record = std::env::args().nth(2).expect("fork-park takes a pid file");
            let child = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg("sleep 120")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .expect("fork-park spawns");
            std::fs::write(&record, child.id().to_string()).expect("fork-park records pid");
            // The grandchild is the fixture's own child: hand it to init
            // rather than reaping it, so the test observes the supervisor's
            // group kill, not a wait() inside the fixture.
            std::mem::forget(child);
            let _protocol = serve_handshake(&mut input, &mut out);
            std::thread::park();
        }
        // Complete the handshake, then never answer a call.
        "hang-call" => {
            let _protocol = serve_handshake(&mut input, &mut out);
            std::thread::park();
        }
        // Complete the handshake, then stop draining stdin. A large
        // request can fill the pipe and exercise the host write deadline.
        "no-read-call" => {
            let _protocol = serve_handshake(&mut input, &mut out);
            std::thread::park();
        }
        // One garbage line, then park so the kill path is exercised.
        "garbage" => {
            out.write_all(b"this is not json\n")
                .expect("fixture writes garbage");
            out.flush().expect("fixture flushes garbage");
            std::thread::park();
        }
        // Write exactly N bytes to stderr, counting up so a host ring
        // keeping the *tail* is distinguishable from one keeping the
        // head. Then behave normally.
        "stderr-exact" => {
            let n: usize = std::env::args()
                .nth(2)
                .and_then(|a| a.parse().ok())
                .expect("stderr-exact needs a byte count");
            let payload: Vec<u8> = (0..n).map(|i| (i % 251) as u8).collect();
            std::io::stderr()
                .lock()
                .write_all(&payload)
                .expect("fixture writes stderr");
            let mut protocol = serve_handshake(&mut input, &mut out);
            serve_calls(&mut input, &mut out, &mut protocol);
        }
        // Flood stderr past any test cap, then behave: bounds are proven
        // on a live child, not inferred from a dead one.
        "stderr-flood" => {
            let noise = vec![b'n'; 1_048_576];
            std::io::stderr()
                .lock()
                .write_all(&noise)
                .expect("fixture floods stderr");
            let mut protocol = serve_handshake(&mut input, &mut out);
            serve_calls(&mut input, &mut out, &mut protocol);
        }
        // Exit with a status on the first call line (crash mid-session).
        "exit-on-call" => {
            let code = std::env::args()
                .nth(2)
                .and_then(|code| code.parse::<i32>().ok())
                .unwrap_or(7);
            let protocol = serve_handshake(&mut input, &mut out);
            let _ = read_line(&mut input, "fixture reads doomed call");
            let _ = protocol;
            std::process::exit(code);
        }
        // Handshake, then park even after stdin closes (stubborn: the
        // supervisor must kill after the grace window).
        "ignore-eof" => {
            let _protocol = serve_handshake(&mut input, &mut out);
            let mut sink = Vec::new();
            let _ = input.read_to_end(&mut sink);
            std::thread::park();
        }
        // Handshake, then exit cleanly at stdin EOF (cooperative).
        "exit-on-eof" => {
            let _protocol = serve_handshake(&mut input, &mut out);
            let mut sink = Vec::new();
            let _ = input.read_to_end(&mut sink);
            std::process::exit(0);
        }
        // Fork a long-lived grandchild, then exit cleanly when the host
        // closes stdin — the cooperative branch, with a descendant
        // attached. The record at $2 is "<grandchild> <self>". Shutdown
        // must NOT signal the group here: the plugin asked to leave, and
        // the pid that led the group is about to be reaped.
        "fork-exit-on-eof" => {
            let record = std::env::args()
                .nth(2)
                .expect("fork-exit-on-eof takes a pid file");
            let child = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg("sleep 120")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .expect("fork-exit-on-eof spawns");
            std::fs::write(&record, format!("{} {}", child.id(), std::process::id()))
                .expect("fork-exit-on-eof records pids");
            std::mem::forget(child);
            let _protocol = serve_handshake(&mut input, &mut out);
            let mut sink = Vec::new();
            let _ = input.read_to_end(&mut sink);
            std::process::exit(0);
        }
        // Answer calls with a 70 KiB success payload by hand (bypassing
        // the plugin-side budget): the frame fits the 1 MiB wire cap
        // but exceeds the host's 64 KiB per-call budget, so the host
        // must kill, never truncate. Reply ids mirror the call ids.
        "oversize-reply" => {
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
                .expect("70 KiB reply fits the wire cap");
                write_frame(&mut out, &reply);
            }
        }
        // Cooperative cancel: hold one call open, and when the
        // `eve/cancel` notification arrives, settle the pending call
        // with a cancel error and exit cleanly. Pipe order is not
        // guaranteed (the notify can precede the call bytes), so an
        // early cancel is remembered, not ignored: either
        // interleaving settles cooperatively and deterministically.
        "cancel-ack" => {
            let _protocol = serve_handshake(&mut input, &mut out);
            // Readiness handoff: the test polls this file, so the
            // cancel signal only fires after the call bytes crossed
            // the pipe (pipe causality proves the host-side write and
            // its stdin lock are done -- the signal deterministically
            // lands instead of racing the writer).
            let marker = std::env::args()
                .nth(2)
                .expect("cancel-ack takes a marker path");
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
                        std::fs::write(&marker, b"called").expect("cancel-ack writes marker");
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
            let reply = Frame::new(
                FrameKind::Response,
                Payload::Result {
                    id,
                    outcome: Err(RpcError {
                        code: -32_000,
                        message: "cancelled".to_string(),
                    }),
                },
            )
            .expect("cancel reply fits the wire cap");
            write_frame(&mut out, &reply);
            std::process::exit(0);
        }
        // Handshake, write the values of two environment variables the
        // host names, and exit. Two keys rather than one because the
        // property under test is layering, not presence: the extra pair a
        // supervisor carries must arrive *alongside* the inherited host
        // environment, not instead of it. A host that cleared the
        // environment before setting its pair would still deliver the
        // stamped key and lose everything else, which no assertion on the
        // stamped key alone would catch.
        "record-env" => {
            let _protocol = serve_handshake(&mut input, &mut out);
            let marker = std::env::args()
                .nth(2)
                .expect("record-env takes a marker path");
            let first = std::env::args()
                .nth(3)
                .expect("record-env takes a first key");
            let second = std::env::args()
                .nth(4)
                .expect("record-env takes a second key");
            let body = format!(
                "{}\n{}\n",
                std::env::var(&first).unwrap_or_default(),
                std::env::var(&second).unwrap_or_default()
            );
            std::fs::write(marker, body).expect("record-env writes what the child saw");
            std::process::exit(0);
        }
        other => {
            eprintln!("unknown fixture mode {other:?}");
            std::process::exit(65);
        }
    }
}
