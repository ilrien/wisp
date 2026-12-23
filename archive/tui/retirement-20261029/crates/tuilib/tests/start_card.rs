//! The start card is the oldest content of the frame.
//!
//! A greeting that stands over the conversation is a permanent header,
//! and a header the operator cannot scroll past is a header that costs
//! rows forever. The card is drawn whole while there is room for it and
//! goes away with the conversation, so a long session does not carry
//! it — and a card cut in half by the window is a broken box, so it is
//! never drawn in pieces.

use frontend::view::{start_block, SessionView};
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::Terminal;

use tuilib::render::draw_in;
use tuilib::styles::Roles;

const WIDTH: u16 = 80;
const HEIGHT: u16 = 24;

fn card() -> SessionView {
    let mut view = SessionView::new();
    view.set_start(start_block(
        "wisp 0.1.0",
        "no provider yet — run `wisp login <provider>` for a real AI".to_string(),
        "type to prompt · / commands · Tab completes".to_string(),
        "Wisp is not a sandbox — run untrusted repos in a container",
    ));
    view
}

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

fn rows(buffer: &Buffer) -> Vec<String> {
    (0..HEIGHT)
        .map(|y| {
            (0..WIDTH)
                .map(|x| buffer[(x, y)].symbol().to_string())
                .collect::<String>()
        })
        .collect()
}

#[test]
fn the_card_is_the_first_thing_a_fresh_session_shows() {
    let buffer = draw(&card());
    let rows = rows(&buffer);
    assert!(
        rows[0].starts_with("┌ wisp 0.1.0"),
        "the card opens the frame: {:?}",
        rows[0]
    );
    assert!(
        rows.iter()
            .any(|row| row.contains("model  no provider yet")),
        "the card files its facts: {rows:?}"
    );
    assert!(
        !rows.iter().any(|row| row.contains("sys:")),
        "the greeting carries no role tag: {rows:?}"
    );
}

#[test]
fn the_card_goes_away_with_the_conversation() {
    let mut view = card();
    // A conversation taller than the frame: the card is above the
    // window now, and the newest rows are what the operator reads.
    for turn in 0..12 {
        view.push_user(&format!("question {turn}: what about the decision?"));
        view.begin_assistant();
        view.append_chunk(&format!(
            "answer {turn}: here is the reply the model produced"
        ));
    }
    let buffer = draw(&view);
    let rows = rows(&buffer);
    assert!(
        !rows.iter().any(|row| row.contains("wisp 0.1.0")),
        "the card is not carried by a long session: {rows:?}"
    );
    assert!(
        rows.iter().any(|row| row.contains("answer 11")),
        "the newest rows are what the frame shows: {rows:?}"
    );
}

#[test]
fn the_card_is_never_drawn_in_pieces() {
    let mut view = card();
    // A conversation that leaves room for all but the first row of
    // the card: the frame cannot show the whole card, so it shows
    // none of it rather than half a box.
    for turn in 0..8 {
        view.push_user(&format!("question {turn}"));
        view.begin_assistant();
        view.append_chunk(&format!("answer {turn}"));
    }
    let rows = rows(&draw(&view));
    assert!(
        !rows.iter().any(|row| row.contains("wisp 0.1.0")),
        "a card that does not fit is not drawn in pieces: {rows:?}"
    );
    assert!(
        !rows.iter().any(|row| row.contains("no provider yet")),
        "no half card: {rows:?}"
    );
}
