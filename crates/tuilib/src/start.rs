//! The start header: the greeting a session opens with.
//!
//! The header is a compact, borderless block — the brand, the model
//! row, and the standing safety note — in the shape the field's other
//! harnesses open with: a few tidy lines above the conversation, not a
//! bordered box and not a wall of tagged facts. The facts come from the
//! shared frontend `StartBlock` so the header and the line surface's
//! board agree on what the session is holding; the header simply files
//! fewer of them (the keys live in `/hotkeys` and the composer hint).
//!
//! The height the layout counts and the rows the renderer draws come
//! from one function, so they cannot disagree.
//!
//! The header is not a transcript line: the operator did not say it and
//! the journal does not carry it. It is the oldest content of the
//! frame, so it scrolls away with the conversation instead of standing
//! over it.

use frontend::view::{
    StartBlock, Welcome, START_MODEL_LABEL, START_NOTICE_LABEL, START_RESUME_LABEL,
};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

/// The theme's teal accent, the same `#2dd4bf` the default role table
/// and `dist/themes/default.toml` use, so the header's brand reads as
/// the session's accent rather than a plain white label.
const ACCENT: Color = Color::Rgb(0x2d, 0xd4, 0xbf);
/// A low-contrast background mark gives the idle canvas a visual anchor
/// without competing with the prompt or the welcome copy.
const BACKGROUND: Color = Color::Rgb(34, 37, 52);

/// Each pair frames one logo row. Keep the orbit out of the model and notice rows.
const ORBIT: [(&str, &str); 6] = [
    ("        ···", "···        "),
    ("    ··     ", "     ··    "),
    ("  ·        ", "        ·  "),
    ("  ·        ", "        ·  "),
    ("    ··     ", "     ··    "),
    ("        ···", "···        "),
];

/// The header's rows at a width: the brand, the model row, and the
/// standing note. Borderless, so it reads as a heading rather than a
/// box, and every row is wrapped to the frame by display columns.
pub(crate) fn card_rows(block: &StartBlock, width: u16) -> Vec<Line<'static>> {
    let inner = usize::from(width).max(1);
    let mut rows = vec![Line::from(Span::styled(
        block.brand.clone(),
        Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
    ))];
    for fact in &block.facts {
        if fact.label == START_MODEL_LABEL {
            // A dim label in its own column, the value beside it; a
            // value that wraps continues under itself, indented past
            // the label so it reads as one fact.
            let label = format!("{START_MODEL_LABEL}  ");
            let indent = " ".repeat(crate::layout::display_width(&label));
            let budget = inner
                .saturating_sub(crate::layout::display_width(&label))
                .max(1);
            for (index, value) in wrap_columns(&fact.value, budget).into_iter().enumerate() {
                let mut spans = Vec::new();
                if index == 0 {
                    spans.push(Span::styled(
                        label.clone(),
                        Style::default().add_modifier(Modifier::DIM),
                    ));
                } else {
                    spans.push(Span::raw(indent.clone()));
                }
                spans.push(Span::styled(value, Style::default()));
                rows.push(Line::from(spans));
            }
        } else if fact.label == START_NOTICE_LABEL {
            // The standing boundary statement, dim and whole: a surface
            // describing Wisp's own authority carries it, even compact.
            for value in wrap_columns(&fact.value, inner) {
                rows.push(Line::from(Span::styled(
                    value,
                    Style::default().add_modifier(Modifier::DIM),
                )));
            }
        }
    }
    rows
}

/// The header's height at a width: its rows.
///
/// The count and the drawing come from one function, so the layout
/// cannot reserve fewer rows than the renderer draws.
pub(crate) fn card_height(block: &StartBlock, width: u16) -> u16 {
    u16::try_from(card_rows(block, width).len()).unwrap_or(u16::MAX)
}

/// The block-font "wisp" mark, in the theme's accent. Box-drawing glyphs
/// are single-width, so centering by display columns is exact.
const LOGO: [&str; 6] = [
    "███████╗██╗   ██╗███████╗",
    "██╔════╝██║   ██║██╔════╝",
    "█████╗  ██║   ██║█████╗  ",
    "██╔══╝  ╚██╗ ██╔╝██╔══╝  ",
    "███████╗ ╚████╔╝ ███████╗",
    "╚══════╝  ╚═══╝  ╚══════╝",
];

