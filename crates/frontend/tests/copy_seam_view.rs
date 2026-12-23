//! View side of the copy seam: `SessionView::last_assistant_text`.
//!
//! The seam itself lives in `core` and is pure; the CLI's
//! `/copy` is the thing that reaches into the view to get the
//! last answer. The contract that joins them is the accessor's
//! behavior:
//!
//! - empty view → `None`
//! - one user, no assistant → `None`
//! - one user + one assistant (no chunks) → the assistant text
//! - several users, several assistants → the *latest* assistant
//!   wins, even after a streaming restart that cleared the partial
//! - a system line after the assistant does not displace the
//!   assistant
//!
//! The frontend does not know what `/copy` is; the accessor is
//! just a read. The CLI's seam is what turns the result into a
//! clipboard.

use frontend::view::{Role, SessionView};

#[test]
fn empty_view_has_no_assistant() {
    let view = SessionView::default();
    assert_eq!(view.last_assistant_text(), None);
}

#[test]
fn user_only_has_no_assistant() {
    let mut view = SessionView::default();
    view.push_user("hello?");
    assert_eq!(view.last_assistant_text(), None);
}

#[test]
fn one_user_one_assistant_returns_the_assistant_text() {
    let mut view = SessionView::default();
    view.push_user("the question");
    view.begin_assistant();
    view.append_chunk("the answer");
    assert_eq!(view.last_assistant_text(), Some("the answer".to_string()));
}

#[test]
fn the_latest_assistant_wins_even_after_a_restart() {
    let mut view = SessionView::default();
    view.push_user("first question");
    view.begin_assistant();
    view.append_chunk("partial first answer");
    view.restart_assistant();
    view.append_chunk("rewritten first answer");
    view.push_user("second question");
    view.begin_assistant();
    view.append_chunk("second answer");
    // The streaming restart clears the partial, so the "first"
    // assistant line ends up as "rewritten first answer"; the
    // *latest* assistant line is the second one. This is the
    // shape `/copy` is asked to honor.
    assert_eq!(
        view.last_assistant_text(),
        Some("second answer".to_string())
    );
}

#[test]
fn a_system_line_after_the_assistant_does_not_displace_it() {
    let mut view = SessionView::default();
    view.push_user("ask");
    view.begin_assistant();
    view.append_chunk("the answer");
    view.push_system("status: done");
    // The system line is metadata, not a new assistant turn.
    assert_eq!(view.last_assistant_text(), Some("the answer".to_string()));
}

#[test]
fn empty_assistant_text_is_some_with_empty_string() {
    let mut view = SessionView::default();
    view.push_user("ask");
    view.begin_assistant();
    // The assistant was started but never appended to. The
    // accessor returns the empty string rather than `None`
    // because the assistant *did* begin — it is the most
    // recent assistant role, just one with no payload yet.
    // The CLI's `/copy` is the place that decides what an
    // empty copy means ("copy: copied (0 bytes)").
    assert_eq!(view.last_assistant_text(), Some(String::new()));
    // Sanity: a user line after the empty assistant would
    // *not* make the accessor "go back" to a previous
    // assistant — there is no previous one — but it also
    // would not change the fact that the latest assistant is
    // empty. The behavior is what `/copy` wants.
    let _ = Role::Assistant;
}
