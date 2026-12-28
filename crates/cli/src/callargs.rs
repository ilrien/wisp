//! What a call acted on, and what an operator must read to answer it.
//!
//! Two questions, one parse of the call's arguments:
//!
//! - the **subject** — what the call acts on: the file, the command,
//!   the directory. It is what names the call on a tool row and on the
//!   run's live line, so `bash/run` reads as the command that ran and
//!   not as the name of a tool.
//! - the **detail** — what an operator must read to answer an approval
//!   prompt: the call's arguments, in words rather than in JSON. The
//!   question was `allow bash/run {"command": "sleep 8"}?`; the same
//!   facts read as `allow bash/run command=sleep 8?`.
//!
//! Both come from the same parsed arguments, so the row, the live line
//! and the question cannot drift about what the call was.
//!
//! Nothing here reads a clock, a terminal or a provider: the module is
//! a reader of a call's own arguments.

use provider::parse_json;

/// The longest subject a label carries.
///
/// A subject is a label, not a document. The row and the live line clip
/// to the terminal's width anyway; the cap here is what keeps a
/// megabyte of file content from being copied into a label before the
/// renderer ever sees it.
const SUBJECT_MAX: usize = 120;

/// The keys that name a path, in the order they are preferred.
const PATH_KEYS: [&str; 4] = ["path", "file", "target", "url"];

/// The keys that name a command.
const COMMAND_KEYS: [&str; 2] = ["command", "cmd"];

/// The keys that name a repository.
const REPO_KEYS: [&str; 2] = ["repo", "repository"];

/// The call's arguments, read as named strings.
///
/// Only string fields are read. A number or a boolean says how much
/// or whether, not what, and a label made of them ("limit=100") is
/// noise where a path or a command is the fact.
struct Fields(Vec<(String, String)>);

impl Fields {
    /// The first field named by `keys`, in the order the keys are
    /// given.
    fn get(&self, keys: &[&str]) -> Option<&str> {
        for key in keys {
            if let Some((_, value)) = self.0.iter().find(|(name, _)| name == key) {
                return Some(value.as_str());
            }
        }
        None
    }
}

/// Reads a call's arguments as named strings.
///
/// An argument list that is not a JSON object of strings reads as no
/// fields: a call whose shape this module does not know gets no
/// subject and keeps whatever detail it had, rather than a subject
/// built out of a guess.
fn fields(args: &[u8]) -> Fields {
    let Ok(value) = parse_json(args) else {
        return Fields(Vec::new());
    };
    let mut out = Vec::new();
    if let provider::JVal::Obj(pairs) = value {
        for (key, item) in pairs {
            if let Some(text) = item.as_str() {
                out.push((key, text.to_string()));
            }
        }
    }
    Fields(out)
}

/// What the call acted on, in the operator's words.
///
/// Empty when the arguments name nothing this module reads: a subject
/// is a fact, and a made-up one is worse than none.
pub(crate) fn subject(name: &str, args: &[u8]) -> String {
    let fields = fields(args);
    let raw = if name.starts_with("fs/") {
        fields.get(&PATH_KEYS)
    } else if name == "bash/run" || name == "tool/shell" {
        fields.get(&COMMAND_KEYS)
    } else if name == "tool/search" {
        fields.get(&["query"])
    } else if name == "tool/diagnostics" {
        fields
            .get(&["path"])
            .or_else(|| fields.get(&["query"]))
            .or_else(|| fields.get(&["action"]))
    } else if name == "tool/ask_question" {
        fields.get(&["question"])
    } else if name == "tool/web_fetch" {
        fields.get(&["url"])
    } else if name == "tool/web_search" {
        fields.get(&["query"])
    } else if name.starts_with("git/") {
        fields.get(&PATH_KEYS).or_else(|| fields.get(&REPO_KEYS))
    } else {
        fields
            .get(&PATH_KEYS)
            .or_else(|| fields.get(&COMMAND_KEYS))
            .or_else(|| fields.get(&REPO_KEYS))
    };
    let Some(raw) = raw else {
        return String::new();
    };
    let flattened = flatten(raw);
    if flattened.is_empty() {
        return String::new();
    }
    truncate(&flattened, SUBJECT_MAX)
}

