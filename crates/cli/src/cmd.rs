//! `wisp cmd --dir <session-root> --session <id> <command>`: the
//! supervisor's channel for *control* into a session that is already
//! running.
//!
//! `wisp steer` is the other half: it carries a **prompt** — words for
//! the model — and a prompt is data. This carries a **command** — the
//! session's own command language, dispatched exactly as a typed line
//! is — and a command is control.
//!
//! The two channels are separate files under separate schemas
//! (`<root>/steer.inbox` and `<root>/command.inbox`) on purpose: a
//! prompt must not be able to smuggle a command, and a command must not
//! be able to pass as a prompt.
//!
//! The rules are the inbox's own
//! (`docs/design/steer-inbox-v0.md`, `docs/design/command-inbox-v0.md`):
//!
//! - **The session is named.** The command is addressed to one session,
//!   so a root that holds more than one session does not hand a session
//!   another's command.
//! - **The write is one whole line.** Two supervisors commanding at the
//!   same moment produce two whole lines, never half of one.
//! - **Writing proves nothing.** The command is *queued* when it is
//!   written and *run* when the session takes it. The journal is the
//!   receipt of the second, not this one — so a command written for a
//!   session that never runs is still there, waiting, rather than lost.
//! - **No network, no registry, no publish.** The inbox is a file in
//!   the session's own root, and this command touches nothing else.

use corelib::inbox::{self, InboxMessage};
use corelib::SessionId;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

const USAGE: &str = "usage: wisp cmd --dir <session-root> --session <id> [--wait [secs]] <command>";

/// How long a bare `--wait` waits for the session's reply: a
/// command runs at the next turn boundary, which is seconds away
/// for an idle session and longer for a working one.
pub(crate) const DEFAULT_WAIT_SECS: u64 = 30;

/// The counter that makes a token unique inside one process.
///
/// The token is the receipt: the session's journal records it, and a
/// session that restarts reads it back to know which commands it has
/// already run. Two commands must never share one.
static TOKEN_COUNTER: AtomicU64 = AtomicU64::new(0);

/// What one invocation of `wisp cmd` is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Plan {
    /// The session root. Its command inbox is the channel.
    pub(crate) dir: PathBuf,
    /// The session to command.
    pub(crate) session: String,
    /// The command line: the session's own command language.
    pub(crate) command: String,
    /// How long to wait for the session's reply, in seconds.
    /// `None` queues and leaves; `Some(0)` reads once.
    pub(crate) wait: Option<u64>,
}

/// `wisp cmd --dir <session-root> --session <id> <command>`, parsed
/// without touching the filesystem.
///
/// The command is the rest of the line: `wisp cmd --dir r --session s
/// /fork 2` is one command, not two arguments. A shape outside that
/// grammar is a usage error, so a mistyped flag can never be read as
/// part of the command.
pub(crate) fn plan(args: &[String]) -> Result<Plan, String> {
    let mut dir: Option<String> = None;
    let mut session: Option<String> = None;
    let mut wait: Option<u64> = None;
    let mut command: Vec<String> = Vec::new();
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
            "--wait" => {
                if wait.is_some() {
                    return Err(format!("--wait given twice; {USAGE}"));
                }
                // The deadline is the next word when it is a
                // number, and nothing otherwise: a command word
                // is never a deadline, so `--wait /tree` waits
                // the default and runs `/tree`.
                let secs = match args.get(index + 1) {
                    Some(next) if next.chars().all(|ch| ch.is_ascii_digit()) => {
                        index += 1;
                        next.parse::<u64>()
                            .map_err(|_| format!("--wait needs seconds; {USAGE}"))?
                    }
                    _ => DEFAULT_WAIT_SECS,
                };
                wait = Some(secs);
            }
            other if other.starts_with('-') && other != "-" => {
                return Err(format!("unknown cmd option {other:?}; {USAGE}"));
            }
            other => command.push(other.to_string()),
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
    if command.is_empty() {
        return Err(format!("a command is required; {USAGE}"));
    }
    let command = command.join(" ");
    if command.trim().is_empty() {
        return Err(format!("a command is required; {USAGE}"));
    }
    // A command is the session's own command language: a slash
    // command or the `!` shell escape. A line that is neither is a
    // prompt that found the wrong door: `wisp steer` is where words
    // for the model go.
    if !command.starts_with('/') && !command.starts_with('!') {
        return Err(format!(
            "a command starts with / or ! (a prompt belongs to `wisp steer`); {USAGE}"
        ));
    }
    Ok(Plan {
        dir: PathBuf::from(dir),
        session,
        command,
        wait,
    })
}