/// Two RGB pixels per terminal cell. The black matte becomes the
/// terminal's own background, including along the silhouette.
fn portrait(pixels: &'static [u8], cols: usize, width: usize) -> Vec<Line<'static>> {
    let color = |rgb: &[u8]| {
        if rgb.iter().all(|c| *c < 12) {
            Color::Reset
        } else {
            Color::Rgb(rgb[0], rgb[1], rgb[2])
        }
    };
    pixels
        .chunks_exact(cols * 6)
        .map(|pair| {
            let (top, bottom) = pair.split_at(cols * 3);
            let mut spans = Vec::with_capacity(cols + 1);
            spans.push(Span::raw(" ".repeat((width - cols) / 2)));
            for (a, b) in top.chunks_exact(3).zip(bottom.chunks_exact(3)) {
                let (glyph, style) = match (color(a), color(b)) {
                    (Color::Reset, Color::Reset) => (" ", Style::default()),
                    (Color::Reset, lower) => ("▄", Style::default().fg(lower)),
                    (upper, lower) => ("▀", Style::default().fg(upper).bg(lower)),
                };
                spans.push(Span::styled(glyph, style));
            }
            Line::from(spans)
        })
        .collect()
}

/// The centered start hero: the accent logo, the brand and model, a
/// usage hint, and the standing note — vertically and horizontally
/// centered in the transcript, the way the field's CLIs open. It is
/// drawn only while the session is at rest; the first input or scroll
/// dismisses it. Every row is centered by display columns and the whole
/// block is bounded by the frame, so a narrow or short window degrades
/// to fewer centered lines rather than overflowing.
pub(crate) fn hero_rows(
    block: &StartBlock,
    width: u16,
    height: u16,
    welcome: Welcome,
) -> Vec<Line<'static>> {
    let width = usize::from(width);
    let height = usize::from(height);
    let inner = width.saturating_sub(4).max(1);
    let accent = Style::default().fg(ACCENT);
    let dim = Style::default().add_modifier(Modifier::DIM);
    let model = block
        .facts
        .iter()
        .find(|f| f.label == START_MODEL_LABEL)
        .map(|f| f.value.as_str())
        .unwrap_or_default();
    let heading = format!("{} · {model}", block.brand);
    let heading_rows = if crate::layout::display_width(&heading) <= inner {
        vec![heading]
    } else {
        [block.brand.as_str(), model]
            .into_iter()
            .flat_map(|text| wrap_columns(text, inner))
            .collect()
    };
    let mut content: Vec<_> = heading_rows.into_iter().map(|row| (row, accent)).collect();
    if let Some(resume) = block.facts.iter().find(|f| f.label == START_RESUME_LABEL) {
        content.extend(
            wrap_columns(&resume.value, inner)
                .into_iter()
                .map(|row| (row, Style::default())),
        );
    }
    let note = block.facts.iter().find(|f| f.label == START_NOTICE_LABEL);
    if let Some(note) = note {
        content.extend(
            wrap_columns(&note.value, inner)
                .into_iter()
                .map(|row| (row, dim)),
        );
    }
    let logo_width = LOGO
        .iter()
        .map(|l| crate::layout::display_width(l))
        .max()
        .unwrap_or(0);
    // Reserve space for every fact and a blank line before choosing artwork.
    let available = height.saturating_sub(content.len() + 1);
    let art = match welcome {
        Welcome::Dusk if width >= 116 && available >= 29 => {
            portrait(include_bytes!("dusk-116.rgb"), 116, width)
        }
        Welcome::Dusk if width >= 60 && available >= 15 => {
            portrait(include_bytes!("dusk-60.rgb"), 60, width)
        }
        _ => Vec::new(),
    };
    let show_logo =
        art.is_empty() && width >= 60 && inner >= logo_width && height > content.len() + LOGO.len();
    if show_logo {
        let logo = LOGO.map(|row| (row.to_string(), accent.add_modifier(Modifier::BOLD)));
        content.splice(
            0..0,
            logo.into_iter().chain([(String::new(), Style::default())]),
        );
    }
    // Trim to the frame, then center vertically and horizontally.
    content.truncate(height);
    let lead = height.saturating_sub(content.len() + art.len() + usize::from(!art.is_empty())) / 2;
    let mut rows: Vec<Line<'static>> = vec![Line::default(); lead];
    if !art.is_empty() {
        rows.extend(art);
        rows.push(Line::default());
    }
    for (index, (text, style)) in content.into_iter().enumerate() {
        let used = crate::layout::display_width(&text);
        let pad = width.saturating_sub(used) / 2;
        let mut spans = Vec::new();
        if show_logo && index < ORBIT.len() {
            let (left, right) = ORBIT[index];
            let orbit = Style::default().fg(BACKGROUND);
            spans.push(Span::raw(
                " ".repeat(pad.saturating_sub(crate::layout::display_width(left))),
            ));
            spans.push(Span::styled(left, orbit));
            spans.push(Span::styled(text, style));
            spans.push(Span::styled(right, orbit));
        } else {
            spans.push(Span::raw(" ".repeat(pad)));
            spans.push(Span::styled(text, style));
        }
        rows.push(Line::from(spans));
    }
    rows
}

