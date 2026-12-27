//! `fixture-hook`: scripted policy-hook plugin speaking the hook
//! wire contract over the standard stdio framing. Argv-driven
//! (parallel-safe — no process env is read):
//!
//! ```text
//! fixture-hook [--pre MODE] [--post MODE] [--turn MODE] [--session MODE] [--blackhole]
//! ```
//!
//! - pre: `allow` | `deny:REASON` | `note:TEXT` (allow + note) |
//!   `hang` (never reply) | `die` (`exit(1)` without reply) |
//!   `garbage` (unparseable reply).
//! - post: `ok` | `note:TEXT` | `hang` | `die` | `garbage`.
//! - turn: `continue` | `note:TEXT` | `stop` |
//!   `steer:N:TEXT` (continue + note for N boundaries, then
//!   stop) | `hang` | `die` | `garbage`.
//! - session: `ok` | `note:TEXT` | `retire[:REASON]` | `retire-on:EVENT:REASON`
//!   | `hang` | `die` | `garbage`. `retire-on` retires only when the
//!   `hook/session` params name that event, and answers `{}` otherwise.
//! - `--blackhole`: handshake, then never read stdin again
//!   (proves observer delivery never blocks dispatch).
//!
//! `hook/observe` events bump a counter; event names from observer
//! notifications and advisory `hook/session` calls are retained in order
//! for `hook/events`; `hook/observed` reports the total and `hook/calls`
//! reports per-point call counts.

use hooks::wire;
use pluginapi::{decode_frame, encode_frame, Frame, FrameKind, Payload, RpcError};
use std::io::{BufRead as _, Read as _, Write as _};

const MAX_LINE: u64 = 1_048_576;

#[derive(Debug)]
enum Pre {
    Allow,
    Deny(String),
    Note(String),
    Hang,
    Die,
    Garbage,
}

#[derive(Debug)]
enum Post {
    Ok,
    Note(String),
    Hang,
    Die,
    Garbage,
}

#[derive(Debug)]
enum Turn {
    Continue,
    Note(String),
    Stop,
    Steer { left: u32, text: String },
    Hang,
    Die,
    Garbage,
}

#[derive(Debug)]
enum Session {
    Ok,
    Note(String),
    Retire {
        event: Option<String>,
        reason: String,
    },
    Hang,
    Die,
    Garbage,
}

fn parse_pre(mode: &str) -> Pre {
    if mode == "allow" {
        Pre::Allow
    } else if mode == "hang" {
        Pre::Hang
    } else if mode == "die" {
        Pre::Die
    } else if mode == "garbage" {
        Pre::Garbage
    } else if let Some(reason) = mode.strip_prefix("deny:") {
        Pre::Deny(reason.to_string())
    } else if let Some(text) = mode.strip_prefix("note:") {
        Pre::Note(text.to_string())
    } else {
        panic!("unknown pre mode: {mode}");
    }
}

fn parse_post(mode: &str) -> Post {
    if mode == "ok" {
        Post::Ok
    } else if mode == "hang" {
        Post::Hang
    } else if mode == "die" {
        Post::Die
    } else if mode == "garbage" {
        Post::Garbage
    } else if let Some(text) = mode.strip_prefix("note:") {
        Post::Note(text.to_string())
    } else {
        panic!("unknown post mode: {mode}");
    }
}

fn parse_session(mode: &str) -> Session {
    if mode == "ok" {
        Session::Ok
    } else if mode == "hang" {
        Session::Hang
    } else if mode == "die" {
        Session::Die
    } else if mode == "garbage" {
        Session::Garbage
    } else if mode == "retire" {
        Session::Retire {
            event: None,
            reason: String::new(),
        }
    } else if let Some(text) = mode.strip_prefix("retire:") {
        Session::Retire {
            event: None,
            reason: text.to_string(),
        }
    } else if let Some(rest) = mode.strip_prefix("retire-on:") {
        let (event, reason) = rest.split_once(':').expect("retire-on:EVENT:REASON");
        Session::Retire {
            event: Some(event.to_string()),
            reason: reason.to_string(),
        }
    } else if let Some(text) = mode.strip_prefix("note:") {
        Session::Note(text.to_string())
    } else {
        panic!("unknown session mode: {mode}");
    }
}

