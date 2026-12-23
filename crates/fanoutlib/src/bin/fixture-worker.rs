//! Test-only worker fixture: a real subprocess that speaks the production
//! plugin protocol and answers one `subagent/run` call per fan-out. One
//! argv-selected behavior per process; every mode is explicit and bounded.
//! `park` modes block in `thread::park` (never a sleep) until the supervisor
//! kills them, so a test never waits on a clock for a child to misbehave.
//!
//! Arguments: `[<mode>] [--session-root <dir>] [--session <id>]
//! [--pid <file>] [--marker <file>]`. The worker argv contract a fan-out
//! appends is parsed and refused when it is malformed, exactly as a real
//! worker would: a fan-out that pointed this fixture at the wrong place
//! must fail loudly, not answer the wrong brief.
use fanoutlib::{Brief, ERR_BRIEF, RUN_METHOD};
use pluginapi::{
    decode_frame, encode_frame, Frame, FrameKind, Payload, PluginProtocol, RpcError,
    MAX_FRAME_BYTES,
};
use std::io::{BufRead, Read, Write};
use std::path::Path;

const MAX_LINE: u64 = 1_048_576;

/// Parsed worker argv.
#[derive(Debug, Default)]
struct Args {
    mode: Option<String>,
    session_root: Option<String>,
    session: Option<String>,
    pid_record: Option<String>,
    marker: Option<String>,
}

fn parse_args() -> Args {
    let mut args = Args::default();
    let mut raw = std::env::args().skip(1);
    while let Some(flag) = raw.next() {
        match flag.as_str() {
            "--session-root" => args.session_root = raw.next(),
            "--session" => args.session = raw.next(),
            "--pid" => args.pid_record = raw.next(),
            "--marker" => args.marker = raw.next(),
            other if other.starts_with("--") => {
                eprintln!("unknown worker flag {other:?}");
                std::process::exit(64);
            }
            other => {
                if args.mode.is_some() {
                    eprintln!("two worker modes: {other:?}");
                    std::process::exit(64);
                }
                args.mode = Some(other.to_string());
            }
        }
    }
    args
}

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

/// The healthy worker's answer: bounded text naming the task it was given,
/// so a test can prove the parent handed over what it promised.
fn brief_echo(_method: &str, params: &[u8]) -> Result<Vec<u8>, RpcError> {
    let brief = Brief::decode(params).map_err(|error| RpcError {
        code: ERR_BRIEF,
        message: error.to_string(),
    })?;
    let task = String::from_utf8_lossy(&brief.task);
    let first = task.lines().next().unwrap_or_default();
    Ok(format!("worker done: {first}\n").into_bytes())
}

/// Reads the depth the parent stamped on this worker from the
/// `ChildStarted` record in the parent's child-journal for this
/// worker. A user session has no parent and no child journal, which
/// reads as depth 0 -- the trusted root the cap was designed around.
/// A worker that deleted its own child journal has lost the stamp and
/// the audit trail is the parent's own `Spawned` record, so a missing
/// or unreadable journal also reads as depth 0: the fixture is here
/// to verify the stamp is wired, not to police what the stamp says.
///
/// The child journal lives at `<parent_root>/handoffs/children/<session>`,
/// where `<parent_root>` is the root that owns the `workers/<session>`
/// directory this process is running under.
fn read_stamped_depth(root: &Path, session: &str) -> String {
    let Some(parent_root) = root.parent().and_then(|p| p.parent()) else {
        return String::new();
    };
    let Ok(session_id) = corelib::SessionId::new(session) else {
        return String::new();
    };
    let journal_dir = parent_root
        .join(fanoutlib::HANDOFF_DIR)
        .join("children")
        .join(session);
    let Ok(records) = subagents::read_records(&journal_dir, &session_id) else {
        return String::new();
    };
    records
        .iter()
        .find_map(|record| match record {
            subagents::HandoffRecord::ChildStarted { depth, .. } => Some(*depth),
            _ => None,
        })
        .unwrap_or(0)
        .to_string()
}

