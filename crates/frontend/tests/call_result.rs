//! A call's result, joined to the call's row.
//!
//! The transcript records one row per call, and the row carries what
//! came back: collapsed, behind a marker that says how many lines are
//! hidden and which key shows them. The facts are asserted here
//! rather than in a renderer fixture, because a renderer fixture can
//! only show what a surface chose to draw — the claim that the
//! *model* carries the fact is the one a surface cannot make.

use frontend::view::{Role, SessionView, RESULT_CHORD, RESULT_PREVIEW_LINES};

/// A result of `lines` lines, each one numbered.
fn output(lines: usize) -> String {
    let mut text = String::new();
    for index in 0..lines {
        text.push_str(&format!("line {index}\n"));
    }
    text
}

#[test]
fn a_settled_result_joins_the_calls_row_behind_a_marker() {
    let mut view = SessionView::new();
    let row = view.push_call("fs/read", "path=README.md");
    view.attach_result(row, &output(24));

    let text = view.lines()[row].text.clone();
    assert!(
        text.starts_with("fs/read  path=README.md\n"),
        "the row keeps the call's header: {text:?}"
    );
    assert!(
        text.contains("line 0\n") && text.contains(&format!("line {}", RESULT_PREVIEW_LINES - 1)),
        "the row shows the preview: {text:?}"
    );
    assert!(
        !text.contains(&format!("line {RESULT_PREVIEW_LINES}")),
        "the row hides what is past the preview: {text:?}"
    );
    assert!(
        text.ends_with(&format!(
            "... ({} more lines, {RESULT_CHORD} to expand)",
            24 - RESULT_PREVIEW_LINES
        )),
        "the marker names how many lines are hidden and the key that shows them: {text:?}"
    );
}

/// The hidden count is a fact about the output, not a constant: a
/// result one line past the preview hides one line, and a result
/// that fits hides none.
#[test]
fn the_marker_counts_the_lines_it_hides() {
    let mut view = SessionView::new();
    let row = view.push_call("bash/run", "command=seq 1 12");
    view.attach_result(row, &output(12));
    let text = view.lines()[row].text.clone();
    assert!(
        text.ends_with(&format!(
            "... ({} more lines, {RESULT_CHORD} to expand)",
            12 - RESULT_PREVIEW_LINES
        )),
        "the marker counts the hidden lines: {text:?}"
    );

    let mut view = SessionView::new();
    let row = view.push_call("bash/run", "command=seq 1 3");
    view.attach_result(row, &output(3));
    let text = view.lines()[row].text.clone();
    assert!(
        !text.contains("more lines"),
        "a result that fits shows whole, with no marker about nothing: {text:?}"
    );
    assert!(
        text.ends_with("line 2"),
        "the whole result is there: {text:?}"
    );
}

/// The chord expands every result and collapses them again: one flag
/// for the whole transcript, because an operator reads a turn, not a
/// row.
#[test]
fn the_chord_expands_the_result_and_collapses_it_again() {
    let mut view = SessionView::new();
    let row = view.push_call("fs/read", "path=README.md");
    view.attach_result(row, &output(24));
    let collapsed = view.lines()[row].text.clone();

    view.toggle_results();
    let expanded = view.lines()[row].text.clone();
    assert_ne!(expanded, collapsed, "the chord changed the row");
    assert!(
        expanded.contains(&format!("line {}", 24 - 1)),
        "the expanded row shows every line: {expanded:?}"
    );
    assert!(
        !expanded.contains("more lines"),
        "nothing is hidden when the row is expanded: {expanded:?}"
    );

    view.toggle_results();
    assert_eq!(
        view.lines()[row].text,
        collapsed,
        "the chord collapses the row again"
    );
}

#[test]
fn a_long_single_line_is_abbreviated_without_losing_the_result() {
    let mut view = SessionView::new();
    let row = view.push_call("fs/read", "path=wide.txt");
    let body = format!("{}END\n", "界".repeat(1024));
    view.attach_result(row, &body);
    let collapsed = &view.lines()[row].text;
    assert!(collapsed.contains("界…"));
    assert!(collapsed.contains(RESULT_CHORD));
    assert!(!collapsed.contains("END"));
    assert_eq!(view.result_text_at(row), Some(body.as_str()));
    view.toggle_results();
    assert!(view.lines()[row].text.ends_with("END"));
    view.toggle_results();
    assert_eq!(view.last_result_text(0), Some(body.as_str()));
}

/// The row's text is what the operator reads, and the executor's own
/// text is what the pipe prints: the same bytes, read from two
/// places.
#[test]
fn the_result_text_is_the_executors_own() {
    let mut view = SessionView::new();
    let row = view.push_call("bash/run", "command=printf hello");
    view.attach_result(row, "hello\n");
    assert_eq!(
        view.last_result_text(0),
        Some("hello\n"),
        "the result keeps the newline the executor wrote"
    );
}

