//! `wisp answer --dir <session-root> --session <id> <qid> <y|n>` or
//! `wisp answer --dir <session-root> --session <id> --text <answer> <qid>`:
//! the supervisor's answer to a session's parked question.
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

use channels::address;
use corelib::inbox::{self, InboxMessage};
use corelib::SessionId;
use std::path::{Path, PathBuf};

const USAGE: &str =
    "usage: wisp answer --dir <session-root> --session <id> <qid> <y|n> (or --text <answer> <qid>)";

/// What the answer says: a consent word for an approval prompt, or
/// free-form text for an `ask_question` prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AnswerKind {
    Consent(bool),
    Text(String),
}

/// What one invocation of `wisp answer` is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Plan {
    /// The session root. Its answer file is the channel.
    pub(crate) dir: PathBuf,
    /// The session to answer.
    pub(crate) session: String,
    /// The request id from the outbox.
    pub(crate) qid: String,
    /// What the answer says.
    pub(crate) answer: AnswerKind,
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
    let mut text: Option<String> = None;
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
            "--text" => {
                index += 1;
                let Some(answer) = args.get(index) else {
                    return Err(format!("--text needs an answer; {USAGE}"));
                };
                if text.is_some() {
                    return Err(format!("--text given twice; {USAGE}"));
                }
                text = Some(answer.clone());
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
    let answer = match text {
        Some(text) => {
            if words.len() != 1 {
                return Err(format!(
                    "--text takes the answer and one question id; {USAGE}"
                ));
            }
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return Err(format!("--text needs a non-empty answer; {USAGE}"));
            }
            if trimmed.len() > crate::ask_question::ANSWER_MAX_BYTES {
                return Err(format!(
                    "--text answer is over {} bytes; {USAGE}",
                    crate::ask_question::ANSWER_MAX_BYTES
                ));
            }
            if trimmed
                .chars()
                .any(|character| character.is_control() && character != '\n' && character != '\t')
            {
                return Err(format!(
                    "--text answer carries a control character; {USAGE}"
                ));
            }
            AnswerKind::Text(trimmed.to_string())
        }
        None => {
            if words.len() != 2 {
                return Err(format!("a question id and an answer are required; {USAGE}"));
            }
            let Some(allowed) = crate::plain::answer_words(words[1].trim()) else {
                return Err(format!("answer y or n; {USAGE}"));
            };
            AnswerKind::Consent(allowed)
        }
    };
    let qid = words[0].trim().to_string();
    if qid.is_empty() || qid.chars().any(char::is_whitespace) {
        return Err(format!("a question id carries no space; {USAGE}"));
    }
    Ok(Plan {
        dir: PathBuf::from(dir),
        session,
        qid,
        answer,
    })
}

/// What kind of park one outbox request names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ParkKind {
    /// A `confirm` approval prompt: the answer is a consent word.
    Confirm,
    /// A `question` prompt (`tool/ask_question`): the answer is free text.
    Question,
}

/// What one answer submission did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SubmitOutcome {
    /// This call appended the answer line to the answer file.
    Recorded,
    /// An answer for the same session and qid was already in the file.
    AlreadyRecorded,
}

/// Why one answer was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AnswerError {
    /// The question id is not a usable park id.
    BadQid(String),
    /// The qid is not a park in this session's outbox.
    NotParked(String),
    /// The answer does not fit the parked request.
    Refused(String),
    /// Reading or writing the outbox or answer file failed.
    Io(String),
}

impl std::fmt::Display for AnswerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadQid(reason)
            | Self::NotParked(reason)
            | Self::Refused(reason)
            | Self::Io(reason) => f.write_str(reason),
        }
    }
}

/// The kind of park the named qid is in one session root's outbox.
///
/// Only a `confirm` or `question` addressed to this session is a park:
/// an unknown qid, another session's request, and a `notify` notice
/// read as `None`.
pub(crate) fn park_kind(
    root: &Path,
    session: &str,
    qid: &str,
) -> Result<Option<ParkKind>, AnswerError> {
    if !address::is_qid(qid) {
        return Err(AnswerError::BadQid(format!(
            "qid {qid:?} is not a question id"
        )));
    }
    let outbox_path = root.join(inbox::UI_FILE);
    let (requests, _) = inbox::read_ui_from(&outbox_path, 0).map_err(|error| {
        AnswerError::Io(format!("cannot read {}: {error}", outbox_path.display()))
    })?;
    Ok(requests
        .iter()
        .find(|request| request.session == session && request.token == qid)
        .and_then(|request| match request.text.split('\n').next() {
            Some("confirm") => Some(ParkKind::Confirm),
            Some("question") => Some(ParkKind::Question),
            _ => None,
        }))
}