/// The call's detail: what an operator must read to answer a prompt.
///
/// The arguments, named. A call with no readable arguments keeps the
/// detail it had, so nothing is lost by not understanding a shape.
pub(crate) fn detail(args: &[u8], max: usize) -> Option<String> {
    let fields = fields(args);
    if fields.0.is_empty() {
        return None;
    }
    let rendered: Vec<String> = fields
        .0
        .iter()
        .map(|(key, value)| format!("{key}={}", escaped(value)))
        .collect();
    Some(truncate(&rendered.join(" "), max))
}

/// One line, with the runs of whitespace folded to single spaces.
///
/// A subject is a label: a command with a newline in it must not
/// break the row it sits on.
fn flatten(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut space = false;
    for character in text.chars() {
        if character.is_whitespace() {
            space = true;
            continue;
        }
        if space && !out.is_empty() {
            out.push(' ');
        }
        space = false;
        out.push(character);
    }
    out
}

/// A value as it reads on one line.
///
/// A newline is shown as the escape `\n` rather than folded away: this
/// text is what an operator approves, and a command that reads as
/// `sleep 8` but runs as `sleep 8 && rm -rf /` must not lose its
/// second line in the one place the operator reads it.
fn escaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push(' '),
            character if character.is_control() => out.push(' '),
            character => out.push(character),
        }
    }
    out
}

/// The first `max` characters, with an ellipsis when something was cut.
fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shell_call_names_the_command() {
        let args = br#"{"command":"sleep 8 && printf 'ok'"}"#;
        assert_eq!(subject("bash/run", args), "sleep 8 && printf 'ok'");
    }

    #[test]
    fn a_diagnostics_call_names_its_target_or_action() {
        assert_eq!(
            subject(
                "tool/diagnostics",
                br#"{"action":"outline","path":"src/lib.rs"}"#
            ),
            "src/lib.rs"
        );
        assert_eq!(
            subject("tool/diagnostics", br#"{"action":"find","query":"greet"}"#),
            "greet"
        );
        assert_eq!(
            subject("tool/diagnostics", br#"{"action":"status"}"#),
            "status"
        );
    }

    #[test]
    fn a_file_call_names_the_path() {
        let args = br#"{"path":"notes.txt","content":"hello\n"}"#;
        assert_eq!(subject("fs/write", args), "notes.txt");
    }

    #[test]
    fn a_call_with_no_readable_arguments_has_no_subject() {
        assert_eq!(subject("mcp/thing", b"{}"), "");
        assert_eq!(subject("mcp/thing", b"not json"), "");
    }

    #[test]
    fn the_detail_names_the_arguments_without_json_punctuation() {
        let args = br#"{"path":"notes.txt","content":"hello\n"}"#;
        assert_eq!(
            detail(args, 2048).as_deref(),
            Some("path=notes.txt content=hello\\n")
        );
    }

    #[test]
    fn a_newline_survives_the_detail_as_an_escape() {
        let args = br#"{"command":"sleep 8\nrm -rf /tmp/x"}"#;
        let detail = detail(args, 2048).expect("a detail");
        assert!(
            detail.contains("\\n"),
            "the second line must stay visible: {detail}"
        );
    }

    #[test]
    fn a_subject_is_bounded() {
        let long = "x".repeat(SUBJECT_MAX * 2);
        let args = format!(r#"{{"path":"{long}"}}"#);
        let subject = subject("fs/read", args.as_bytes());
        assert!(subject.chars().count() <= SUBJECT_MAX, "{subject}");
    }

    #[test]
    fn web_tools_name_their_url_and_query() {
        assert_eq!(
            subject("tool/web_fetch", br#"{"url":"https://example.com/a"}"#),
            "https://example.com/a"
        );
        assert_eq!(
            subject("tool/web_search", br#"{"query":"wisp parity"}"#),
            "wisp parity"
        );
    }
}
