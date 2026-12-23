//! The start card: the greeting a fresh session opens with.
//!
//! The card is a titled box with the session's facts filed under their
//! labels. The rows are laid out by the shared frontend (so the
//! fullscreen card and the line surface's board file their facts in
//! the same column); this module draws the box around them and styles
//! it. The height the layout counts and the rows the renderer draws
//! come from one function, so they cannot disagree.
//!
//! The card is not a transcript line: the operator did not say it and
//! the journal does not carry it. It is the oldest content of the
//! frame, so it scrolls away with the conversation instead of standing
//! over it.

use frontend::view::{start_card_rows, StartBlock};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

/// One column of padding inside the box, on each side.
const PADDING: usize = 1;

/// The card's rows at a width: the top border with the brand set into
/// it, one row per fact, and the bottom border.
pub(crate) fn card_rows(block: &StartBlock, width: u16) -> Vec<Line<'static>> {
    let inner = inner_width(width);
    let mut rows = vec![title_row(&block.brand, inner)];
    for row in start_card_rows(block, inner) {
        rows.push(body_row(&row.label, &row.value, inner));
    }
    rows.push(foot_row(inner));
    rows
}

/// The card's height at a width: its rows, borders included.
///
/// The count and the drawing come from one function, so the layout
/// cannot reserve fewer rows than the renderer draws.
pub(crate) fn card_height(block: &StartBlock, width: u16) -> u16 {
    u16::try_from(card_rows(block, width).len()).unwrap_or(u16::MAX)
}

/// The columns the card's text may use: the width less the borders and
/// the padding.
fn inner_width(width: u16) -> usize {
    usize::from(width).saturating_sub(2 + 2 * PADDING).max(1)
}

/// The top border, with the brand set into it.
fn title_row(brand: &str, inner: usize) -> Line<'static> {
    // Measured in display columns: a wide glyph occupies two cells, so
    // a char count would over-fill the row and push the right border
    // past the frame.
    let mut clipped = String::new();
    let mut brand_width = 0;
    for ch in brand.chars() {
        let width = crate::layout::display_width(&ch.to_string());
        if brand_width + width > inner.saturating_sub(2) {
            break;
        }
        brand_width += width;
        clipped.push(ch);
    }
    let fill = inner.saturating_sub(brand_width + 1);
    Line::from(vec![
        Span::styled("┌ ", Style::default()),
        Span::styled(clipped, Style::default().add_modifier(Modifier::BOLD)),
        Span::styled(format!(" {}─", "─".repeat(fill)), Style::default()),
        Span::styled("┐", Style::default()),
    ])
}

/// One row of the box: the label in its own column, the value beside
/// it, and the padding that closes the row.
fn body_row(label: &str, value: &str, inner: usize) -> Line<'static> {
    // Columns, not chars, for the same reason the line surface's card
    // uses them: `start_card_rows` wraps each value to a column
    // budget, so charging a wide glyph one pad column as well makes the
    // row wider than the frame it is clipped into.
    let used = crate::layout::display_width(label) + crate::layout::display_width(value);
    let pad = inner.saturating_sub(used);
    Line::from(vec![
        Span::styled("│ ", Style::default()),
        Span::styled(
            label.to_string(),
            Style::default().add_modifier(Modifier::DIM),
        ),
        Span::styled(value.to_string(), Style::default()),
        Span::styled(" ".repeat(pad), Style::default()),
        Span::styled(" │", Style::default()),
    ])
}

/// The bottom border.
fn foot_row(inner: usize) -> Line<'static> {
    Line::from(Span::styled(
        format!("└{}┘", "─".repeat(inner + 2 * PADDING)),
        Style::default(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use frontend::view::StartFact;

    /// A wide glyph does not widen a card row.
    ///
    /// `start_card_rows` wraps each value to a COLUMN budget, so a CJK
    /// character already spends two of those columns. Padding the row
    /// by `chars().count()` charged it one pad column as well, so the
    /// row came out wider than the frame and ratatui clipped the right
    /// border and the value tail instead of drawing a box.
    #[test]
    fn a_wide_glyph_does_not_widen_a_card_row() {
        let block = StartBlock {
            brand: "wisp 0.1.0".to_string(),
            tagline: "ask how to use".to_string(),
            facts: vec![StartFact {
                label: "model".to_string(),
                value: "\u{4E2D}".repeat(20),
            }],
        };
        for width in [80u16, 40, 24] {
            let rows = card_rows(&block, width);
            let widths: Vec<usize> = rows
                .iter()
                .map(|row| {
                    row.spans
                        .iter()
                        .map(|span| crate::layout::display_width(&span.content))
                        .sum()
                })
                .collect();
            let first = widths[0];
            assert!(
                first <= usize::from(width),
                "the card fits its {width}-column frame: {first} in {widths:?}"
            );
            assert!(
                widths.iter().all(|w| *w == first),
                "every row measures the same in columns at {width}: {widths:?}"
            );
        }
    }
}