/// Reads the reply file for the reply with `token`, up to `secs`
/// seconds. A zero deadline reads once. The poll cadence is the
/// turn pump's own: fifty milliseconds between reads, so a reply
/// that lands is seen within a frame, and a session that never
/// answers costs the deadline and nothing else. A deadline the
/// clock cannot represent is a usage error, not a panic:
/// `Instant + Duration` overflows on a huge `--wait`.
fn wait_for_reply(
    root: &std::path::Path,
    session: &str,
    token: &str,
    secs: u64,
) -> Result<Option<InboxMessage>, String> {
    let path = root.join(inbox::REPLY_FILE);
    let deadline = std::time::Instant::now()
        .checked_add(std::time::Duration::from_secs(secs))
        .ok_or_else(|| "cmd: --wait is too large for a deadline".to_string())?;
    let mut offset = 0u64;
    loop {
        let (replies, next) = inbox::read_replies_from(&path, offset)
            .map_err(|error| format!("cmd: {}: {error}", path.display()))?;
        offset = next;
        for reply in replies {
            if reply.session == session && reply.token == token {
                return Ok(Some(reply));
            }
        }
        if std::time::Instant::now() >= deadline {
            return Ok(None);
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// The delivery token for one command.
///
/// The token is unique per command on this machine: the clock says when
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

/// Entry point for `wisp cmd`. Exit 0 is a command queued (or, with
/// `--wait`, a command that ran), 1 is a write that failed (or,
/// with `--wait`, a command the session refused or never answered),
/// 2 is a refusal that wrote nothing.
pub(crate) fn run(args: Vec<String>) -> ! {
    let plan = match plan(&args) {
        Ok(plan) => plan,
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(2);
        }
    };
    let path = plan.dir.join(inbox::COMMAND_FILE);
    let message = InboxMessage {
        token: next_token(),
        session: plan.session.clone(),
        text: plan.command.clone(),
    };
    if let Err(error) = inbox::append_command(&path, &message) {
        eprintln!("cmd: {}: {error}", path.display());
        std::process::exit(1);
    }
    // The receipt is the queue, not the run: the command is in the
    // inbox, and the session runs it when it takes it. Saying so is
    // the difference between a supervisor that knows it spoke and one
    // that assumes it was obeyed.
    println!(
        "commanded: queued for session {} in {} — the session runs it when it takes it",
        plan.session,
        path.display()
    );
    let Some(secs) = plan.wait else {
        std::process::exit(0);
    };
    match wait_for_reply(&plan.dir, &plan.session, &message.token, secs) {
        Ok(Some(reply)) => {
            println!("{}", reply.text);
            let outcome = reply.text.lines().next().unwrap_or_default();
            std::process::exit(i32::from(outcome != "ran"));
        }
        Ok(None) => {
            eprintln!(
                "cmd: no reply within {secs}s; the command stays queued and the session answers when it takes it"
            );
            std::process::exit(1);
        }
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(list: &[&str]) -> Vec<String> {
        list.iter().map(|word| (*word).to_string()).collect()
    }

    /// A `--wait` the clock cannot represent is an error, never a
    /// panic: `Instant + Duration` overflows on huge values.
    #[test]
    fn an_unrepresentable_wait_deadline_is_an_error() {
        let missing = std::path::Path::new("/nonexistent-wisp-cmd-root");
        assert!(wait_for_reply(missing, "s-1", "t-1", u64::MAX).is_err());
    }

    #[test]
    fn a_plan_needs_a_root_a_session_and_a_command() {
        assert!(plan(&words(&[])).is_err());
        assert!(plan(&words(&["--dir", "r"])).is_err(), "no session");
        assert!(plan(&words(&["--session", "s-1"])).is_err(), "no root");
        assert!(
            plan(&words(&["--dir", "r", "--session", "s-1"])).is_err(),
            "no command"
        );
        assert!(plan(&words(&[
            "--dir",
            "r",
            "--dir",
            "x",
            "--session",
            "s-1",
            "/tree"
        ]))
        .is_err());
        assert!(plan(&words(&[
            "--dir",
            "r",
            "--session",
            "s-1",
            "--session",
            "s-2",
            "/tree"
        ]))
        .is_err());
        assert!(plan(&words(&[
            "--dir",
            "r",
            "--session",
            "s-1",
            "--bogus",
            "/tree"
        ]))
        .is_err());
    }

    #[test]
    fn a_command_is_the_rest_of_the_line() {
        let parsed = plan(&words(&["--dir", "r", "--session", "s-1", "/fork", "2"]))
            .expect("the plan parses");
        assert_eq!(parsed.command, "/fork 2");
        assert_eq!(parsed.session, "s-1");
        assert_eq!(parsed.dir, PathBuf::from("r"));
    }

    /// A prompt is not a command.
    ///
    /// The two channels are separate files, so a line that is words for
    /// the model cannot reach the command channel by accident — and the
    /// command says so here, where the mistake is made, rather than
    /// letting the session refuse it later with no idea what happened.
    #[test]
    fn a_prompt_is_refused_here() {
        let error = plan(&words(&[
            "--dir",
            "r",
            "--session",
            "s-1",
            "stop",
            "doing",
            "that",
        ]))
        .expect_err("a prompt is not a command");
        assert!(
            error.contains("a prompt belongs to `wisp steer`"),
            "the refusal points at the other door: {error}"
        );
    }

    #[test]
    fn an_unusable_session_id_refuses_before_a_directory_is_touched() {
        assert!(plan(&words(&[
            "--dir",
            "r",
            "--session",
            "not a session",
            "/tree"
        ]))
        .is_ok());
        assert!(plan(&words(&["--dir", "r", "--session", "bad\"id", "/tree"])).is_err());
        assert!(plan(&words(&["--dir", "r", "--session", "", "/tree"])).is_err());
    }

    /// The `!` escape is a command too: the session's own shell
    /// escape, run through the same gate a typed line goes through.
    #[test]
    fn a_shell_escape_is_a_command() {
        let parsed = plan(&words(&["--dir", "r", "--session", "s-1", "!echo", "hi"]))
            .expect("the escape parses");
        assert_eq!(parsed.command, "!echo hi");
    }

    #[test]
    fn two_tokens_are_never_the_same() {
        let first = next_token();
        let second = next_token();
        assert_ne!(first, second);
        assert!(!first.contains(' '), "a token carries no space");
    }

    /// `--wait` asks for the reply, with an optional deadline in
    /// seconds: bare `--wait` takes the default, `--wait 5` takes
    /// five seconds, and no `--wait` queues and leaves. A value
    /// that is not a number is a command word, not a deadline.
    #[test]
    fn wait_takes_an_optional_deadline_in_seconds() {
        let plain =
            plan(&words(&["--dir", "r", "--session", "s-1", "/tree"])).expect("the plan parses");
        assert_eq!(plain.wait, None, "no --wait queues and leaves");
        let bare = plan(&words(&[
            "--dir",
            "r",
            "--session",
            "s-1",
            "--wait",
            "/tree",
        ]))
        .expect("a bare --wait parses");
        assert_eq!(bare.wait, Some(DEFAULT_WAIT_SECS));
        assert_eq!(bare.command, "/tree", "the command keeps its words");
        let valued = plan(&words(&[
            "--dir",
            "r",
            "--session",
            "s-1",
            "--wait",
            "5",
            "/tree",
        ]))
        .expect("a valued --wait parses");
        assert_eq!(valued.wait, Some(5));
        assert_eq!(valued.command, "/tree");
        assert!(plan(&words(&[
            "--dir",
            "r",
            "--session",
            "s-1",
            "--wait",
            "--wait",
            "/tree",
        ]))
        .is_err());
    }

    /// The wait reads the reply file for its own token: a reply
    /// already there answers at once, and none there by a zero
    /// deadline is a miss, not a hang.
    #[test]
    fn the_wait_finds_its_own_token_and_nothing_else() {
        let dir = std::env::temp_dir().join(format!("wisp-cmd-wait-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        let path = dir.join(inbox::REPLY_FILE);
        inbox::append_reply(
            &path,
            &InboxMessage {
                token: "t-other".to_string(),
                session: "s-1".to_string(),
                text: "ran\nelsewhere".to_string(),
            },
        )
        .expect("the other reply appends");
        inbox::append_reply(
            &path,
            &InboxMessage {
                token: "t-mine".to_string(),
                session: "s-1".to_string(),
                text: "ran\n/tree output".to_string(),
            },
        )
        .expect("the reply appends");
        let found = wait_for_reply(&dir, "s-1", "t-mine", 0)
            .expect("the wait reads")
            .expect("the reply is there");
        assert_eq!(found.text, "ran\n/tree output");
        let missing = wait_for_reply(&dir, "s-1", "t-absent", 0).expect("the wait reads");
        assert!(missing.is_none(), "no reply is a miss, not a hang");
    }
}
