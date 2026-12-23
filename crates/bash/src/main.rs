//! `wisp-bash` subprocess entry: production handshake plus
//! `bash/run` dispatch on stdio. Fatal protocol errors exit; call
//! errors are correlated `RpcError` replies and the child stays
//! alive.
//!
//! One call runs at a time on a worker thread so the main loop
//! stays on stdin: an `eve/cancel` notification group-kills the
//! in-flight call and settles it (plus any queued call) as
//! cancelled. Further calls while busy queue FIFO; nothing is ever
//! refused for being busy.
use bash::{CancelState, CANCEL_EVENT, METHODS};
use pluginapi::{decode_frame, encode_frame, Frame, FrameKind, Payload, PluginProtocol, RpcError};
use std::collections::VecDeque;
use std::io::{BufRead as _, Read as _, Write as _};
use std::sync::{mpsc, Arc, Mutex};

const MAX_LINE: u64 = 1_048_576;

enum Msg {
    Line(Vec<u8>),
    Eof,
    Done {
        id: String,
        result: Result<Vec<u8>, RpcError>,
    },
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
        fatal_exit(64);
    }
    Some(line)
}

fn write_frame(out: &mut std::io::StdoutLock<'_>, frame: &Frame) {
    let line = encode_frame(frame).expect("wisp-bash builds valid frames");
    // A closed stdout means the host is gone: there is nobody left
    // to read the frame, and the write fails. Panicking there turned
    // a closed pipe into exit 101 with panic noise on the
    // supervisor's stderr — the SDK's own emitter has been silent on
    // this path since it was fixed, and the first-party plugins are
    // the same surface.
    let _ = out.write_all(line.as_bytes());
    let _ = out.flush();
}

/// Correlated reply for one settled call. Mirrors the transport
/// fallback: unencodable handler output still settles the call,
/// here as `-32603 invalid_handler_output`.
fn reply(out: &mut std::io::StdoutLock<'_>, id: String, outcome: Result<Vec<u8>, RpcError>) {
    let fallback_id = id.clone();
    let frame = Frame::new(FrameKind::Response, Payload::Result { id, outcome });
    let frame = frame.unwrap_or_else(|_| {
        // The fallback keeps the REQUEST id: a literal "bad-output"
        // id is a frame the supervisor cannot correlate, so under a
        // future un-tokenized error message the fallback would settle
        // nothing and the call would time out instead of answering.
        Frame::new(
            FrameKind::Response,
            Payload::Result {
                id: fallback_id,
                outcome: Err(RpcError {
                    code: -32603,
                    message: "invalid_handler_output".into(),
                }),
            },
        )
        .expect("fallback reply encodes")
    });
    write_frame(out, &frame);
}

struct InFlight {
    state: Arc<CancelState>,
}

/// The in-flight call's cancel state, reachable from every thread.
///
/// The reader thread can exit on a fatal frame while a command is
/// running, and the shell child leads its OWN process group, so the
/// supervisor's group kill — which reaches the plugin's group — never
/// reaches it. Somebody has to signal that group before the plugin
/// goes, or the plugin's death leaves an approved command running
/// with the user's uid and no handle on it.
static INFLIGHT: Mutex<Option<Arc<CancelState>>> = Mutex::new(None);

/// Cancels the in-flight command, including one about to spawn.
fn fatal_exit(code: i32) -> ! {
    let running = INFLIGHT.lock().ok().and_then(|mut slot| slot.take());
    if let Some(state) = running {
        state.cancel();
    }
    std::process::exit(code);
}

fn start_worker(tx: mpsc::Sender<Msg>, id: String, method: String, params: Vec<u8>) -> InFlight {
    let state = Arc::new(CancelState::new());
    let worker_state = Arc::clone(&state);
    // Publish the cancel state so a fatal exit on ANY thread can
    // signal the command's process group before the plugin goes.
    if let Ok(mut slot) = INFLIGHT.lock() {
        *slot = Some(Arc::clone(&state));
    }
    std::thread::spawn(move || {
        // A panic inside the dispatch must still settle the call. The
        // busy flag is cleared by the `Done` message, and a worker
        // that died without sending one wedged the plugin for good:
        // every later call was queued behind a busy flag nothing
        // would ever clear, and each one timed out at the host.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            bash::dispatch_with(&method, &params, &worker_state)
        }))
        .unwrap_or_else(|_| {
            Err(RpcError {
                code: -32603,
                message: "internal_error".into(),
            })
        });
        let _ = tx.send(Msg::Done { id, result });
    });
    InFlight { state }
}

