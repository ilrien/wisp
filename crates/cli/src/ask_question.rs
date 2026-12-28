//! Opt-in built-in `tool/ask_question`: the model asks one question,
//! optionally with two or three choices, and the turn parks until the
//! answer arrives on the session's existing parked-question surfaces.
//!
//! Disabled unless the user config enables `tools.builtins =
//! ask_question` (eve parity: opt-in, never in the default loadout).
//! It runs under the same catalog, hard-deny, approval, sandbox, and
//! journal paths as every host tool; the answer rides the pending
//! call's result so the model's next request sees it as an ordinary
//! tool result. See `docs/design/tool-approval-shapes-v0.md`.
//!
//! Not a decision model and not a remote input channel: an open-ended
//! answer is any bounded text, an option answer is one of the declared
//! labels (or its 1-based number), and a session with no answer surface
//! returns `{"status":"unavailable"}` instead of parking.

use provider::JVal;

/// The optional built-in host tool shipped by this module.
pub(crate) const ASK_QUESTION_TOOL: &str = "tool/ask_question";
/// The `tools.builtins` name that enables this capability.
pub(crate) const BUILTIN_NAME: &str = config::BUILTIN_ASK_QUESTION;
/// Provider-facing description; kept short because it rides every
/// request whenever the optional built-in is enabled.
pub(crate) const TOOL_DESCRIPTION: &str = "ask the user one question and wait for the answer; question is required, options may offer two or three exclusive choices with label and description; returns status answered with answer, status unavailable when input cannot be requested, or interrupted when dismissed";
/// Bounds for one question body.
pub(crate) const QUESTION_MAX_BYTES: usize = 2000;
/// Bounds for one option label.
pub(crate) const OPTION_LABEL_MAX_BYTES: usize = 80;
/// Bounds for one option description.
pub(crate) const OPTION_DESCRIPTION_MAX_BYTES: usize = 200;
/// Bound for one answer text.
pub(crate) const ANSWER_MAX_BYTES: usize = 4096;

/// One option the user can pick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OptionChoice {
    pub label: String,
    pub description: String,
}

/// A validated `tool/ask_question` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct QuestionRequest {
    pub question: String,
    pub options: Vec<OptionChoice>,
}

fn clean_text<'a>(value: &'a str, what: &str, max: usize) -> Result<&'a str, String> {
    if value.trim().is_empty() {
        return Err(format!("{what} must not be empty"));
    }
    if value.len() > max {
        return Err(format!("{what} exceeds {max} bytes"));
    }
    if value
        .chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\t'))
    {
        return Err(format!("{what} contains a control character"));
    }
    Ok(value)
}

/// Parses and validates the tool's JSON arguments. Every failure is a
/// named reason the model reads as the call's result.
pub(crate) fn parse_request(args: &[u8]) -> Result<QuestionRequest, String> {
    let value = provider::parse_json(args)
        .map_err(|_| "ask_question requires a JSON object".to_string())?;
    let JVal::Obj(fields) = value else {
        return Err("ask_question requires a JSON object".to_string());
    };
    for (key, _) in &fields {
        if key != "question" && key != "options" {
            return Err(format!("unknown field {key:?}"));
        }
    }
    let question = fields
        .iter()
        .rev()
        .find(|(key, _)| key == "question")
        .and_then(|(_, value)| value.as_str())
        .ok_or_else(|| "question must be a string".to_string())?;
    let question = clean_text(question, "question", QUESTION_MAX_BYTES)?.to_string();
    let options = match fields
        .iter()
        .rev()
        .find(|(key, _)| key == "options")
        .map(|(_, value)| value)
    {
        None => Vec::new(),
        Some(JVal::Arr(items)) => {
            if items.len() != 2 && items.len() != 3 {
                return Err("options must contain two or three choices".to_string());
            }
            let mut out = Vec::with_capacity(items.len());
            for (index, item) in items.iter().enumerate() {
                let JVal::Obj(pairs) = item else {
                    return Err(format!("options[{index}] must be an object"));
                };
                for (key, _) in pairs {
                    if key != "label" && key != "description" {
                        return Err(format!("options[{index}] has unknown field {key:?}"));
                    }
                }
                let label = pairs
                    .iter()
                    .rev()
                    .find(|(key, _)| key == "label")
                    .and_then(|(_, value)| value.as_str())
                    .ok_or_else(|| format!("options[{index}].label must be a string"))?;
                let description = pairs
                    .iter()
                    .rev()
                    .find(|(key, _)| key == "description")
                    .and_then(|(_, value)| value.as_str())
                    .ok_or_else(|| format!("options[{index}].description must be a string"))?;
                let label = clean_text(label, "option label", OPTION_LABEL_MAX_BYTES)?.to_string();
                let description = clean_text(
                    description,
                    "option description",
                    OPTION_DESCRIPTION_MAX_BYTES,
                )?
                .to_string();
                if out
                    .iter()
                    .any(|existing: &OptionChoice| existing.label == label)
                {
                    return Err(
                        "options must be mutually exclusive with distinct labels".to_string()
                    );
                }
                out.push(OptionChoice { label, description });
            }
            out
        }
        Some(_) => return Err("options must be an array".to_string()),
    };
    Ok(QuestionRequest { question, options })
}

