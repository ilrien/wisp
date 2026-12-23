//! `wisp steer --dir <session-root> --session <id> <message>`: the
//! supervisor's channel into a session that is already running.
//!
//! The session's own queue lives in the session's memory, so a
//! supervisor in another shell had no way to say anything to a run that
//! was already working: it could watch the run (`wisp events --follow`)
//! but not speak to it. This is the speaking half. It writes one line
//! into the session's inbox — `<root>/steer.inbox` — and the running
//! session picks it up and carries it into the turn it is working on.
//!
//! The rules are the inbox's own (`docs/design/steer-inbox-v0.md`):
//!
//! - **The session is named.** The message is addressed to one session,
//!   so a root that holds more than one session does not hand a
//!   session another's message.
//! - **The write is one whole line.** Two supervisors steering at the
//!   same moment produce two whole lines, never half of one.
//! - **Writing proves nothing.** The message is *queued* when it is
//!   written and *delivered* when the session carries it into a turn.
//!   The journal is the receipt of the second, not this one — so a
//!   message written for a session that never runs is still there,
//!   waiting, rather than lost.
//! - **No network, no registry, no publish.** The inbox is a file in
//!   the session's own root, and this command touches nothing else.

use corelib::inbox::{self, SteerMessage};
use corelib::SessionId;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

const USAGE: &str = "usage: wisp steer --dir <session-root> --session <id> <message>";

/// The counter that makes a token unique inside one process.
///
/// The token is the delivery receipt: the session's journal records it,
/// and a session that restarts reads it back to know which messages it
/// has already delivered. Two messages must never share one.
static TOKEN_COUNTER: AtomicU64 = AtomicU64::new(0);

/// What one invocation of `wisp steer` is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Plan {
    /// The session root. Its inbox is the channel.
    pub(crate) dir: PathBuf,
    /// The session to steer.
    pub(crate) session: String,
    /// The message.
    pub(crate) message: String,
}

/// `wisp steer --dir <session-root> --session <id> <message>`, parsed
/// without touching the filesystem.
///
/// The message is the rest of the line: `wisp steer --dir r --session s
/// stop and do the other thing` is one message, not two arguments. A
/// shape outside that grammar is a usage error, so a mistyped flag can
/// never be read as part of the message.
pub(crate) fn plan(args: &[String]) -> Result<Plan, String> {
    let mut dir: Option<String> = None;
    let mut session: Option<String> = None;
    let mut message: Vec<String> = Vec::new();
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
            other if other.starts_with('-') => {
                return Err(format!("unknown steer option {other:?}; {USAGE}"));
            }
            other => message.push(other.to_string()),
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
    if message.is_empty() {
        return Err(format!("a message is required; {USAGE}"));
    }
    let message = message.join(" ");
    if message.trim().is_empty() {
        return Err(format!("a message is required; {USAGE}"));
    }
    Ok(Plan {
        dir: PathBuf::from(dir),
        session,
        message,
    })
}

/// The delivery token for one message.
///
/// The token is unique per message on this machine: the clock says when
/// it was written, the process says who wrote it, and the counter says
/// which one it was. The clock alone would not do — two supervisors in
/// the same millisecond would collide — and the counter alone would not
/// survive a restart.
fn next_token() -> String {
    let millis = crate::session::now_ms();
    let pid = std::process::id();
    let count = TOKEN_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{millis}-{pid}-{count}")
}

/// Entry point for `wisp steer`. Exit 0 is a message queued, 1 is a
/// write that failed, 2 is a refusal that wrote nothing.
pub(crate) fn run(args: Vec<String>) -> ! {
    let plan = match plan(&args) {
        Ok(plan) => plan,
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(2);
        }
    };
    let path = inbox::inbox_path(&plan.dir);
    let message = SteerMessage {
        token: next_token(),
        session: plan.session.clone(),
        text: plan.message.clone(),
    };
    if let Err(error) = inbox::append(&path, &message) {
        eprintln!("steer: {}: {error}", path.display());
        std::process::exit(1);
    }
    // The receipt is the queue, not the delivery: the message is in the
    // inbox, and the session carries it into a turn when it can. Saying
    // so is the difference between a supervisor that knows it spoke and
    // one that assumes it was heard.
    println!(
        "steered: queued for session {} in {} — the session carries it into its next turn",
        plan.session,
        path.display()
    );
    std::process::exit(0);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(list: &[&str]) -> Vec<String> {
        list.iter().map(|word| (*word).to_string()).collect()
    }

    #[test]
    fn a_plan_needs_a_root_a_session_and_a_message() {
        assert!(plan(&words(&[])).is_err());
        assert!(plan(&words(&["--dir", "r"])).is_err(), "no session");
        assert!(plan(&words(&["--session", "s-1"])).is_err(), "no root");
        assert!(
            plan(&words(&["--dir", "r", "--session", "s-1"])).is_err(),
            "no message"
        );
        assert!(plan(&words(&[
            "--dir",
            "r",
            "--dir",
            "x",
            "--session",
            "s-1",
            "hi"
        ]))
        .is_err());
        assert!(plan(&words(&[
            "--dir",
            "r",
            "--session",
            "s-1",
            "--session",
            "s-2",
            "hi"
        ]))
        .is_err());
        assert!(plan(&words(&["--dir", "r", "--session", "s-1", "--bogus", "hi"])).is_err());
    }

    #[test]
    fn a_message_is_the_rest_of_the_line() {
        let parsed = plan(&words(&[
            "--dir",
            "r",
            "--session",
            "s-1",
            "stop",
            "and",
            "do",
            "the",
            "other",
            "thing",
        ]))
        .expect("the plan parses");
        assert_eq!(parsed.message, "stop and do the other thing");
        assert_eq!(parsed.session, "s-1");
        assert_eq!(parsed.dir, PathBuf::from("r"));
    }

    #[test]
    fn an_unusable_session_id_refuses_before_a_directory_is_touched() {
        assert!(plan(&words(&["--dir", "r", "--session", "not a session", "hi"])).is_ok());
        assert!(plan(&words(&["--dir", "r", "--session", "bad\"id", "hi"])).is_err());
        assert!(plan(&words(&["--dir", "r", "--session", "", "hi"])).is_err());
    }

    #[test]
    fn two_tokens_are_never_the_same() {
        let first = next_token();
        let second = next_token();
        assert_ne!(first, second);
        assert!(!first.contains(' '), "a token carries no space");
    }
}