fn parse_turn(mode: &str) -> Turn {
    if mode == "continue" {
        Turn::Continue
    } else if mode == "stop" {
        Turn::Stop
    } else if mode == "hang" {
        Turn::Hang
    } else if mode == "die" {
        Turn::Die
    } else if mode == "garbage" {
        Turn::Garbage
    } else if let Some(text) = mode.strip_prefix("note:") {
        Turn::Note(text.to_string())
    } else if let Some(rest) = mode.strip_prefix("steer:") {
        let (n, text) = rest.split_once(':').expect("steer:N:TEXT");
        Turn::Steer {
            left: n.parse::<u32>().expect("steer count is an integer"),
            text: text.to_string(),
        }
    } else {
        panic!("unknown turn mode: {mode}");
    }
}

struct Fixture {
    pre: Pre,
    post: Post,
    turn: Turn,
    session: Session,
    pre_calls: u64,
    post_calls: u64,
    turn_calls: u64,
    observed: u64,
    events: Vec<String>,
}

impl Fixture {
    fn pre_tool(&mut self) -> Result<Vec<u8>, RpcError> {
        self.pre_calls += 1;
        match &self.pre {
            Pre::Allow => Ok(b"{\"verdict\":\"allow\"}".to_vec()),
            Pre::Deny(reason) => Ok(format!(
                "{{\"verdict\":\"deny\",\"reason\":{}}}",
                wire::esc(reason)
            )
            .into_bytes()),
            Pre::Note(text) => {
                Ok(format!("{{\"verdict\":\"allow\",\"note\":{}}}", wire::esc(text)).into_bytes())
            }
            Pre::Hang => {
                std::thread::park();
                unreachable!("hang never unparks");
            }
            Pre::Die => std::process::exit(1),
            Pre::Garbage => Ok(b"not json".to_vec()),
        }
    }

    fn post_tool(&mut self) -> Result<Vec<u8>, RpcError> {
        self.post_calls += 1;
        match &self.post {
            Post::Ok => Ok(b"{}".to_vec()),
            Post::Note(text) => Ok(format!("{{\"note\":{}}}", wire::esc(text)).into_bytes()),
            Post::Hang => {
                std::thread::park();
                unreachable!("hang never unparks");
            }
            Post::Die => std::process::exit(1),
            Post::Garbage => Ok(b"{\"note\":".to_vec()),
        }
    }

    fn session_hook(&mut self, params: &[u8]) -> Result<Vec<u8>, RpcError> {
        if let Ok(event) = wire::parse_session_event_name(params) {
            if self.events.len() < 128 {
                self.events.push(event);
            }
        }
        match &self.session {
            Session::Ok => Ok(b"{}".to_vec()),
            Session::Note(text) => Ok(format!("{{\"note\":{}}}", wire::esc(text)).into_bytes()),
            Session::Retire { event, reason } => {
                let matches = match (event.as_deref(), wire::parse_session_event_name(params)) {
                    (None, _) => true,
                    (Some(wanted), Ok(actual)) => actual == wanted,
                    (Some(_), Err(_)) => false,
                };
                if !matches {
                    return Ok(b"{}".to_vec());
                }
                if reason.is_empty() {
                    Ok(b"{\"verdict\":\"retire\"}".to_vec())
                } else {
                    Ok(format!(
                        "{{\"verdict\":\"retire\",\"reason\":{}}}",
                        wire::esc(reason)
                    )
                    .into_bytes())
                }
            }
            Session::Hang => {
                std::thread::park();
                unreachable!("hang never unparks");
            }
            Session::Die => std::process::exit(1),
            Session::Garbage => Ok(b"{\"note\":".to_vec()),
        }
    }

