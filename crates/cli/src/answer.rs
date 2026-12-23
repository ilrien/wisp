//! `wisp answer --dir <session-root> --session <id> <qid> <y|n>`: the
//! supervisor's answer to a session's parked question.
//!
//! A supervised session publishes its parked questions to the UI
//! outbox (`wisp ui` reads them back), and when stdin holds nothing
//! it waits on the UI answer file for the line with its question's
//! id. This is the writing half: one addressed answer, `y` or `n`
//! in the stdin answer's own words.
//!
//! The rules are the inbox's own:
//!
//! - **The session is named.** The answer is addressed to one session,
//!   so a root that holds more than one session does not hand a
//!   session another's consent.
//! - **The question is named.** The token is the request id from the
//!   outbox, so an answer can only settle the park it names —
//!   never a later question, never another session's.
//! - **The answer is a consent word.** Anything but yes or no is
//!   refused before a directory is touched: the parked session
//!   would step over it and wait out its deadline.
//! - **No network, no registry, no publish.** The answer file is in
//!   the session's own root, and this command touches nothing else.

use corelib::inbox::{self, InboxMessage};
use corelib::SessionId;
use std::path::PathBuf;

const USAGE: &str = "usage: wisp answer --dir <session-root> --session <id> <qid> <y|n>";

/// What one invocation of `wisp answer` is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Plan {
    /// The session root. Its answer file is the channel.
    pub(crate) dir: PathBuf,
    /// The session to answer.
    pub(crate) session: String,
    /// The request id from the outbox.
    pub(crate) qid: String,
    /// Whether the answer grants.
    pub(crate) allowed: bool,
}

/// `wisp answer --dir <session-root> --session <id> <qid> <y|n>`,
/// parsed without touching the filesystem.
///
/// The question id and the answer are positional and both required:
/// an answer that does not name its question could settle the
/// wrong park, and a consent word the session would not understand
/// is refused here rather than waited past there.
pub(crate) fn plan(args: &[String]) -> Result<Plan, String> {
    let mut dir: Option<String> = None;
    let mut session: Option<String> = None;
    let mut words: Vec<String> = Vec::new();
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
                return Err(format!("unknown answer option {other:?}; {USAGE}"));
            }
            other => words.push(other.to_string()),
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
    if words.len() != 2 {
        return Err(format!("a question id and an answer are required; {USAGE}"));
    }
    let qid = words[0].trim().to_string();
    if qid.is_empty() || qid.chars().any(char::is_whitespace) {
        return Err(format!("a question id carries no space; {USAGE}"));
    }
    let Some(allowed) = crate::plain::answer_words(words[1].trim()) else {
        return Err(format!("answer y or n; {USAGE}"));
    };
    Ok(Plan {
        dir: PathBuf::from(dir),
        session,
        qid,
        allowed,
    })
}

/// Entry point for `wisp answer`. Exit 0 is an answer queued, 1 is a
/// write that failed, 2 is a refusal that wrote nothing.
pub(crate) fn run(args: Vec<String>) -> ! {
    let plan = match plan(&args) {
        Ok(plan) => plan,
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(2);
        }
    };
    let path = plan.dir.join(inbox::UI_ANSWER_FILE);
    let message = InboxMessage {
        token: plan.qid.clone(),
        session: plan.session.clone(),
        text: if plan.allowed {
            "y".to_string()
        } else {
            "n".to_string()
        },
    };
    if let Err(error) = inbox::append_ui_answer(&path, &message) {
        eprintln!("answer: {}: {error}", path.display());
        std::process::exit(1);
    }
    // The receipt is the queue, not the grant: the answer is in the
    // file, and the parked session takes it when it reads it. Saying
    // so is the difference between a supervisor that knows it spoke
    // and one that assumes it was obeyed.
    println!(
        "answered: {} for question {} of session {} in {}",
        if plan.allowed { "yes" } else { "no" },
        plan.qid,
        plan.session,
        path.display()
    );
    std::process::exit(0);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| (*arg).to_string()).collect()
    }

    /// The plan needs a root, a session, a question id, and a
    /// consent word — each missing piece is its own usage error.
    #[test]
    fn a_plan_needs_a_root_a_session_a_question_and_an_answer() {
        assert!(plan(&words(&["--dir", "r", "--session", "s-1", "q-1", "y"])).is_ok());
        assert!(plan(&words(&["--session", "s-1", "q-1", "y"])).is_err());
        assert!(plan(&words(&["--dir", "r", "q-1", "y"])).is_err());
        assert!(plan(&words(&["--dir", "r", "--session", "s-1", "y"])).is_err());
        assert!(plan(&words(&["--dir", "r", "--session", "s-1", "q-1"])).is_err());
        assert!(plan(&words(&["--dir", "r", "--session", "s-1", "q-1", "y", "n"])).is_err());
    }

    /// The consent words are the stdin answer's own: yes grants, no
    /// refuses, and anything else is refused before a directory is
    /// touched.
    #[test]
    fn only_consent_words_answer() {
        let yes =
            plan(&words(&["--dir", "r", "--session", "s-1", "q-1", "yes"])).expect("yes parses");
        assert!(yes.allowed);
        let no = plan(&words(&["--dir", "r", "--session", "s-1", "q-1", "n"])).expect("no parses");
        assert!(!no.allowed);
        let error = plan(&words(&["--dir", "r", "--session", "s-1", "q-1", "maybe"]))
            .expect_err("maybe refuses");
        assert!(
            error.contains("answer y or n"),
            "the refusal names the words"
        );
    }

    /// The question id is a token: empty or spaced ids refuse,
    /// because the parked session matches its question exactly.
    #[test]
    fn a_question_id_carries_no_space() {
        assert!(plan(&words(&["--dir", "r", "--session", "s-1", "q 1", "y"])).is_err());
    }
}
