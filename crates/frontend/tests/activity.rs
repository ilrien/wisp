//! The run's live state, and what each call acted on.
//!
//! Two facts the frame shows that the view model has to carry: what
//! the run is doing right now, and what each tool call acted on. Both
//! are asserted here rather than in a renderer fixture, because a
//! renderer fixture can only show what a surface chose to draw — the
//! claim that the *model* carries the fact is the one a surface
//! cannot make.

use frontend::view::{ActivityPhase, SessionView, ToolStatus};

#[test]
fn the_activity_names_the_phase_and_its_subject() {
    let mut view = SessionView::new();
    view.set_activity(
        ActivityPhase::Running,
        Some("bash/run  cargo test --workspace".to_string()),
    );
    let activity = view.activity().expect("a live run");
    assert_eq!(activity.phase, ActivityPhase::Running);
    assert_eq!(
        activity.subject.as_deref(),
        Some("bash/run  cargo test --workspace")
    );
    assert_eq!(activity.phase.word(), "running");
}

/// The view carries the live row's clock, and the clock advances with
/// the frame.
///
/// The clock is what the live row's marker is read from, and it is
/// the only thing that separates a frame that is working from a frame
/// that is stuck: a provider that takes ten seconds to answer used to
/// look exactly like a wedged one, because the frame was drawn only
/// when the run had something to say.
#[test]
fn the_live_state_carries_a_clock_that_advances_with_the_frame() {
    let mut view = SessionView::new();
    view.set_activity(
        ActivityPhase::Streaming,
        Some("openai/mock-model".to_string()),
    );
    assert_eq!(
        view.activity().expect("a live run").clock,
        0,
        "a run starts at the beginning of its own clock"
    );
    view.tick_activity();
    view.tick_activity();
    assert_eq!(
        view.activity().expect("a live run").clock,
        2,
        "every repaint advances the clock"
    );
}

/// A clock can be pinned, so a frame rendered from a fixed state is a
/// fixed picture.
///
/// Without the pin, a golden that carries the live row would be a
/// race: the marker would depend on how many repaints happened
/// before the frame was rendered.
#[test]
fn a_pinned_clock_is_kept() {
    let mut view = SessionView::new();
    view.set_activity_with_clock(ActivityPhase::Running, Some("bash/run".to_string()), 7);
    assert_eq!(view.activity().expect("a live run").clock, 7);
    // A tick moves it on from there: the pin is a starting point, not
    // a freeze.
    view.tick_activity();
    assert_eq!(view.activity().expect("a live run").clock, 8);
}

/// The view carries the phase's elapsed time, and a new phase starts
/// it again.
///
/// The elapsed time is the frame's own reading of how long the current
/// step has been running. It is carried here rather than read at draw
/// time because a duration read anywhere else would be a second
/// reading of the same fact, free to disagree with the frame.
#[test]
fn the_live_state_carries_the_phase_s_elapsed_time() {
    let mut view = SessionView::new();
    view.set_activity(
        ActivityPhase::Streaming,
        Some("openai/mock-model".to_string()),
    );
    assert_eq!(
        view.activity().expect("a live run").elapsed,
        std::time::Duration::ZERO,
        "a phase starts at zero: it has been running for no time yet"
    );
    view.set_activity_elapsed(std::time::Duration::from_millis(4200));
    assert_eq!(
        view.activity().expect("a live run").elapsed,
        std::time::Duration::from_millis(4200),
        "the driver pushes the reading in"
    );
    // The next phase is a different question: how long *this* step has
    // been running, not how long the run has.
    view.set_activity(ActivityPhase::Running, Some("bash/run".to_string()));
    assert_eq!(
        view.activity().expect("a live run").elapsed,
        std::time::Duration::ZERO,
        "a new phase starts its own elapsed time"
    );
}

/// An idle surface has no live state, and no clock to advance.
#[test]
fn an_idle_surface_has_no_live_state() {
    let mut view = SessionView::new();
    assert!(
        view.activity().is_none(),
        "a surface with nothing running shows no live state"
    );
    // A tick on an idle surface changes nothing: there is no row to
    // move.
    view.tick_activity();
    assert!(view.activity().is_none());
}