/// A turn that ended on a call has no assistant text of its own, and
/// the call's result is what the operator was shown — so the result
/// answers.
#[test]
fn a_turn_that_ended_on_a_call_answers_with_the_result() {
    let mut view = SessionView::new();
    let row = view.push_call("bash/run", "command=printf hello");
    view.attach_result(row, "hello\n");

    assert_eq!(
        view.settled_reply(0).as_deref(),
        Some("hello\n"),
        "the result is the reply"
    );
    assert!(
        view.recorded_since(0),
        "a turn that ended on a call recorded an answer"
    );
}

/// The assistant's own text still wins: it comes after the call that
/// produced the result, and it is the answer to the question the
/// operator asked.
#[test]
fn the_assistants_text_wins_over_the_result() {
    let mut view = SessionView::new();
    let row = view.push_call("bash/run", "command=printf hello");
    view.attach_result(row, "hello\n");
    view.begin_assistant();
    view.append_chunk("all done");

    assert_eq!(
        view.settled_reply(0).as_deref(),
        Some("all done"),
        "the assistant's answer is the reply"
    );
}

/// A round that streamed nothing leaves its line behind, empty —
/// a follow-up the model answered with silence after its tool
/// result. The reply is the last thing said, not the last line
/// opened, so the blank trailing line does not shadow earlier text.
#[test]
fn a_silent_follow_up_round_does_not_blank_the_reply() {
    let mut view = SessionView::new();
    view.begin_assistant();
    view.append_chunk("first answer");
    view.begin_assistant();

    assert_eq!(
        view.settled_reply(0).as_deref(),
        Some("first answer"),
        "the earlier text answers, not the empty trailing line"
    );
}

/// Whitespace-only is contentless the same way: the harness reads a
/// spaces-only line as blank, so the reply rule does too.
#[test]
fn a_whitespace_only_trailing_line_does_not_blank_the_reply() {
    let mut view = SessionView::new();
    view.begin_assistant();
    view.append_chunk("first answer");
    view.begin_assistant();
    view.append_chunk("   ");

    assert_eq!(
        view.settled_reply(0).as_deref(),
        Some("first answer"),
        "the earlier text answers, not the blank trailing line"
    );
}

/// A turn whose every line is blank keeps its blank reply: nothing
/// was said at all, and the reply does not invent an answer.
#[test]
fn an_all_silent_turn_keeps_its_blank_reply() {
    let mut view = SessionView::new();
    view.begin_assistant();
    view.begin_assistant();

    assert_eq!(
        view.settled_reply(0).as_deref(),
        Some(""),
        "silence stays silence"
    );
    assert!(
        view.recorded_since(0),
        "the empty lines still count as recorded"
    );
}

/// A reply never echoes an earlier turn: the same rule the assistant
/// lines follow.
#[test]
fn a_reply_never_echoes_an_earlier_turns_result() {
    let mut view = SessionView::new();
    let row = view.push_call("bash/run", "command=printf hello");
    view.attach_result(row, "hello\n");
    let turn_start = view.lines().len();

    assert_eq!(
        view.settled_reply(turn_start),
        None,
        "the next turn has no answer of its own yet"
    );
}

/// The approval note trails a call's output and is not an answer: it
/// says what the operator decided, not what came back.
#[test]
fn the_approval_note_is_not_a_reply() {
    let mut view = SessionView::new();
    view.push_system("[approval bash/run: Granted — for this session]");
    assert_eq!(
        view.settled_reply(0),
        None,
        "an approval note on its own is not a reply"
    );
    assert!(
        !view.recorded_since(0),
        "an approval note on its own is not a recorded answer"
    );
}

/// A call row that is not a call row, and a call row that already
/// carries a result, are both refused: the output belongs to one
/// call, and a second one would be a second answer to the same
/// question.
#[test]
fn a_result_joins_one_call_row_only() {
    let mut view = SessionView::new();
    let row = view.push_call("fs/read", "path=README.md");
    view.attach_result(row, "first\n");
    view.attach_result(row, "second\n");

    assert!(
        view.lines()[row].text.contains("first"),
        "the first result stands"
    );
    assert!(
        !view.lines()[row].text.contains("second"),
        "the second result is refused: {:?}",
        view.lines()[row].text
    );

    view.begin_assistant();
    let assistant = view.lines().len() - 1;
    view.attach_result(assistant, "not a call's output\n");
    assert_eq!(
        view.lines()[assistant].role,
        Role::Assistant,
        "an assistant row is not a call row"
    );
    assert!(
        !view.lines()[assistant].text.contains("not a call's output"),
        "the result is refused on a row that is not a call row"
    );
}
