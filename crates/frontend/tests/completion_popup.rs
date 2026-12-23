//! The inline completion popup: what the token being typed can become,
//! and which of those the operator has picked.
//!
//! The popup is view state, so it is tested here rather than in the
//! completer that fills it: what the view owns is the pick, the
//! clearing, and the keys that move it. Where the candidates come
//! from is the completer's business, and the completer's own tests
//! cover that.
use frontend::view::{CompletionCandidate, InputKey, SessionView};

fn candidate(text: &str, detail: &str) -> CompletionCandidate {
    CompletionCandidate::new(text, detail)
}

fn with_candidates() -> SessionView {
    let mut view = SessionView::new();
    view.set_completion_candidates(vec![
        candidate("/model", "switch the live model"),
        candidate("/models", "list the cached catalogs"),
        candidate("/mcp", "manage MCP servers"),
    ]);
    view
}

#[test]
fn the_popup_starts_closed_and_opens_with_the_first_candidate_picked() {
    let mut view = SessionView::new();
    assert!(!view.completion_is_open(), "nothing to show yet");
    assert!(view.completion_selected().is_none(), "and nothing picked");

    view.set_completion_candidates(vec![
        candidate("/model", "switch the live model"),
        candidate("/models", "list the cached catalogs"),
    ]);
    assert!(view.completion_is_open(), "the popup is open");
    assert_eq!(view.completion_selected_index(), 0, "the best match leads");
    assert_eq!(
        view.completion_selected().map(|c| c.text.as_str()),
        Some("/model")
    );
    assert_eq!(
        view.completion_candidates().len(),
        2,
        "the list is what the completer gave it"
    );
}

#[test]
fn a_list_that_matched_nothing_is_open_and_says_so() {
    let mut view = SessionView::new();
    assert!(!view.completion_is_open(), "nothing to show yet");
    assert!(!view.completion_is_no_match(), "and no claim about a match");

    view.set_completion_no_match("commands");
    assert!(
        view.completion_is_open(),
        "the popup is open: the operator has to be told something"
    );
    assert!(view.completion_is_no_match(), "and it is a failed match");
    assert!(
        view.completion_candidates().is_empty(),
        "with nothing in it to pick"
    );
    assert!(view.completion_selected().is_none(), "so nothing is picked");
}

#[test]
fn a_new_list_closes_the_failed_match() {
    let mut view = SessionView::new();
    view.set_completion_no_match("commands");
    view.set_completion_candidates(vec![candidate("/quit", "leave the session")]);
    assert!(
        !view.completion_is_no_match(),
        "a list of candidates is not a failed match"
    );
    assert!(view.completion_is_open(), "and the popup is open");
}

#[test]
fn a_new_list_picks_the_first_candidate_again() {
    let mut view = with_candidates();
    view.move_completion_selection(2);
    assert_eq!(view.completion_selected_index(), 2, "the pick moved");

    view.set_completion_candidates(vec![candidate("/quit", "leave the session")]);
    assert_eq!(
        view.completion_selected_index(),
        0,
        "a different list is a different answer: the old row's position means nothing in it"
    );
}

#[test]
fn the_pick_wraps_at_both_ends() {
    let mut view = with_candidates();
    view.move_completion_selection(-1);
    assert_eq!(
        view.completion_selected_index(),
        2,
        "up from the first row is the last: a short popup is not a list to hunt through"
    );
    view.move_completion_selection(1);
    assert_eq!(
        view.completion_selected_index(),
        0,
        "and down from the last is the first"
    );
}

#[test]
fn typing_clears_the_popup_because_the_old_candidates_are_stale() {
    let mut view = with_candidates();
    view.insert_char('/');
    assert!(
        !view.completion_is_open(),
        "the candidates belonged to a token the operator has typed past"
    );
}

#[test]
fn the_arrow_keys_move_the_pick_while_the_popup_is_open() {
    let mut view = with_candidates();
    assert!(view.handle_key(InputKey::Down), "the frame changed");
    assert_eq!(view.completion_selected_index(), 1, "the pick moved down");
    assert!(view.handle_key(InputKey::Up), "the frame changed");
    assert_eq!(view.completion_selected_index(), 0, "and back up");
}

#[test]
fn the_arrow_keys_recall_history_while_the_popup_is_closed() {
    let mut view = SessionView::new();
    view.push_history("first line".to_string());
    view.push_history("second line".to_string());
    view.handle_key(InputKey::Up);
    assert_eq!(
        view.input(),
        "second line",
        "the newest entry is the first press"
    );
    view.handle_key(InputKey::Up);
    assert_eq!(
        view.input(),
        "first line",
        "and the next press is the one before it"
    );
    view.handle_key(InputKey::Down);
    assert_eq!(view.input(), "second line", "and back down again");
}

#[test]
fn a_completion_replaces_the_token_and_leaves_the_caret_after_it() {
    let mut view = SessionView::new();
    view.insert_char('/');
    view.insert_char('m');
    view.insert_char('o');
    assert_eq!(view.input(), "/mo");
    assert_eq!(view.cursor(), 3);

    assert!(
        view.replace_draft_range(0, 3, "/model"),
        "the token is replaced"
    );
    assert_eq!(view.input(), "/model");
    assert_eq!(view.cursor(), 6, "the caret is after what was inserted");
}

#[test]
fn a_replacement_in_the_middle_keeps_the_rest_of_the_draft() {
    let mut view = SessionView::new();
    for character in "look at src/ma".chars() {
        view.insert_char(character);
    }
    assert!(
        view.replace_draft_range(12, 14, "main.rs"),
        "the token in the middle is replaced"
    );
    assert_eq!(view.input(), "look at src/main.rs");
    assert_eq!(view.cursor(), 19, "the caret follows the insertion");
}

#[test]
fn a_replacement_that_does_not_name_a_span_of_the_draft_is_refused() {
    let mut view = SessionView::new();
    view.insert_char('/');
    assert!(
        !view.replace_draft_range(0, 99, "/model"),
        "an out-of-range end is refused"
    );
    assert!(
        !view.replace_draft_range(2, 1, "/model"),
        "a backwards range is refused"
    );
    assert_eq!(view.input(), "/", "and the draft is untouched");
}