    fn turn_hook(&mut self) -> Result<Vec<u8>, RpcError> {
        self.turn_calls += 1;
        match &mut self.turn {
            Turn::Continue => Ok(b"{\"steer\":\"continue\"}".to_vec()),
            Turn::Note(text) => {
                Ok(format!("{{\"steer\":\"continue\",\"note\":{}}}", wire::esc(text)).into_bytes())
            }
            Turn::Stop => Ok(b"{\"steer\":\"stop\"}".to_vec()),
            Turn::Steer { left, text } => {
                if *left > 0 {
                    *left -= 1;
                    Ok(
                        format!("{{\"steer\":\"continue\",\"note\":{}}}", wire::esc(text))
                            .into_bytes(),
                    )
                } else {
                    Ok(b"{\"steer\":\"stop\"}".to_vec())
                }
            }
            Turn::Hang => {
                std::thread::park();
                unreachable!("hang never unparks");
            }
            Turn::Die => std::process::exit(1),
            Turn::Garbage => Ok(b"[]".to_vec()),
        }
    }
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
    let line = encode_frame(
        &Frame::new(FrameKind::Response, Payload::Result { id, outcome })
            .expect("reply frame validates"),
    )
    .expect("fixture replies are small and valid");
    out.write_all(line.as_bytes())
        .expect("fixture writes frame");
    out.flush().expect("fixture flushes frame");
}

fn main() {
    let mut pre = Pre::Allow;
    let mut post = Post::Ok;
    let mut turn = Turn::Continue;
    let mut session = Session::Ok;
    let mut blackhole = false;
    for flag in std::env::args().skip(1) {
        if let Some(mode) = flag.strip_prefix("--pre=") {
            pre = parse_pre(mode);
        } else if let Some(mode) = flag.strip_prefix("--post=") {
            post = parse_post(mode);
        } else if let Some(mode) = flag.strip_prefix("--turn=") {
            turn = parse_turn(mode);
        } else if let Some(mode) = flag.strip_prefix("--session=") {
            session = parse_session(mode);
        } else if flag == "--blackhole" {
            blackhole = true;
        } else {
            panic!("unknown fixture flag: {flag}");
        }
    }
    let mut fixture = Fixture {
        pre,
        post,
        turn,
        session,
        pre_calls: 0,
        post_calls: 0,
        turn_calls: 0,
        observed: 0,
        events: Vec::new(),
    };
    // Synchronous handshake (no calls exist before it).
    let output = std::io::stdout();
    let mut out = output.lock();
    {
        let input = std::io::stdin();
        let mut input = input.lock();
        let line = read_line(&mut input, "fixture reads handshake").expect("handshake line");
        let frame = decode_frame(&line).unwrap_or_else(|_| std::process::exit(64));
        let reply_frame = pluginapi::PluginProtocol::default()
            .receive(&frame, &[], |_, _| Ok(Vec::new()))
            .unwrap_or_else(|_| std::process::exit(64))
            .expect("handshake replies");
        write_frame(&mut out, &reply_frame);
    }
    if blackhole {
        // Never read stdin again: observer events pile in the pipe
        // while dispatch proceeds unwedged.
        loop {
            std::thread::park();
        }
    }
    // Sequential dispatch: handlers answer instantly, so calls
    // never stall each other (no worker thread needed).
    let input = std::io::stdin();
    let mut input = input.lock();
    loop {
        let Some(line) = read_line(&mut input, "fixture reads call") else {
            std::process::exit(0);
        };
        let frame = decode_frame(&line).unwrap_or_else(|_| std::process::exit(64));
        match frame.payload {
            Payload::Call { id, method, params } => match method.as_str() {
                "hook/pre_tool" => reply(&mut out, id, fixture.pre_tool()),
                "hook/post_tool" => reply(&mut out, id, fixture.post_tool()),
                "hook/turn" => reply(&mut out, id, fixture.turn_hook()),
                "hook/session" => reply(&mut out, id, fixture.session_hook(&params)),
                "hook/observed" => reply(&mut out, id, Ok(wire::observed_reply(fixture.observed))),
                "hook/events" => reply(&mut out, id, Ok(wire::events_reply(&fixture.events))),
                "hook/calls" => reply(
                    &mut out,
                    id,
                    Ok(wire::calls_reply(
                        fixture.pre_calls,
                        fixture.post_calls,
                        fixture.turn_calls,
                    )),
                ),
                _ => reply(&mut out, id, Err(RpcError::unknown_method())),
            },
            Payload::Event { name, body } if name == "hook/observe" => {
                fixture.observed += 1;
                if let Ok(event) = wire::parse_session_event_name(&body) {
                    if fixture.events.len() < 128 {
                        fixture.events.push(event);
                    }
                }
            }
            Payload::Event { .. } => {}
            _ => std::process::exit(64),
        }
    }
}