/// Whether an answer for the same session and qid is already in the
/// session's answer file. The rule is the channel host's: a consent
/// answer counts when it carries a consent word, a question answer
/// when it carries non-empty text.
pub(crate) fn answer_recorded(
    root: &Path,
    session: &str,
    qid: &str,
    kind: ParkKind,
) -> Result<bool, AnswerError> {
    let answers_path = root.join(inbox::UI_ANSWER_FILE);
    let (answers, _) = inbox::read_ui_answers_from(&answers_path, 0).map_err(|error| {
        AnswerError::Io(format!("cannot read {}: {error}", answers_path.display()))
    })?;
    Ok(answers.iter().any(|answer| {
        answer.session == session
            && answer.token == qid
            && match kind {
                ParkKind::Question => !answer.text.trim().is_empty(),
                ParkKind::Confirm => crate::plain::answer_words(answer.text.trim()).is_some(),
            }
    }))
}

/// Writes one answer for the named park to the session's UI answer file,
/// unless an answer for the same session and qid is already recorded.
/// The first answer wins; a repeat appends nothing.
pub(crate) fn submit_answer(
    root: &Path,
    session: &str,
    qid: &str,
    answer: &AnswerKind,
) -> Result<SubmitOutcome, AnswerError> {
    let kind = park_kind(root, session, qid)?.ok_or_else(|| {
        AnswerError::NotParked(format!("question {qid} is not a park in session {session}"))
    })?;
    let text = match (kind, answer) {
        (ParkKind::Confirm, AnswerKind::Text(_)) => {
            return Err(AnswerError::Refused(format!(
                "question {qid} is a confirmation, not an answer prompt"
            )))
        }
        (ParkKind::Question, AnswerKind::Consent(_)) => {
            return Err(AnswerError::Refused(format!(
                "question {qid} requires an answer text"
            )))
        }
        (ParkKind::Confirm, AnswerKind::Consent(allow)) => {
            if *allow { "y" } else { "n" }.to_string()
        }
        (ParkKind::Question, AnswerKind::Text(raw)) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(AnswerError::Refused(format!(
                    "question {qid} requires an answer text"
                )));
            }
            if trimmed.len() > crate::ask_question::ANSWER_MAX_BYTES {
                return Err(AnswerError::Refused(format!(
                    "answer for question {qid} is over {} bytes",
                    crate::ask_question::ANSWER_MAX_BYTES
                )));
            }
            if trimmed
                .chars()
                .any(|character| character.is_control() && character != '\n' && character != '\t')
            {
                return Err(AnswerError::Refused(format!(
                    "answer for question {qid} carries a control character"
                )));
            }
            trimmed.to_string()
        }
    };
    if answer_recorded(root, session, qid, kind)? {
        return Ok(SubmitOutcome::AlreadyRecorded);
    }
    let answers_path = root.join(inbox::UI_ANSWER_FILE);
    inbox::append_ui_answer(
        &answers_path,
        &InboxMessage {
            token: qid.to_string(),
            session: session.to_string(),
            text,
        },
    )
    .map_err(|error| {
        AnswerError::Io(format!("cannot write {}: {error}", answers_path.display()))
    })?;
    Ok(SubmitOutcome::Recorded)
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
    let (text, label) = match &plan.answer {
        AnswerKind::Consent(true) => ("y".to_string(), "yes".to_string()),
        AnswerKind::Consent(false) => ("n".to_string(), "no".to_string()),
        AnswerKind::Text(text) => (text.clone(), format!("{text:?}")),
    };
    let message = InboxMessage {
        token: plan.qid.clone(),
        session: plan.session.clone(),
        text,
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
        label,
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
        assert_eq!(yes.answer, AnswerKind::Consent(true));
        let no = plan(&words(&["--dir", "r", "--session", "s-1", "q-1", "n"])).expect("no parses");
        assert_eq!(no.answer, AnswerKind::Consent(false));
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

    #[test]
    fn text_answers_parse_and_refuse_empty_or_mixed_forms() {
        let parsed = plan(&words(&[
            "--dir",
            "r",
            "--session",
            "s-1",
            "--text",
            "  option two  ",
            "q-1",
        ]))
        .expect("--text parses");
        assert_eq!(parsed.qid, "q-1");
        assert_eq!(parsed.answer, AnswerKind::Text("option two".to_string()));
        assert!(plan(&words(&["--dir", "r", "--session", "s-1", "--text"])).is_err());
        assert!(plan(&words(&[
            "--dir",
            "r",
            "--session",
            "s-1",
            "--text",
            "   ",
            "q-1"
        ]))
        .is_err());
        assert!(plan(&words(&[
            "--dir",
            "r",
            "--session",
            "s-1",
            "--text",
            "yes",
            "q-1",
            "n"
        ]))
        .is_err());
        let long = "a".repeat(crate::ask_question::ANSWER_MAX_BYTES + 1);
        assert!(plan(&words(&[
            "--dir",
            "r",
            "--session",
            "s-1",
            "--text",
            &long,
            "q-1"
        ]))
        .is_err());
    }
}