/// Word-wrap `text` to `width` display columns, breaking long words by
/// columns so a wide glyph never overflows the frame.
fn wrap_columns(text: &str, width: usize) -> Vec<String> {
    let mut rows = Vec::new();
    let mut current = String::new();
    let mut used = 0usize;
    for word in text.split_whitespace() {
        let word_width = crate::layout::display_width(word);
        let gap = usize::from(!current.is_empty());
        if used + gap + word_width <= width {
            if gap == 1 {
                current.push(' ');
            }
            current.push_str(word);
            used += gap + word_width;
            continue;
        }
        if !current.is_empty() {
            rows.push(std::mem::take(&mut current));
        }
        // A single word wider than the frame is split by columns.
        let mut piece = String::new();
        let mut piece_width = 0usize;
        for ch in word.chars() {
            let ch_width = crate::layout::display_width(&ch.to_string());
            if piece_width + ch_width > width && !piece.is_empty() {
                rows.push(std::mem::take(&mut piece));
                piece_width = 0;
            }
            piece.push(ch);
            piece_width += ch_width;
        }
        current = piece;
        used = piece_width;
    }
    if !current.is_empty() {
        rows.push(current);
    }
    if rows.is_empty() {
        rows.push(String::new());
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use frontend::view::StartFact;

    /// A wide glyph does not widen a header row: every row fits the
    /// frame by display columns, at wide and narrow widths alike.
    #[test]
    fn a_wide_glyph_does_not_widen_a_header_row() {
        let block = StartBlock {
            brand: "wisp 0.1.0".to_string(),
            tagline: "ask how to use".to_string(),
            facts: vec![
                StartFact {
                    label: START_MODEL_LABEL.to_string(),
                    value: "\u{4E2D}".repeat(20),
                },
                StartFact {
                    label: START_NOTICE_LABEL.to_string(),
                    value: "Wisp is not a sandbox — run untrusted repos in a container".to_string(),
                },
            ],
        };
        for width in [80u16, 40, 24] {
            let rows = card_rows(&block, width);
            for row in &rows {
                let used: usize = row
                    .spans
                    .iter()
                    .map(|span| crate::layout::display_width(&span.content))
                    .sum();
                assert!(
                    used <= usize::from(width),
                    "header row fits its {width}-column frame: {used}"
                );
            }
        }
    }

    #[test]
    fn dusk_fits_above_the_facts_or_falls_back_to_classic() {
        let block = frontend::view::start_block("wisp", "mock".into(), "hint".into(), "notice");
        for (width, height, expected) in [(190, 44, 29), (80, 19, 15), (80, 17, 0), (40, 22, 0)] {
            let rows = hero_rows(&block, width, height, Welcome::Dusk);
            assert!(rows.len() <= usize::from(height));
            assert!(rows.iter().all(|row| row.width() <= usize::from(width)));
            assert_eq!(
                rows.iter()
                    .filter(|row| row.to_string().contains('▀'))
                    .count(),
                expected
            );
            assert!(rows.iter().any(|row| row.to_string().contains("notice")));
            if expected == 0 {
                assert_eq!(rows, hero_rows(&block, width, height, Welcome::Classic));
            }
        }
    }

    #[test]
    fn orbit_only_frames_the_logo() {
        let block = frontend::view::start_block("wisp", "mock".into(), "hint".into(), "notice");
        for (width, height, expected) in [(120, 35, 6), (60, 20, 6), (40, 20, 0), (120, 5, 0)] {
            let rows = hero_rows(&block, width, height, Welcome::Classic);
            let mut marked = 0;
            for row in rows {
                assert!(row.width() <= usize::from(width));
                if row
                    .spans
                    .iter()
                    .any(|span| span.style.fg == Some(BACKGROUND))
                {
                    assert!(row.to_string().contains(LOGO[marked]));
                    marked += 1;
                }
            }
            assert_eq!(marked, expected);
        }
    }

    /// The header is compact and borderless: brand, model, note — no
    /// box glyphs and no keys paragraph.
    #[test]
    fn the_header_is_compact_and_borderless() {
        let block = frontend::view::start_block(
            "wisp 0.1.0",
            "openai/mock is live".to_string(),
            "type to prompt · / commands".to_string(),
            "Wisp is not a sandbox",
        );
        let rows = card_rows(&block, 80);
        let text: String = rows
            .iter()
            .flat_map(|row| row.spans.iter().map(|span| span.content.to_string()))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("wisp 0.1.0"), "brand leads: {text}");
        assert!(
            text.contains("openai/mock is live"),
            "model row present: {text}"
        );
        assert!(
            text.contains("Wisp is not a sandbox"),
            "the standing note is carried: {text}"
        );
        assert!(
            !text.contains('┌') && !text.contains('│') && !text.contains('└'),
            "no box: {text}"
        );
        assert!(
            !text.contains("type to prompt"),
            "the keys paragraph is not in the header: {text}"
        );
    }
}