fn main() {
    let output = std::io::stdout();
    let mut out = output.lock();
    // Handshake stays synchronous: no calls exist before it. The
    // stdin guard drops before the reader thread locks stdin.
    {
        let input = std::io::stdin();
        let mut input = input.lock();
        let mut protocol = PluginProtocol::default();
        let line = read_line(&mut input, "wisp-bash reads handshake").expect("handshake line");
        let frame = decode_frame(&line).unwrap_or_else(|_| fatal_exit(64));
        let reply_frame = protocol
            .receive(&frame, &[], |_, _| Ok(Vec::new()))
            .unwrap_or_else(|_| fatal_exit(64))
            .expect("handshake replies");
        write_frame(&mut out, &reply_frame);
    }
    // From here the reader thread owns stdin; the main thread owns
    // dispatch state and stdout. One channel carries both so a slow
    // call can never stall cancel delivery.
    let (tx, rx) = mpsc::channel::<Msg>();
    let reader_tx = tx.clone();
    std::thread::spawn(move || {
        let input = std::io::stdin();
        let mut input = input.lock();
        loop {
            match read_line(&mut input, "wisp-bash reads call") {
                Some(line) => {
                    if reader_tx.send(Msg::Line(line)).is_err() {
                        fatal_exit(0);
                    }
                }
                None => {
                    let _ = reader_tx.send(Msg::Eof);
                    return;
                }
            }
        }
    });
    let mut busy: Option<InFlight> = None;
    let mut pending: VecDeque<(String, String, Vec<u8>)> = VecDeque::new();
    let mut eof = false;
    loop {
        let Ok(msg) = rx.recv() else {
            fatal_exit(0);
        };
        match msg {
            Msg::Line(line) => {
                let frame = decode_frame(&line).unwrap_or_else(|_| fatal_exit(64));
                match frame.payload {
                    Payload::Call { id, method, params } => {
                        if !METHODS.contains(&method.as_str()) {
                            reply(&mut out, id, Err(RpcError::unknown_method()));
                        } else if busy.is_some() {
                            pending.push_back((id, method, params));
                        } else {
                            busy = Some(start_worker(tx.clone(), id, method, params));
                        }
                    }
                    Payload::Event { name, .. } if name == CANCEL_EVENT => {
                        if let Some(running) = busy.take() {
                            running.state.cancel();
                            busy = Some(running);
                        }
                        while let Some((id, _, _)) = pending.pop_front() {
                            reply(
                                &mut out,
                                id,
                                Err(RpcError {
                                    code: -32022,
                                    message: "cancelled: supervisor requested cancel".into(),
                                }),
                            );
                        }
                    }
                    Payload::Event { .. } => {}
                    _ => fatal_exit(64),
                }
            }
            Msg::Done { id, result } => {
                reply(&mut out, id, result);
                busy = None;
                if let Ok(mut slot) = INFLIGHT.lock() {
                    *slot = None;
                }
                // After EOF the host is gone: queued calls are
                // answered as cancelled and the process exits,
                // rather than spawning commands whose replies
                // have no reader.
                if eof {
                    while let Some((id, _, _)) = pending.pop_front() {
                        reply(
                            &mut out,
                            id,
                            Err(RpcError {
                                code: -32022,
                                message: "cancelled: supervisor requested cancel".into(),
                            }),
                        );
                    }
                    fatal_exit(0);
                }
                if let Some((id, method, params)) = pending.pop_front() {
                    busy = Some(start_worker(tx.clone(), id, method, params));
                }
            }
            Msg::Eof => {
                eof = true;
                if busy.is_none() {
                    fatal_exit(0);
                }
            }
        }
    }
}
