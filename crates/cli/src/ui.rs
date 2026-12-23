//! `wisp ui --dir <session-root> --session <id> [--follow]`: the
//! supervisor's view of what a session is waiting on.
//!
//! A supervised session publishes its parked questions and its
//! notices to the UI outbox (`<root>/ui.outbox`), one line per
//! request under the session's id. This reads them back decoded —
//! the base64 stays in the file — so a supervisor in another shell
//! can see the park and answer it (`wisp answer`).
//!
//! The rules are the inbox's own:
//!
//! - **The session is named.** Only that session's lines are shown,
//!   so a root that holds more than one session does not show a
//!   supervisor another session's questions.
//! - **The follower holds no truth.** `--follow` reads the outbox
//!   again and prints what is new; a follower that restarts
//!   reprints from the top rather than guessing what it missed.
//! - **No network, no registry, no publish.** The outbox is a file
//!   in the session's own root, and this command touches nothing
//!   else.

use crate::stop::{install_sigint, nap, StopFlag};
use corelib::inbox::{self, InboxMessage};
use corelib::SessionId;
use std::path::PathBuf;
use std::time::Duration;

const USAGE: &str =
    "usage: wisp ui --dir <session-root> --session <id> [--follow] [--poll-ms <milliseconds>]";

/// How often a follower looks for new requests, in milliseconds.
/// The outbox grows one line per park, not one line per frame, so
/// the cadence is conversational rather than hot.
const DEFAULT_POLL_MS: u64 = 500;

/// The floor: a follower that spins is a follower that burns the machine.
const MIN_POLL_MS: u64 = 50;

/// What one invocation of `wisp ui` is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Plan {
    /// The session root. Its outbox is the channel.
    pub(crate) dir: PathBuf,
    /// The session to watch.
    pub(crate) session: String,
    /// Whether to keep printing new requests.
    pub(crate) follow: bool,
    /// How often a follower looks, in milliseconds.
    pub(crate) poll_ms: u64,
}

/// `wisp ui --dir <session-root> --session <id> [--follow]`,
/// parsed without touching the filesystem.
pub(crate) fn plan(args: &[String]) -> Result<Plan, String> {
    let mut dir: Option<String> = None;
    let mut session: Option<String> = None;
    let mut follow = false;
    let mut poll_ms = DEFAULT_POLL_MS;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--dir" => {
                index += 1;
                let Some(root) = args.get(index) else {
                    return Err(format!("--dir needs a directory; {USAGE}"));
                };
                if dir.is_some() {
                    return Err(format!("--dir given twice; {USAGE}"));
                }
                dir = Some(root.clone());
            }
            "--session" => {
                index += 1;
                let Some(name) = args.get(index) else {
                    return Err(format!("--session needs an id; {USAGE}"));
                };
                if session.is_some() {
                    return Err(format!("--session given twice; {USAGE}"));
                }
                session = Some(name.clone());
            }
            "--follow" => {
                follow = true;
            }
            "--poll-ms" => {
                index += 1;
                let Some(raw) = args.get(index) else {
                    return Err(format!("--poll-ms needs milliseconds; {USAGE}"));
                };
                let parsed: u64 = raw
                    .parse()
                    .map_err(|_| format!("--poll-ms needs milliseconds; {USAGE}"))?;
                if parsed < MIN_POLL_MS {
                    return Err(format!("--poll-ms needs at least {MIN_POLL_MS}ms; {USAGE}"));
                }
                poll_ms = parsed;
            }
            other => {
                return Err(format!("unknown ui argument {other:?}; {USAGE}"));
            }
        }
        index += 1;
    }
    let Some(dir) = dir else {
        return Err(format!("--dir is required; {USAGE}"));
    };
    let Some(session) = session else {
        return Err(format!("--session is required; {USAGE}"));
    };
    // A session id the contract would refuse must be refused here too,
    // before a directory is touched.
    SessionId::new(session.clone())
        .map_err(|error| format!("--session {session:?} is not a usable id: {error}"))?;
    Ok(Plan {
        dir: PathBuf::from(dir),
        session,
        follow,
        poll_ms,
    })
}

/// Renders one request: its id and method on the first line, its
/// body after. The method line is the contract (`confirm`, `notify`);
/// a body the renderer does not know is still printed — the reader
/// never hides a question it cannot parse.
///
/// The bytes are session-controlled and land on the supervisor's
/// terminal, so control characters are stripped: an outbox body
/// that carried an escape sequence would otherwise move the
/// supervisor's cursor or clear their screen. Newlines and tabs
/// (the body's own line structure) survive; every other control
/// byte does not.
fn render(request: &InboxMessage) -> String {
    fn strip(text: &str, keep_line_breaks: bool) -> String {
        text.chars()
            .filter(|ch| !ch.is_control() || (keep_line_breaks && matches!(ch, '\n' | '\t')))
            .collect()
    }
    let (method, body) = request
        .text
        .split_once('\n')
        .unwrap_or((request.text.as_str(), ""));
    let token = strip(&request.token, false);
    let method = strip(method, false);
    if body.is_empty() {
        format!("{token} {method}\n")
    } else {
        format!("{token} {method}\n{}\n", strip(body, true))
    }
}

