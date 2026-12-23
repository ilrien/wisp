//! The completion list under the caret: what it shows, where it sits,
//! and which row the pick is on.
//!
//! The golden gate pins the exact frame of one state; these fixtures
//! ask the questions a frame cannot answer on its own — that the list
//! follows the pick, that a long list scrolls to keep the pick
//! visible, and that the rows the operator reads are the rows the
//! surface drew.
use frontend::view::{CompletionCandidate, SessionView};
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;
use ratatui::Terminal;
use tuilib::render::draw_in;
use tuilib::styles::Roles;

const WIDTH: u16 = 80;
const HEIGHT: u16 = 24;

fn draw(view: &SessionView) -> Buffer {
    let backend = TestBackend::new(WIDTH, HEIGHT);
    let mut terminal = Terminal::new(backend).expect("a test backend opens without a TTY");
    terminal
        .draw(|frame| {
            draw_in(frame, view, frame.area(), &Roles::defaults());
        })
        .expect("the frame draws");
    terminal.backend().buffer().clone()
}

/// The text of one row of the frame.
fn row(buffer: &Buffer, y: u16) -> String {
    (0..buffer.area.width)
        .map(|x| buffer[(x, y)].symbol().to_string())
        .collect::<String>()
}

/// The text of the whole frame.
fn text(buffer: &Buffer) -> String {
    (0..buffer.area.height)
        .map(|y| row(buffer, y))
        .collect::<Vec<String>>()
        .join("\n")
}

fn candidates(count: usize) -> Vec<CompletionCandidate> {
    (0..count)
        .map(|index| {
            CompletionCandidate::new(
                format!("/command-{index}"),
                format!("what command {index} does"),
            )
        })
        .collect()
}

fn view_with(candidates: Vec<CompletionCandidate>) -> SessionView {
    let mut view = SessionView::new();
    view.insert_char('/');
    view.set_completion_candidates(candidates);
    view
}

#[test]
fn the_list_shows_every_candidate_and_what_it_says() {
    let buffer = draw(&view_with(candidates(3)));
    let frame = text(&buffer);
    for index in 0..3 {
        assert!(
            frame.contains(&format!("/command-{index}")),
            "the candidate is on screen: {frame}"
        );
        assert!(
            frame.contains(&format!("what command {index} does")),
            "and it says what it is: {frame}"
        );
    }
    assert!(
        frame.contains("completions"),
        "the list is labelled: {frame}"
    );
}

#[test]
fn the_picked_row_is_the_highlighted_one() {
    let mut view = view_with(candidates(3));
    view.move_completion_selection(1);
    let buffer = draw(&view);
    // The picked row uses black text on the theme's accent field, which
    // tells the operator which row Tab will take.
    let selection_bg: Color = Roles::defaults()
        .palette_current
        .bg
        .expect("the default selection names a field")
        .into();
    let highlighted = (0..buffer.area.height)
        .filter(|y| {
            (0..buffer.area.width).any(|x| {
                let style = buffer[(x, *y)].style();
                style.fg == Some(Color::Black)
                    && style.bg == Some(selection_bg)
                    && buffer[(x, *y)].symbol() != " "
            })
        })
        .count();
    assert_eq!(
        highlighted,
        1,
        "exactly one row is highlighted: {text}",
        text = text(&buffer)
    );
    let rows: Vec<String> = (0..buffer.area.height).map(|y| row(&buffer, y)).collect();
    let picked = rows
        .iter()
        .position(|line| line.contains("/command-1"))
        .expect("the picked candidate is on screen");
    let selected = (0..buffer.area.width).any(|x| {
        let cell = &buffer[(x, picked as u16)];
        let style = cell.style();
        style.fg == Some(Color::Black) && style.bg == Some(selection_bg) && cell.symbol() != " "
    });
    assert!(selected, "and it is the picked row: {rows:?}");
}

#[test]
fn a_long_list_scrolls_so_the_pick_stays_visible() {
    let mut view = view_with(candidates(12));
    // The pick is on the last candidate, and the list shows eight rows:
    // the pick has to be the last visible one.
    for _ in 0..11 {
        view.move_completion_selection(1);
    }
    let buffer = draw(&view);
    let frame = text(&buffer);
    assert!(
        frame.contains("/command-11"),
        "the pick is on screen: {frame}"
    );
    assert!(
        !frame.contains("/command-0 "),
        "and the rows above it scrolled away: {frame}"
    );
}

/// The row says what the candidate takes, and where it came from.
///
/// The argument hint is the registry's — the same fact the palette row
/// shows — and the source tag names the scope of a candidate that is
/// not one of the built-ins. A list of names and nothing else is a
/// list the operator has to decode.
#[test]
fn the_row_carries_the_argument_hint_and_the_source() {
    let mut view = SessionView::new();
    view.insert_char('/');
    view.set_completion_candidates(vec![
        CompletionCandidate::sourced("/model", "switch the live model", "<provider/model>", ""),
        CompletionCandidate::sourced(
            "/owner/thing",
            "do the contributed thing",
            "<args>",
            "project",
        ),
    ]);

    let buffer = draw(&view);
    let frame = text(&buffer);
    assert!(
        frame.contains("<provider/model>"),
        "the row says what the command takes: {frame}"
    );
    assert!(
        frame.contains("[project]"),
        "and the contributed candidate says where it came from: {frame}"
    );
    assert!(
        frame.contains("do the contributed thing"),
        "and still says what it does: {frame}"
    );
}