#[test]
fn a_pending_prompt_is_the_state_and_hides_the_row() {
    let mut view = SessionView::new();
    view.set_activity(
        ActivityPhase::Running,
        Some("bash/run  cargo test --workspace".to_string()),
    );
    view.show_permission("bash/run", "cargo test --workspace", true, true);
    // The prompt says what is running and asks the question; a second
    // row saying the same thing is the same fact twice.
    assert!(
        view.activity().is_none(),
        "the prompt is the state while it is up"
    );
    // The state itself survives the prompt: the step that is running
    // after the answer is the truth about the run, and the elapsed
    // reading of it does not restart because a question was asked.
    assert!(
        view.live_activity().is_some(),
        "the run's state is not lost behind a prompt"
    );
}

#[test]
fn a_tool_row_carries_what_the_call_acted_on_and_why_it_failed() {
    let mut view = SessionView::new();
    view.set_tool_detail(
        "fs/read",
        ToolStatus::Failed,
        "crates/corelib/src/lib.rs",
        "path escapes the plugin root",
    );
    let row = view.tools().first().expect("a tool row");
    assert_eq!(row.name, "fs/read");
    assert_eq!(row.status, ToolStatus::Failed);
    assert_eq!(row.subject, "crates/corelib/src/lib.rs");
    assert_eq!(row.reason, "path escapes the plugin root");
}

#[test]
fn a_status_update_keeps_the_subject_and_the_reason_it_was_given() {
    let mut view = SessionView::new();
    view.set_tool_detail(
        "fs/read",
        ToolStatus::Running,
        "crates/corelib/src/lib.rs",
        "",
    );
    // Another call of the same tool settles: the strip's status moves,
    // and the subject the call acted on stays with the row.
    view.set_tool("fs/read", ToolStatus::Done);
    let row = view.tools().first().expect("a tool row");
    assert_eq!(row.status, ToolStatus::Done);
    assert_eq!(row.subject, "crates/corelib/src/lib.rs");
}

#[test]
fn a_call_that_is_not_failing_carries_no_reason() {
    let mut view = SessionView::new();
    view.set_tool_detail("fs/read", ToolStatus::Failed, "a.txt", "the old reason");
    // The same tool runs again and succeeds: the old reason must not
    // sit next to the new outcome.
    view.set_tool_detail("fs/read", ToolStatus::Done, "b.txt", "");
    let row = view.tools().first().expect("a tool row");
    assert_eq!(row.status, ToolStatus::Done);
    assert!(row.reason.is_empty(), "a success has no reason: {row:?}");
    assert_eq!(row.subject, "b.txt");
}

#[test]
fn a_settled_call_carries_how_long_it_took() {
    let mut view = SessionView::new();
    view.set_tool_detail("bash/run", ToolStatus::Running, "sleep 8", "");
    view.settle_tool(
        "bash/run",
        ToolStatus::Done,
        std::time::Duration::from_millis(4200),
    );
    let row = view.tools().first().expect("a tool row");
    assert_eq!(
        row.took,
        Some(std::time::Duration::from_millis(4200)),
        "the row carries how long the call took: {row:?}"
    );
}

#[test]
fn a_call_that_has_not_settled_carries_no_duration() {
    let mut view = SessionView::new();
    view.set_tool_detail("bash/run", ToolStatus::Running, "sleep 8", "");
    let row = view.tools().first().expect("a tool row");
    assert!(
        row.took.is_none(),
        "a duration is a fact at settle time: {row:?}"
    );
}

#[test]
fn a_call_that_runs_again_carries_no_stale_duration() {
    let mut view = SessionView::new();
    view.settle_tool(
        "bash/run",
        ToolStatus::Done,
        std::time::Duration::from_millis(4200),
    );
    // The same tool runs again: the row is describing a call that has
    // not settled, so the old duration must not sit next to it.
    view.set_tool_detail("bash/run", ToolStatus::Running, "sleep 8", "");
    let row = view.tools().first().expect("a tool row");
    assert!(
        row.took.is_none(),
        "a running call has no settled duration: {row:?}"
    );
}
