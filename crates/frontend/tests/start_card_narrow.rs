//! The start card lays out at a narrow window.
//!
//! A word longer than the value column must break across rows: the
//! wrap that failed to shrink the remainder spun forever, and a
//! narrow window is exactly when the column is narrowest. The claim
//! is termination with every character kept, not any particular
//! break point.

use frontend::view::{start_block, start_card_rows};

/// A word longer than the value column breaks instead of hanging.
///
/// The start card is drawn on a fresh session at whatever size the
/// window has: a resized window lays the card out at twenty columns
/// with a value column near ten, and the no-provider model line
/// carries `` `<provider>` `` — a word the column cannot hold. The
/// wrap that built the rows never advanced past it, so the frame
/// never came back and the surface stopped reading keys.
#[test]
fn a_word_longer_than_a_narrow_value_column_breaks_across_rows() {
    let block = start_block(
        "wisp 0.1.0",
        "no provider yet — run `wisp login <provider>` for a real AI".to_string(),
        "type to prompt".to_string(),
        "Wisp is not a sandbox",
    );
    for width in [80usize, 40, 20, 13, 5, 3, 2, 1] {
        let rows = start_card_rows(&block, width);
        assert!(
            !rows.is_empty(),
            "a card lays out at {width} columns without hanging"
        );
        let kept: String = rows.iter().map(|row| row.value.clone()).collect();
        assert!(
            kept.contains("<provider>"),
            "no character of a broken word is lost at {width} columns"
        );
    }
}

/// A fact row never exceeds the width it was laid out for.
///
/// The label column came from the longest label alone, unclamped, so
/// below about twelve columns the column by itself was wider than the
/// card: every fact row came out wider than the frame, and the
/// renderer clipped the right border and the value tail instead of
/// drawing a box. The card is drawn at whatever size the window has,
/// so a narrow resize is a real state.
#[test]
fn a_fact_row_never_exceeds_the_layout_width() {
    let block = start_block(
        "wisp 0.1.0",
        "ask how to use or extend Wisp".to_string(),
        "type to prompt".to_string(),
        "Wisp is not a sandbox",
    );
    for width in [80usize, 40, 20, 13, 10, 8, 5] {
        let rows = start_card_rows(&block, width);
        for row in &rows {
            let measured = frontend::view::display_width(&row.label)
                + frontend::view::display_width(&row.value);
            assert!(
                measured <= width,
                "a row fits the {width}-column card, got {measured}: {row:?}"
            );
        }
    }
}