/// Cooperative cancel: park until `eve/cancel` arrives, then settle the
/// pending call as cancelled. Pipe causality (the marker) orders the test's
/// signal against the call, so this never depends on timing.
fn cancel_ack(input: &mut impl BufRead, out: &mut impl Write, marker: &str) -> ! {
    let _protocol = serve_handshake(input, out);
    let mut pending: Option<String> = None;
    let mut cancelled_early = false;
    loop {
        let Some(line) = read_line(input, "fixture reads signal") else {
            std::process::exit(0);
        };
        let frame = decode_frame(&line).expect("signal decodes");
        match frame.payload {
            Payload::Call { id, .. } if pending.is_none() => {
                pending = Some(id);
                std::fs::write(marker, b"called").expect("cancel-ack writes marker");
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
    write_frame(out, &reply);
    std::process::exit(0);
}

fn main() {
    let args = parse_args();
    let mode = args.mode.clone().unwrap_or_else(|| "ok".to_string());
    if let Some(path) = args.pid_record.as_ref() {
        std::fs::write(path, std::process::id().to_string()).expect("fixture records its pid");
    }
    // A fan-out always hands a worker its own session root and identity.
    // Refusing a malformed contract here is what makes "the worker got what
    // the parent promised" a checked fact rather than an assumption.
    if args.session_root.is_none() || args.session.is_none() {
        eprintln!("worker needs --session-root <dir> --session <id>");
        std::process::exit(64);
    }
    let input = std::io::stdin();
    let mut input = input.lock();
    let output = std::io::stdout();
    let mut out = output.lock();
    match mode.as_str() {
        // The healthy worker: handshake, answer one bounded brief, then
        // drain stdin so the supervisor's shutdown is a clean exit.
        "ok" => {
            let mut protocol = serve_handshake(&mut input, &mut out);
            loop {
                let Some(line) = read_line(&mut input, "fixture reads call") else {
                    std::process::exit(0);
                };
                let frame = decode_frame(&line).expect("call decodes");
                if let Some(reply) = protocol
                    .receive(&frame, &[RUN_METHOD], brief_echo)
                    .expect("call dispatched")
                {
                    write_frame(&mut out, &reply);
                }
            }
        }
        // Die on the first call line: the parent must settle this worker
        // failed, not wait for a reply that can never come.
        "exit-on-call" => {
            let _protocol = serve_handshake(&mut input, &mut out);
            let _ = read_line(&mut input, "fixture reads doomed call");
            std::process::exit(7);
        }
        // One fan-out, two behaviors: the worker whose durable identity
        // names it a doomed sibling dies on its call, and every other
        // worker in the same fan-out answers. A parent must be able to
        // settle one dead worker without disturbing the rest.
        "sibling-dies" => {
            let session = args.session.clone().unwrap_or_default();
            if session.contains("doomed") {
                let _protocol = serve_handshake(&mut input, &mut out);
                let _ = read_line(&mut input, "fixture reads doomed call");
                std::process::exit(7);
            }
            let mut protocol = serve_handshake(&mut input, &mut out);
            loop {
                let Some(line) = read_line(&mut input, "fixture reads call") else {
                    std::process::exit(0);
                };
                let frame = decode_frame(&line).expect("call decodes");
                if let Some(reply) = protocol
                    .receive(&frame, &[RUN_METHOD], brief_echo)
                    .expect("call dispatched")
                {
                    write_frame(&mut out, &reply);
                }
            }
        }
        // Handshake, then never answer: the call deadline must fire and the
        // supervisor must kill and reap.
        "hang-call" => {
            let _protocol = serve_handshake(&mut input, &mut out);
            std::thread::park();
        }
        "cancel-ack" => {
            let marker = args.marker.expect("cancel-ack takes a --marker path");
            cancel_ack(&mut input, &mut out, &marker);
        }
        // Handshake, record the depth the parent stamped into this worker's
        // handoff journal, and exit. An empty file means the parent
        // stamped nothing, which is the whole defect this mode exists to
        // catch: the fan-out depth guard reads a record only the parent
        // can write, so an unwired stamp leaves every nested fan-out
        // believing it is the first one. Reading from the journal
        // (rather than from a variable in this worker's own environment)
        // is what makes the stamp parent-enforced -- a worker that
        // clears its own env cannot clear the journal record its
        // parent wrote.
        "record-depth" => {
            let marker = args.marker.expect("record-depth takes a --marker path");
            let session_root = args
                .session_root
                .as_deref()
                .expect("record-depth needs --session-root");
            let session = args
                .session
                .as_deref()
                .expect("record-depth needs --session");
            let mut protocol = serve_handshake(&mut input, &mut out);
            // Written before the call is read, so a missing stamp stays
            // distinguishable from a worker that never ran at all: an empty
            // file means the parent stamped nothing, a missing file means
            // nobody started.
            let depth = read_stamped_depth(Path::new(session_root), session);
            std::fs::write(marker, depth).expect("record-depth writes the depth it saw");
            let Some(line) = read_line(&mut input, "fixture reads call") else {
                std::process::exit(0);
            };
            let frame = decode_frame(&line).expect("call decodes");
            if let Some(reply) = protocol
                .receive(&frame, &[RUN_METHOD], brief_echo)
                .expect("call dispatched")
            {
                write_frame(&mut out, &reply);
            }
            std::process::exit(0);
        }
        // Reply past the host's per-call output budget: the host must kill
        // the child, never truncate the worker's answer.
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
                const { assert!(MAX_FRAME_BYTES > 70 * 1024) };
                let reply = Frame::new(
                    FrameKind::Response,
                    Payload::Result {
                        id,
                        outcome: Ok(vec![b'w'; 70 * 1024]),
                    },
                )
                .expect("70 KiB reply fits the wire cap");
                write_frame(&mut out, &reply);
            }
        }
        other => {
            eprintln!("unknown fixture mode {other:?}");
            std::process::exit(65);
        }
    }
    // A worker that never reads its stdin shut it down is still reaped by
    // the supervisor's kill; this keeps the borrow of `input` honest.
    #[allow(unreachable_code)]
    {
        let mut sink = Vec::new();
        let _ = input.read_to_end(&mut sink);
    }
}