/// The `ui.outbox` body for one parked question: the question text,
/// then one `- label — description` line per option.
pub(crate) fn outbox_body(request: &QuestionRequest) -> String {
    let mut body = request.question.clone();
    for option in &request.options {
        body.push_str("\n- ");
        body.push_str(&option.label);
        body.push_str(" — ");
        body.push_str(&option.description);
    }
    body
}

/// Normalizes one answer against the question: an option label (exact
/// or case-insensitive) or a 1-based option number resolves to that
/// label; any other text is free-form and returned trimmed. Empty and
/// oversized answers are refused.
pub(crate) fn normalize_answer(request: &QuestionRequest, raw: &str) -> Result<String, String> {
    let answer = raw.trim();
    if answer.is_empty() {
        return Err("the answer is empty".to_string());
    }
    if answer.len() > ANSWER_MAX_BYTES {
        return Err(format!("the answer exceeds {ANSWER_MAX_BYTES} bytes"));
    }
    if answer
        .chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\t'))
    {
        return Err("the answer contains a control character".to_string());
    }
    let number = answer.parse::<usize>().ok();
    for (index, option) in request.options.iter().enumerate() {
        if answer == option.label
            || answer.eq_ignore_ascii_case(&option.label)
            || number == Some(index + 1)
        {
            return Ok(option.label.clone());
        }
    }
    Ok(answer.to_string())
}

/// `{"status":"answered","answer":"…"}` for one settled question.
pub(crate) fn answered_result(answer: &str) -> Vec<u8> {
    format!(
        "{{\"status\":\"answered\",\"answer\":{}}}",
        provider::esc(answer)
    )
    .into_bytes()
}

/// `{"status":"unavailable"}` when the session cannot request input.
pub(crate) fn unavailable_result() -> Vec<u8> {
    b"{\"status\":\"unavailable\"}".to_vec()
}

/// `{"interrupted":true}` when the question was dismissed or the turn
/// cancelled before an answer arrived.
pub(crate) fn interrupted_result() -> Vec<u8> {
    b"{\"interrupted\":true}".to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_minimal_question_parses() {
        let parsed = parse_request(br#"{"question":"Which branch?"}"#).expect("parses");
        assert_eq!(parsed.question, "Which branch?");
        assert!(parsed.options.is_empty());
        assert_eq!(outbox_body(&parsed), "Which branch?");
    }

    #[test]
    fn options_must_be_two_or_three_distinct_choices() {
        let one = parse_request(
            br#"{"question":"Pick","options":[{"label":"A","description":"first"}]}"#,
        );
        assert!(one
            .expect_err("one option refuses")
            .contains("two or three"));
        let four = parse_request(
            br#"{"question":"Pick","options":[{"label":"A","description":"a"},{"label":"B","description":"b"},{"label":"C","description":"c"},{"label":"D","description":"d"}]}"#,
        );
        assert!(four
            .expect_err("four options refuse")
            .contains("two or three"));
        let duplicate = parse_request(
            br#"{"question":"Pick","options":[{"label":"A","description":"a"},{"label":"A","description":"b"}]}"#,
        );
        assert!(duplicate
            .expect_err("duplicate labels refuse")
            .contains("distinct"));
        let missing = parse_request(
            br#"{"question":"Pick","options":[{"label":"A","description":"a"},{"label":"B"}]}"#,
        );
        assert!(missing
            .expect_err("description required")
            .contains("description"));
    }

    #[test]
    fn labels_numbers_and_free_text_normalize() {
        let request = parse_request(
            br#"{"question":"Pick","options":[{"label":"Blue","description":"cool"},{"label":"Green","description":"calm"}]}"#,
        )
        .expect("parses");
        assert_eq!(normalize_answer(&request, "blue").expect("label"), "Blue");
        assert_eq!(normalize_answer(&request, "2").expect("number"), "Green");
        assert_eq!(
            normalize_answer(&request, "  something else  ").expect("free text"),
            "something else"
        );
        assert!(normalize_answer(&request, "   ").is_err());
    }

    #[test]
    fn the_outbox_body_names_options() {
        let request = parse_request(
            br#"{"question":"Pick one","options":[{"label":"A","description":"first choice"},{"label":"B","description":"second choice"}]}"#,
        )
        .expect("parses");
        assert_eq!(
            outbox_body(&request),
            "Pick one\n- A — first choice\n- B — second choice"
        );
    }

    #[test]
    fn unknown_fields_and_oversize_text_refuse() {
        assert!(parse_request(br#"{"question":"Q?","extra":1}"#)
            .expect_err("unknown field")
            .contains("extra"));
        let huge = format!(
            "{{\"question\":\"{}\"}}",
            "x".repeat(QUESTION_MAX_BYTES + 1)
        );
        assert!(parse_request(huge.as_bytes())
            .expect_err("oversize question")
            .contains("exceeds"));
        assert_eq!(
            String::from_utf8(answered_result("Blue")).expect("utf8"),
            "{\"status\":\"answered\",\"answer\":\"Blue\"}"
        );
    }
}