/// The title says how far down the list the pick is.
///
/// A list of thirty-six with eight rows on screen does not otherwise
/// say how much of it is left, and the pick's position is the one
/// number the operator cannot see.
#[test]
fn the_title_says_where_the_pick_is() {
    let mut view = view_with(candidates(12));
    let buffer = draw(&view);
    assert!(
        text(&buffer).contains("1/12"),
        "the first pick of twelve says so: {}",
        text(&buffer)
    );
    view.move_completion_selection(4);
    let buffer = draw(&view);
    assert!(
        text(&buffer).contains("5/12"),
        "and the pick moved with it: {}",
        text(&buffer)
    );
}

/// A list that matched nothing says so.
///
/// The surface heard the operator and had nothing to offer. A list
/// that is simply absent leaves them to wonder whether the keystroke
/// landed at all.
#[test]
fn a_list_that_matched_nothing_says_so() {
    let mut view = SessionView::new();
    view.insert_char('/');
    view.set_completion_no_match("providers");
    let buffer = draw(&view);
    let frame = text(&buffer);
    assert!(
        frame.contains("no matching providers"),
        "the list says it matched nothing: {frame}"
    );
    assert!(
        frame.contains("completions"),
        "and it is still the list: {frame}"
    );
}

/// The list has rows of its own: the conversation the operator was
/// reading is still on screen while the list is open.
///
/// The list used to be drawn over the transcript's last rows, so the
/// lines under the cursor vanished exactly when they were worth
/// reading. It takes its rows out of the transcript's share now, and
/// the transcript shrinks to make room — the list never covers a line.
#[test]
fn the_list_covers_no_line_of_the_conversation() {
    let mut view = SessionView::new();
    view.push_user("the question the operator was reading");
    view.insert_char('/');
    view.set_completion_candidates(candidates(3));

    let area = Rect::new(0, 0, WIDTH, HEIGHT);
    let regions = tuilib::layout::regions(area, &view);
    assert!(
        regions.completion.height > 0,
        "the list has rows of its own: {regions:?}"
    );
    assert!(
        !shares_a_cell(regions.transcript, regions.completion),
        "the list is not drawn over the transcript: {regions:?}"
    );
    assert!(
        regions.completion.y >= regions.input.y + regions.input.height,
        "and it sits below the composer: {regions:?}"
    );

    let buffer = draw(&view);
    let rows: Vec<String> = (0..buffer.area.height).map(|y| row(&buffer, y)).collect();
    let line = rows
        .iter()
        .position(|line| line.contains("the question the operator was reading"))
        .expect("the conversation is still on screen");
    let list = rows
        .iter()
        .position(|line| line.contains("completions"))
        .expect("the list is on screen");
    assert!(
        line < list,
        "the conversation is above the list, not under it: {rows:?}"
    );
}

/// Whether two rectangles have a cell in common.
///
/// The crate's own predicate is test-only and private, and this is the
/// one question the fixture has to ask about the two regions.
fn shares_a_cell(one: Rect, other: Rect) -> bool {
    if one.width == 0 || one.height == 0 || other.width == 0 || other.height == 0 {
        return false;
    }
    let columns = one.x < other.x + other.width && other.x < one.x + one.width;
    let rows = one.y < other.y + other.height && other.y < one.y + one.height;
    columns && rows
}

/// A tiny terminal draws the list without panicking and without
/// oversubscribing its rows.
///
/// The list takes its rows out of the transcript's share, and the
/// transcript is the region that gives way under pressure, so a
/// terminal one row tall is the case where the list has nowhere to
/// go. A frame that drew past its own area would write over the
/// composer or the status strip, and one that divided by a
/// zero-height region would not draw at all.
#[test]
fn a_tiny_terminal_draws_the_list_without_panicking() {
    for (width, height) in [
        (1u16, 1u16),
        (1, 2),
        (2, 1),
        (2, 3),
        (3, 1),
        (80, 2),
        (80, 24),
    ] {
        let view = view_with(candidates(3));
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).expect("a test backend opens without a TTY");
        terminal
            .draw(|frame| {
                draw_in(frame, &view, frame.area(), &Roles::defaults());
            })
            .expect("the frame draws at every size");
        let buffer = terminal.backend().buffer();
        assert_eq!(
            (buffer.area.width, buffer.area.height),
            (width, height),
            "the frame is the size it was asked for"
        );
    }
}

#[test]
fn no_popup_means_no_popup() {
    let mut view = SessionView::new();
    view.insert_char('/');
    let buffer = draw(&view);
    assert!(
        !text(&buffer).contains("completions"),
        "a session with no candidates draws no list: {}",
        text(&buffer)
    );
}