/// Entry point for `wisp ui`. Exit 0 is the outbox read, 1 is a read
/// that failed, 2 is a refusal that read nothing.
pub(crate) fn run(args: Vec<String>) -> ! {
    let plan = match plan(&args) {
        Ok(plan) => plan,
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(2);
        }
    };
    let path = plan.dir.join(inbox::UI_FILE);
    let stop = StopFlag::new();
    install_sigint(&stop);
    let mut offset = 0u64;
    loop {
        let (requests, next) = match inbox::read_ui_from(&path, offset) {
            Ok(read) => read,
            Err(error) => {
                eprintln!("ui: {}: {error}", path.display());
                std::process::exit(1);
            }
        };
        offset = next;
        for request in requests {
            if request.session == plan.session {
                print!("{}", render(&request));
            }
        }
        use std::io::Write as _;
        if std::io::stdout().flush().is_err() {
            std::process::exit(1);
        }
        if !plan.follow || stop.stopped() {
            std::process::exit(0);
        }
        nap(&stop, Duration::from_millis(plan.poll_ms));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| (*arg).to_string()).collect()
    }

    /// The plan needs a root and a session; `--follow` and
    /// `--poll-ms` tune the watch, and anything else refuses.
    #[test]
    fn a_plan_needs_a_root_and_a_session() {
        let plain = plan(&words(&["--dir", "r", "--session", "s-1"])).expect("the plan parses");
        assert!(!plain.follow);
        assert_eq!(plain.poll_ms, DEFAULT_POLL_MS);
        let followed = plan(&words(&[
            "--dir",
            "r",
            "--session",
            "s-1",
            "--follow",
            "--poll-ms",
            "100",
        ]))
        .expect("the follow plan parses");
        assert!(followed.follow);
        assert_eq!(followed.poll_ms, 100);
        assert!(plan(&words(&["--session", "s-1"])).is_err());
        assert!(plan(&words(&["--dir", "r"])).is_err());
        assert!(plan(&words(&["--dir", "r", "--session", "s-1", "extra"])).is_err());
        assert!(plan(&words(&[
            "--dir",
            "r",
            "--session",
            "s-1",
            "--poll-ms",
            "1"
        ]))
        .is_err());
    }

    /// The render names the id and the method first, then the body:
    /// a supervisor scanning for its question reads the first line.
    #[test]
    fn the_render_leads_with_id_and_method() {
        let shown = render(&InboxMessage {
            token: "q-1".to_string(),
            session: "s-1".to_string(),
            text: "confirm\nrun `cargo test`?".to_string(),
        });
        assert!(
            shown.starts_with("q-1 confirm\n"),
            "the head line: {shown:?}"
        );
        assert!(shown.contains("run `cargo test`?"), "the body: {shown:?}");
    }

    /// A body that carries terminal controls must not move the
    /// supervisor's cursor: escapes, carriage returns, bells and
    /// DEL are stripped, while the body's own newlines and tabs
    /// survive.
    #[test]
    fn the_render_strips_terminal_controls() {
        let shown = render(&InboxMessage {
            token: "q-1".to_string(),
            session: "s-1".to_string(),
            text: "confirm\nkeep\ttab\n\u{1b}[2J\u{7}after\u{7f} \r carriage \u{1b}X".to_string(),
        });
        assert!(shown.contains("confirm"));
        assert!(shown.contains("keep\ttab"), "tabs survive: {shown:?}");
        assert!(shown.contains("after"), "the text survives: {shown:?}");
        assert!(
            !shown.contains('\u{1b}'),
            "no escape reaches the terminal: {shown:?}"
        );
        assert!(!shown.contains('\u{7}'), "no bell: {shown:?}");
        assert!(!shown.contains('\u{7f}'), "no DEL: {shown:?}");
        assert!(!shown.contains('\r'), "no carriage return: {shown:?}");
        // The head line is one line: a newline in the token or the
        // method cannot forge a second header.
        let forged = render(&InboxMessage {
            token: "q-1\nq-2 fake".to_string(),
            session: "s-1".to_string(),
            text: "confirm\nbody".to_string(),
        });
        assert_eq!(
            forged.lines().next().unwrap_or_default(),
            "q-1q-2 fake confirm",
            "the head stays one line: {forged:?}"
        );
    }
}
