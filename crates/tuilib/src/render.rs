//! Rendering: view state in, cells out.
//!
//! Every function here is pure with respect to the terminal — the caller
//! owns the `Terminal` and hands over a `Frame`. That is what lets the
//! whole surface be asserted through ratatui's `TestBackend`, with no
//! pty, no raw mode and no escape bytes in the test output.
//!
//! Contract: `docs/design/tui-chat-v0.md`.

use crate::layout::{
    display_width, entry_row_count, entry_text_width, regions, tag_for, transcript_rows_readonly,
    wrap_row_text, wrap_row_text_ranges, wrap_row_text_with_caret, wrapped_rows, Regions,
};
use crate::styles::Roles;
use frontend::view::{
    ChatLine, CommandPalette, DiffLine, DiffView, Role, SessionView, SettingsPage,
};
use ratatui::buffer::{Buffer, Cell};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Borders, Clear, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState,
};
use ratatui::Frame;

/// Draws one frame from the regions for this view state.
///
/// There is no retained layout between frames: the caller recomputes
/// `regions` and this function recomputes nothing, so the two cannot
/// drift apart.
pub(crate) fn draw(
    frame: &mut Frame,
    view: &SessionView,
    areas: Regions,
    roles: &Roles,
) -> (Vec<PromptZone>, Vec<ImagePlacement>) {
    let (zones, mut placements) = draw_transcript(frame, view, areas.transcript, roles);
    draw_tools(frame, view, areas.tools, roles);
    draw_permission(frame, view, areas.permission, roles);
    draw_banner(frame, view, areas.banner, roles);
    draw_queued(frame, view, areas.queued, roles);
    draw_input(frame, view, areas.input, roles);
    draw_status(frame, view, areas.status, roles);
    // The completion list has rows of its own, directly below the
    // composer: it never covers the transcript. The layout gave it
    // those rows, so it draws into them and not over anything else.
    draw_completion(frame, view, areas.completion, roles);
    // Last, so it lands over everything: the palette is modal, and a box
    // drawn under the composer would be a box the operator cannot read.
    //
    // The diff view draws over the transcript like the palette does, and
    // after it: two overlays at once is a driver decision, and when both
    // are open the diff is the one that answers "what would change".
    draw_help(frame, view, areas.transcript);
    draw_diff(frame, view, areas.transcript);
    if let Some(palette) = draw_palette(frame, view, areas.transcript, roles) {
        // Terminal graphics are painted after the cell buffer.
        placements.retain(|image| {
            !palette.intersects(Rect::new(image.col, image.row, image.cols, image.rows))
        });
    }
    // The search bar rides the transcript's bottom row: a query, a
    // counter, and the current excerpt, over the conversation it
    // searches. Last, so it is readable over whatever is beneath.
    draw_search(frame, view, areas.transcript);
    (zones, placements)
}

/// One transcript entry's prompt zone: the frame-absolute rows its
/// visible text covers, so the fullscreen driver can wrap the entry in
/// One inline picture sited on the frame: what the driver
/// transmits and places. The renderer only computes the rows —
/// writing escapes is the driver's job, like the prompt zones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImagePlacement {
    /// Placement id: the view image's id, stable for the session.
    pub id: u32,
    /// First frame-absolute column the picture covers.
    pub col: u16,
    /// First frame-absolute row the picture covers (below its text
    /// row, over the block's spacer rows).
    pub row: u16,
    /// Cell columns the picture spans.
    pub cols: u16,
    /// Cell rows the picture covers.
    pub rows: u16,
    /// The stored asset the driver reads to transmit.
    pub stored: std::path::PathBuf,
}

/// the terminal's prompt zones (OSC 133). The renderer only computes
/// the rows — writing escapes is the driver's job, beside the line
/// surface's byte contract, which no escape may reach.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PromptZone {
    /// Whether the entry is the operator's or the assistant's: both
    /// are wrapped, and the census reads them apart.
    pub role: Role,
    /// First frame-absolute row of the entry's visible text.
    pub top: u16,
    /// Last frame-absolute row of the entry's visible text.
    pub bottom: u16,
}

/// The completion list: the candidates for the token the caret is in.
///
/// Drawn in rows of its own, directly below the composer — the way the
/// reference implementation's editor draws its own list, after its
/// bottom border. The list never covers the conversation: the layout
/// takes its rows out of the transcript's share, so the lines the
/// operator was reading are still on screen while the list is open.
///
/// The window scrolls with the pick: a list whose pick is off-screen is
/// a pick nobody can see they made.
///
/// Every row says what the candidate is, what it takes, and — where
/// that is not the default — where it came from. A column of names with
/// no word about them is a list the operator has to decode, and the
/// whole point of offering a candidate is that it is the right one.
/// The title says how far down the list the pick is, because a list of
/// thirty-six with eight rows on screen does not otherwise say how
/// much of it is left.
fn draw_completion(frame: &mut Frame, view: &SessionView, area: Rect, roles: &Roles) {
    if !view.completion_is_open() || area.height == 0 || area.width == 0 {
        return;
    }
    // The region is the list's height: the border takes two of its
    // rows and the candidates take the rest. A frame too small for the
    // whole list shows fewer candidates rather than drawing over the
    // composer or the conversation.
    let body = usize::from(area.height.saturating_sub(2));
    if body == 0 {
        return;
    }
    if let Some(label) = view.completion_no_match_label() {
        // The one answer with no candidates in it: the surface heard
        // the operator and had nothing to offer. Saying so is the
        // difference between a list that is empty and a surface that
        // is broken.
        frame.render_widget(Clear, area);
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                format!(" no matching {label} "),
                roles
                    .system
                    .resolve(Style::default())
                    .add_modifier(Modifier::DIM),
            )))
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(" completions "),
            ),
            area,
        );
        return;
    }
    let candidates = view.completion_candidates();
    if candidates.is_empty() {
        return;
    }
    let selected = view
        .completion_selected_index()
        .min(candidates.len().saturating_sub(1));
    let height = candidates.len().min(view.completion_rows()).min(body);
    // The window shows the pick: the list scrolls so the picked row is
    // the last one, nearest the caret.
    let first = selected.saturating_sub(height.saturating_sub(1));
    // The columns start in one place, so the list can be read down
    // instead of across. The widths are taken over the whole list
    // rather than the visible window: a column that ends wherever the
    // longest visible name happened to end would move every time the
    // window scrolls, and a list whose second column moves is a list
    // the operator has to read one row at a time. The caps keep one
    // long model name from pushing the descriptions off the edge.
    const NAME_COLUMN: usize = 24;
    const HINT_COLUMN: usize = 12;
    // Measured in display COLUMNS: a wide glyph occupies two cells, so
    // counting chars under-pads the row and shoves every later column
    // right by one cell per wide character — the opposite of the "one
    // place, readable down the list" contract above.
    let name_width = candidates
        .iter()
        .map(|candidate| crate::layout::display_width(&candidate.text))
        .max()
        .unwrap_or(0)
        .min(NAME_COLUMN);
    let hint_width = candidates
        .iter()
        .map(|candidate| crate::layout::display_width(&candidate.argument_hint))
        .max()
        .unwrap_or(0)
        .min(HINT_COLUMN);
    let mut rows: Vec<Line<'static>> = Vec::new();
    for (index, candidate) in candidates.iter().enumerate().skip(first).take(height) {
        let picked = index == selected;
        let text_style = if picked {
            roles.palette_current.resolve(Style::default())
        } else {
            roles.system.resolve(Style::default())
        };
        let dim = Style::default().add_modifier(Modifier::DIM);
        let mut spans = vec![Span::styled(candidate.text.clone(), text_style)];
        let pad = name_width.saturating_sub(crate::layout::display_width(&candidate.text));
        spans.push(Span::styled(format!("{}  ", " ".repeat(pad)), text_style));
        // The hint is the command's own column: what it takes is a
        // fact about the command, and the description is a sentence
        // about it. The hint comes from the registry, so the list and
        // the palette cannot disagree about what a command takes.
        if hint_width > 0 {
            let hint = candidate.argument_hint.as_str();
            spans.push(Span::styled(hint.to_string(), dim));
            let hint_pad = hint_width.saturating_sub(crate::layout::display_width(hint));
            spans.push(Span::styled(format!("{}  ", " ".repeat(hint_pad)), dim));
        }
        // The source tag names where the candidate came from, and only
        // where that is not the default: a command that needs no tag is
        // one of ours, and a tag on every row would be noise.
        let detail = if candidate.source.is_empty() {
            candidate.detail.clone()
        } else {
            format!("[{}] {}", candidate.source, candidate.detail)
        };
        if !detail.is_empty() {
            spans.push(Span::styled(detail, dim));
        }
        rows.push(Line::from(spans));
    }
    let box_height = u16::try_from(rows.len())
        .unwrap_or(u16::MAX)
        .saturating_add(2)
        .min(area.height);
    // The box hugs its content at the top of its region: the region
    // sits below the composer, so its first row is the one nearest the
    // caret. A frame too small for the whole list leaves the rows it
    // could not give the box empty rather than stretching the border
    // around three candidates.
    let box_area = Rect {
        x: area.x,
        y: area.y,
        width: area.width,
        height: box_height,
    };
    frame.render_widget(Clear, box_area);
    // The title says how far down the list the pick is. A list of
    // thirty-six with eight rows on screen does not otherwise say how
    // much of it is left, and the pick's position is the one number
    // the operator cannot see.
    let position = format!("{}/{}", selected + 1, candidates.len());
    let title = format!(" completions · {position} — ↑/↓ pick · Enter or Tab accept ");
    let title =
        if crate::layout::display_width(&title) <= usize::from(box_area.width.saturating_sub(2)) {
            title
        } else {
            format!(" completions {position} · ↑↓ · Enter/Tab ")
        };
    frame.render_widget(
        Paragraph::new(rows).block(Block::default().borders(Borders::ALL).title(title)),
        box_area,
    );
}

/// The diff view: every applied edit, one row per diff line, coloured by
/// kind.
///
/// Colours come from [`frontend::view::DiffLine`] rather than from the
/// first character of a formatted line. A renderer that reads the text to
/// decide what to colour is parsing a string to recover what the diff
/// already knew, and the two answers drift: the formatter's idea of a
/// removal and this one can disagree, and nothing notices until a frame is
/// looked at.
///
/// Overlays the transcript for the same reason the palette does — while it
/// is open every key belongs to it — and fills the window, because a diff
/// that silently stops at the window's height is a diff that reads as a
/// complete one. It does not appear at all below [`MIN_DIFF_WIDTH`]: a
/// one-column body is a column of characters, and a misleading fragment is
/// worse than none. The view stays open, so a wider terminal brings it
/// back.
fn draw_diff(frame: &mut Frame, view: &SessionView, area: Rect) {
    if !view.diff_is_open() || area.height == 0 || area.width == 0 {
        return;
    }
    if area.width < MIN_DIFF_WIDTH || area.height < 4 {
        // Below this a row cannot say what it is and a one-column body is
        // a column of characters. Drawing it anyway would put a misleading
        // fragment on screen; the view stays open, so widening the
        // terminal brings it back.
        return;
    }
    let diff = view.diff();
    let rows = diff.rows();
    let body_height = usize::from(DiffView::page_height(area.height));
    let scroll = usize::from(diff.scroll()).min(rows.len().saturating_sub(body_height));

    let mut block: Vec<Line<'static>> = vec![Line::from(vec![
        Span::styled(
            position_label(scroll, body_height, rows.len()),
            Style::default().add_modifier(Modifier::DIM),
        ),
        Span::styled(
            format!("  {}", help_label(body_height, rows.len())),
            Style::default().add_modifier(Modifier::DIM),
        ),
    ])];
    for (index, line) in rows.iter().enumerate().skip(scroll).take(body_height) {
        let (marker, style) = diff_row_style(line);
        let text = line.text();
        // The line number and the sign are separate spans so the body
        // starts at one fixed column: an added line and a removed line are
        // otherwise the same width, and the eye needs the sign.
        block.push(Line::from(vec![
            Span::styled(
                format!("{:>4} ", index + 1),
                Style::default().add_modifier(Modifier::DIM),
            ),
            Span::styled(format!("{marker} "), style),
            Span::styled(text.to_string(), style),
        ]));
    }
    // Same frame the palette and the composer use, so the surface has one
    // idea of what a panel looks like.
    frame.render_widget(Clear, area);
    let titled = Block::default().borders(Borders::ALL).title(Span::styled(
        format!(" {} ", diff.title()),
        Style::default()
            .fg(Color::Black)
            .bg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    ));
    frame.render_widget(Paragraph::new(block).block(titled), area);
}

/// The narrowest width at which a diff row still says anything.
const MIN_DIFF_WIDTH: u16 = 32;

/// The sign and the style for one diff line.
fn diff_row_style(line: &DiffLine) -> (&'static str, Style) {
    match line {
        DiffLine::Header(_) => (" ", Style::default().add_modifier(Modifier::BOLD)),
        DiffLine::Context(_) => (" ", Style::default()),
        DiffLine::Removed(_) => ("-", Style::default().fg(Color::Red)),
        DiffLine::Added(_) => ("+", Style::default().fg(Color::Green)),
        DiffLine::Truncated => ("!", Style::default().fg(Color::Yellow)),
        DiffLine::NoChanges => (" ", Style::default().add_modifier(Modifier::DIM)),
    }
}

/// Where the window is, as a reader would say it.
fn position_label(scroll: usize, height: usize, total: usize) -> String {
    if total == 0 {
        return "no changes".to_string();
    }
    let last = scroll.saturating_add(height).min(total);
    format!("{}-{}/{}", scroll + 1, last, total)
}

/// What the keys do here, or the fact that there is nothing more to see.
fn help_label(height: usize, total: usize) -> String {
    if height == 0 || total <= height {
        return "esc closes".to_string();
    }
    "up/down scrolls · esc closes".to_string()
}

/// The transcript search bar: one row at the foot of the transcript,
/// showing the query, the caret's position among the hits, and the
/// current excerpt. Opened by Ctrl+Shift+F; the host runs the engine,
/// the view carries the hits, and this draws them.
fn draw_search(frame: &mut Frame, view: &SessionView, area: Rect) {
    if !view.search_is_open() || area.height == 0 || area.width == 0 {
        return;
    }
    let search = view.search();
    let status = if let Some(error) = search.error() {
        error.to_string()
    } else if search.hits().is_empty() {
        if search.query().is_empty() {
            "type a query, Enter to search".to_string()
        } else if search.searched() > 0 {
            format!("0 hits in {} line(s)", search.searched())
        } else {
            "Enter to search".to_string()
        }
    } else {
        format!(
            "{}/{}{}",
            search.index() + 1,
            search.hits().len(),
            if search.skipped() > 0 {
                format!(" ({} skipped)", search.skipped())
            } else {
                String::new()
            }
        )
    };
    let excerpt = search
        .current()
        .map(|hit| hit.excerpt.as_str())
        .unwrap_or("");
    let mut text = format!(" search: {}  [{}]", search.query(), status);
    if !excerpt.is_empty() {
        text.push_str("  ");
        text.push_str(excerpt);
    }
    text.push_str("  (Enter search · Up/Down step · Esc close)");
    // One row, clipped to the width: the bar is a glance, not a panel.
    let width = usize::from(area.width);
    let clipped: String = text.chars().take(width).collect();
    let bar = Rect {
        x: area.x,
        y: area.y + area.height - 1,
        width: area.width,
        height: 1,
    };
    let line = Line::from(Span::styled(
        clipped,
        Style::default()
            .fg(Color::Black)
            .bg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    ));
    frame.render_widget(Paragraph::new(line), bar);
}

/// The command reference: every command, grouped by category, coloured by
/// what each field means.
///
/// The panel reads [`frontend::view::HelpEntry`] fields directly — name,
/// argument, summary, markers — rather than a formatted line. The registry
/// knows all four separately, and a panel that recovered them by parsing
/// the text `wisp help` prints would be a second reader of a format that
/// has one author.
///
/// Category headings are drawn wherever the category changes rather than
/// stored as rows: the registry hands the entries over already grouped and
/// sorted, so the heading is a property of the *order* and re-deriving it
/// per frame costs nothing and cannot disagree with the list it heads.
fn draw_help(frame: &mut Frame, view: &SessionView, area: Rect) {
    if !view.help_is_open() || area.height == 0 || area.width == 0 {
        return;
    }
    if area.width < MIN_HELP_WIDTH || area.height < 4 {
        // Same rule as the diff: a panel too narrow to say what it is is
        // worse than no panel, and the view stays open so a wider terminal
        // brings it back.
        return;
    }
    let help = view.help();
    let entries = help.entries();
    if entries.is_empty() {
        return;
    }
    // The shared rule, not the arithmetic: the driver's scroll bound and
    // this panel's geometry have to be the same number, and the driver
    // gets it from `overlay_body_height` too.
    let body_height = usize::from(crate::layout::overlay_body_height(area.height));

    // Every row of the panel, then the window into them.
    //
    // The scroll offset is a **row** offset — `HelpView::row_count`
    // counts rows, headings and separators included — so the window has
    // to be taken out of a row list rather than out of the entries.
    // Skipping entries instead would make the two measures disagree by
    // exactly the headings and blank lines, which is the same row-count
    // drift that made the transcript's scroll bound lie.
    //
    // The whole list is built each frame. It is a fixed set of commands,
    // not a transcript, so there is nothing here that grows with the
    // session.
    let mut all: Vec<Line<'static>> = Vec::with_capacity(entries.len() + 8);
    let mut category: Option<&str> = None;
    for (shown, entry) in entries.iter().enumerate() {
        if category != Some(entry.category.as_str()) {
            category = Some(entry.category.as_str());
            if shown > 0 {
                // A blank line between groups, so a long list is
                // navigable by eye rather than by counting.
                all.push(Line::default());
            }
            all.push(Line::from(Span::styled(
                format!("{} commands", entry.category),
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            )));
        }
        // The name carries the destructive cue as well as the markers do.
        // An operator scanning a reference list reads the names, not the
        // bracketed metadata at the end of each line, so a warning that
        // only colours the part nobody scans is a warning that is not
        // seen.
        let mut spans = vec![Span::styled(
            format!("  /{}", entry.name),
            Style::default()
                .fg(if entry.destructive {
                    Color::Red
                } else {
                    Color::Cyan
                })
                .add_modifier(Modifier::BOLD),
        )];
        if !entry.argument.is_empty() {
            spans.push(Span::styled(
                format!(" {}", entry.argument),
                Style::default().add_modifier(Modifier::DIM),
            ));
        }
        spans.push(Span::raw(format!(" — {}", entry.summary)));
        // The markers are dropped whole rather than clipped. A row that
        // fits but whose `trust=` is cut off mid-word reads as a command
        // with no trust level, which is the one reading the marker exists
        // to prevent — and a half-written marker is worse than none,
        // because `surface=session; trust` looks complete enough to be
        // believed.
        let markers = format!(" [{}]", entry.markers());
        let room = usize::from(area.width.saturating_sub(2));
        let used: usize = spans
            .iter()
            .map(|span| display_width(span.content.as_ref()))
            .sum();
        if used + display_width(markers.as_str()) <= room {
            spans.push(Span::styled(
                markers,
                if entry.destructive {
                    Style::default().fg(Color::Red)
                } else {
                    Style::default().add_modifier(Modifier::DIM)
                },
            ));
        }
        all.push(Line::from(spans));
    }
    let total = all.len();
    debug_assert_eq!(
        total,
        help.row_count(),
        "the panel draws exactly the rows the view counts, or the scroll offset means one thing and the label another"
    );
    // Clamped here as well as in the view, and deliberately: the caller
    // knows the region's height, but the body is that height less the two
    // border rows, so a bound computed against the region cannot reach
    // the last page. The panel is the only thing that knows its own
    // geometry, so it is the authority, and an offset that arrived too
    // large is corrected rather than honoured.
    let scroll = usize::from(help.scroll()).min(total.saturating_sub(body_height));
    let mut rows: Vec<Line<'static>> = all.into_iter().skip(scroll).take(body_height).collect();
    // A short list leaves the body short, and a box with a hole in it
    // reads as a truncated reference.
    while rows.len() < body_height {
        rows.push(Line::default());
    }
    let title = vec![
        Span::styled(
            " help ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" {}", position_label(scroll, body_height, total)),
            Style::default().add_modifier(Modifier::DIM),
        ),
        Span::styled(
            format!("  {}", help_label(body_height, total)),
            Style::default().add_modifier(Modifier::DIM),
        ),
    ];
    frame.render_widget(Clear, area);
    let titled = Block::default()
        .borders(Borders::ALL)
        .title(Line::from(title));
    frame.render_widget(Paragraph::new(rows).block(titled), area);
}

/// The narrowest width at which a help row still says something.
const MIN_HELP_WIDTH: u16 = 40;

/// The command palette: a modal overlay centred on the transcript.
///
/// Rendering only, and that is the whole point of the shape. Which
/// commands match, which one is selected, what a key does — each of
/// those belongs to `CommandPalette`, the shared state machine this
/// same `SessionView` drives (the retired browser surface drove it
/// before `docs/design/web-retirement.md`). This function reads
/// `filtered()` and `selected_index()` and writes cells. A terminal copy
/// of the matching rules would be a second implementation free to drift,
/// which is the one thing the shared view model exists to prevent — so
/// there is no filter here, no wrap-around, no `/`-to-dispatch rule.
///
/// It overlays the transcript rather than claiming a sixth region. While
/// the palette is open every keystroke belongs to it, so the transcript
/// behind it is not what anyone is reading; a region would move every
/// row below it for a box that only exists when the transcript is not
/// the thing on screen.
///
/// Short terminals clip the *list*, never the box: an operator gets a
/// framed palette with fewer matches in it, not an unframed fragment.
fn palette_kind(palette: &CommandPalette) -> (&'static str, &'static str, &'static str) {
    if let Some(page) = palette.settings() {
        return match page {
            SettingsPage::Overview => ("Settings", "Search settings", "Enter open"),
            SettingsPage::Welcome => (
                "Settings / Welcome",
                "Search artwork",
                "Enter save & preview",
            ),
            SettingsPage::Theme => ("Settings / Theme", "Search themes", "Enter apply"),
            SettingsPage::Policy => ("Settings / Policy", "Tool approvals", "Enter review"),
            SettingsPage::Trust => ("Settings / Trust", "Project trust", "Enter review"),
        };
    }
    if palette.is_provider_picker() {
        ("providers", "search providers", "Enter connect")
    } else if palette.is_theme_picker() {
        ("themes", "search themes", "Enter apply")
    } else if palette.is_session_picker() {
        ("sessions", "search sessions", "Enter resume")
    } else if palette.is_model_picker() {
        ("models", "search models", "Enter switch")
    } else {
        ("commands", "filter commands", "Enter run")
    }
}

fn draw_palette(frame: &mut Frame, view: &SessionView, area: Rect, roles: &Roles) -> Option<Rect> {
    if !view.palette_is_open() || area.height == 0 || area.width == 0 {
        return None;
    }
    let palette = view.palette();
    let filtered = palette.filtered();
    let selected = palette.selected_index();
    let picker = palette.is_model_picker();
    let (kind, placeholder, enter) = palette_kind(palette);
    let settings = palette.settings();
    let commands = !picker && palette.commands().len() > 10;
    let compact = area.width < 60;
    let selected_detail = (compact && area.height >= 5)
        .then(|| filtered.get(selected))
        .flatten()
        .map(|row| {
            if kind == "models" {
                row.category.as_str()
            } else {
                row.summary.as_str()
            }
        })
        .filter(|detail| !detail.is_empty());

    let chrome = 3 + u16::from(selected_detail.is_some());
    let wanted = chrome.saturating_add(u16::try_from(filtered.len().max(1)).unwrap_or(u16::MAX));
    let height = wanted
        .min(area.height)
        .min(if commands { 15 } else { u16::MAX });
    let width = if settings.is_some() {
        area.width.min(72)
    } else if compact {
        area.width.saturating_sub(2).max(24.min(area.width))
    } else {
        ((u32::from(area.width) * 3 / 4) as u16).min(100)
    };
    let box_area = Rect {
        x: area.x + (area.width - width) / 2,
        y: area.y + (area.height.saturating_sub(height)) / 2,
        width,
        height,
    };

    let inner_rows = usize::from(height.saturating_sub(2));
    let inner_width = usize::from(width.saturating_sub(2));
    let muted = roles.palette_foreign.resolve(Style::default());
    let mut rows = Vec::new();
    if inner_rows >= 2 && inner_width > 0 {
        let query = palette.query();
        let (prompt, style) = if query.is_empty() {
            (format!("  › {placeholder}"), muted)
        } else {
            let prefix = if picker { "› " } else { "/" };
            (
                format!("  {prefix}{query}"),
                roles
                    .assistant
                    .resolve(Style::default())
                    .add_modifier(Modifier::BOLD),
            )
        };
        rows.push(Line::styled(
            truncate_to_columns(&prompt, inner_width),
            style,
        ));
    }

    let capacity = inner_rows.saturating_sub(rows.len() + usize::from(selected_detail.is_some()));
    let offset = selected.saturating_sub(capacity.saturating_sub(1));
    for (index, command) in filtered.iter().enumerate().skip(offset).take(capacity) {
        if inner_width == 0 {
            break;
        }
        let active = index == selected;
        let marker = match (active, command.destructive) {
            (true, true) => "›! ",
            (false, true) => " ! ",
            (true, false) => " › ",
            (false, false) => "   ",
        };
        let mut name = if picker {
            command.name.clone()
        } else {
            format!("/{}", command.name)
        };
        if command.destructive {
            name.push_str(" · destructive");
        }
        if settings.is_some() {
            if command.category == "current" || command.argument_hint == "current" {
                name.push_str("  ✓ current");
            } else if settings == Some(SettingsPage::Overview) {
                name = format!("{name:<10} {:<14} ›", command.argument_hint);
            }
        } else if !command.argument_hint.is_empty() {
            name.push(' ');
            name.push_str(&command.argument_hint);
        }
        if kind == "commands" && command.category == "contrib" {
            name.push_str(" · ");
            name.push_str(&command.trust);
        }

        let heading = truncate_to_columns(&format!("{marker}{name}"), inner_width);
        let room = inner_width.saturating_sub(display_width(&heading));
        let detail = if active && selected_detail.is_some() {
            None
        } else if kind == "models" {
            let label = format!("  [{}]", command.category);
            (display_width(&label) <= room).then_some(label)
        } else {
            fitted_summary(&command.summary, room)
        }
        .unwrap_or_default();

        let style = if active {
            let role = if command.destructive {
                &roles.palette_destructive
            } else {
                &roles.palette_current
            };
            role.resolve(Style::default())
        } else {
            muted
        };
        let name_style = if active {
            style
        } else {
            style.add_modifier(Modifier::BOLD)
        };
        let padding = if active {
            " ".repeat(room.saturating_sub(display_width(&detail)))
        } else {
            String::new()
        };
        rows.push(Line::from(vec![
            Span::styled(heading, name_style),
            Span::styled(detail, style),
            Span::styled(padding, style),
        ]));
    }

    if let Some(detail) = selected_detail {
        rows.push(Line::styled(
            truncate_to_columns(&format!("   {detail}"), inner_width),
            muted,
        ));
    }

    if filtered.is_empty() && rows.len() < inner_rows && inner_width > 0 {
        let message = format!("   no matching {}", kind.trim_end_matches('s'));
        rows.push(Line::styled(
            truncate_to_columns(&message, inner_width),
            muted,
        ));
    }

    let title = if filtered.is_empty() {
        format!(" {kind} ")
    } else {
        format!(" {kind} · {} of {} ", selected + 1, filtered.len())
    };
    let title = if display_width(&title) <= inner_width {
        title
    } else {
        format!(" {kind} ")
    };
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(muted)
        .title(Span::styled(
            title,
            roles
                .assistant
                .resolve(Style::default())
                .add_modifier(Modifier::BOLD),
        ));
    let escape = match settings {
        None | Some(SettingsPage::Overview) => "close",
        _ => "back",
    };
    let shortcuts = if commands {
        " ↑/↓ select · Enter choose · Tab edit · Esc close ".to_string()
    } else {
        format!(" ↑/↓ select · {enter} · Esc {escape} ")
    };
    let compact_shortcuts = format!(" {enter} · Esc ");
    for hint in [
        shortcuts.as_str(),
        &compact_shortcuts,
        " Enter · Esc ",
        " Esc ",
    ] {
        if display_width(hint) <= inner_width {
            block = block.title_bottom(Line::styled(hint, muted).right_aligned());
            break;
        }
    }

    frame.render_widget(Clear, box_area);
    frame.render_widget(Paragraph::new(rows).block(block), box_area);
    Some(box_area)
}

/// The regions for `view` in `area`, for callers that have not computed
/// them yet.
pub fn draw_in(
    frame: &mut Frame,
    view: &SessionView,
    area: Rect,
    roles: &Roles,
) -> (Vec<PromptZone>, Vec<ImagePlacement>) {
    draw(frame, view, regions(area, view), roles)
}

/// One window block: transcript rows from an entry, or an image's
/// rows anchored after one. An image block carries its placement
/// half; the final walk sites the picture only when the block drew
/// whole — a trimmed block draws text alone, never a half-sited
/// picture.
struct WindowBlock {
    rows: Vec<Line<'static>>,
    entry: Option<usize>,
    image: Option<ImageSpan>,
}

/// An image block's placement half: what the driver needs beside
/// the rows.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ImageSpan {
    id: u32,
    cols: u16,
    rows: u16,
    stored: std::path::PathBuf,
}

/// Approximate byte size for the image row: exact below a
/// kibibyte, tilde above. The row is a glance, not an audit —
/// the journal fact carries the exact count.
fn format_image_bytes(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{bytes}B")
    } else if bytes < 1024 * 1024 {
        format!("~{}KB", bytes / 1024)
    } else {
        format!("~{:.1}MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

/// Truncates to display columns with an ellipsis: the image text
/// row must paint exactly one row, and a wrapped one would paint
/// two — breaking the count the scroll math agreed with the
/// block builder on.
fn truncate_to_columns(text: &str, width: usize) -> String {
    if display_width(text) <= width {
        return text.to_string();
    }
    let mut out = String::new();
    let mut columns = 0;
    for character in text.chars() {
        let wide = display_width(&character.to_string());
        if columns + wide + 1 > width {
            break;
        }
        columns += wide;
        out.push(character);
    }
    out.push('…');
    out
}

/// One attached image's rows: the text row always, plus the spacer
/// rows the picture covers when inline is on. Emits exactly
/// [`crate::layout::image_block_rows`] rows — the counter and the
/// builder share the shape, so scroll and paint agree.
fn image_block_rows(
    image: &frontend::view::ViewImage,
    inline: bool,
    width: u16,
    roles: &Roles,
) -> Vec<Line<'static>> {
    let mut text = format!("[image {} ", image.name);
    if let (Some(w), Some(h)) = (image.width, image.height) {
        text.push_str(&format!("{w}×{h} "));
    }
    text.push_str(&format_image_bytes(image.byte_len));
    text.push(']');
    let text = truncate_to_columns(&text, usize::from(width).max(1));
    let mut rows = vec![Line::from(Span::styled(
        text,
        style_for(Role::System, roles),
    ))];
    if inline {
        let total =
            crate::layout::image_block_rows(image.width, image.height, true, width) as usize;
        rows.extend(std::iter::repeat_with(Line::default).take(total.saturating_sub(1)));
    }
    rows
}

/// The transcript: one tagged row per line, wrapped continuation rows
/// bare at column 0.
///
/// Only the newest lines are drawn — the region's height, not the
/// transcript's length — so a long session costs the same per frame as
/// a short one, unless the operator has scrolled: then the window moves
/// up by the view's offset, bounded by the rows that exist.
fn draw_transcript(
    frame: &mut Frame,
    view: &SessionView,
    area: Rect,
    roles: &Roles,
) -> (Vec<PromptZone>, Vec<ImagePlacement>) {
    if area.height == 0 || area.width == 0 {
        return (Vec::new(), Vec::new());
    }
    // At rest the session opens on the centered hero, not the replayed
    // tail: a clean, accented welcome in the shape the field's CLIs use.
    // The first input or scroll clears it (the view's re_stick / scroll
    // mutators) and the conversation draws in its place.
    if view.hero() && view.scroll_offset() == 0 {
        if let Some(block) = view.start() {
            if !view.palette_is_open() {
                let rows = crate::start::hero_rows(block, area.width, area.height, view.welcome);
                frame.render_widget(Paragraph::new(rows), area);
            }
            return (Vec::new(), Vec::new());
        }
    }
    let lines = view.lines();
    let budget = usize::from(area.height);
    // Newest first, whole entries at a time, and only then restored to
    // oldest-first order. Reversing one flat row list instead would flip
    // the rows *inside* a wrapped line as well — a line's tail would
    // appear above its own head — and would pin the transcript to the
    // oldest rows when it overflowed, hiding the answer the operator is
    // waiting for.
    let mut blocks: Vec<WindowBlock> = Vec::new();
    let mut budget_left = budget;
    // The window is anchored to the newest rows and moves up from there:
    // the transcript's last `budget` rows, less the rows the operator has
    // scrolled past. Anchoring is the whole contract — pinned to the
    // latest output, oldest-first within the window — and it is also
    // what makes scrolling mean anything: a window pinned to a long
    // line's *first* rows has nothing above it to scroll into.
    //
    // Each entry contributes the slice of its rows that falls inside the
    // window, taken from its tail, because the window's last row is the
    // transcript's last row. A whole entry that fits is taken whole.
    //
    // The view is told how far the history reaches (`fit_scroll`, the
    // same wrap engine), and this clamp is the second half of that: a
    // bound that was stale when it was set — a narrower window, a cleared
    // session — must not blank the window, so the offset is measured
    // against the rows that are there now. Counting them is
    // `transcript_rows_readonly`, which reads the width-keyed cache
    // `fit_scroll` filled and counts on the spot only when that cache is
    // stale.
    let history = usize::from(transcript_rows_readonly(view, area.width));
    let reachable = u16::try_from(history.saturating_sub(budget)).unwrap_or(u16::MAX);
    let mut skipped = view.scroll_offset().min(reachable);
    // The per-line counts, when this width's entry has absorbed every
    // change. Walking the session to find the window is arithmetic
    // against these; without them it would wrap — and clean a copy of —
    // every line it passes, which is the whole cost this removes.
    let counts = view
        .row_counts()
        .for_width(area.width)
        .filter(|&(_, _, pending)| pending == usize::MAX)
        .map(|(_, rows, _)| rows);
    for (index, entry) in lines.iter().enumerate().rev() {
        if budget_left == 0 {
            break;
        }
        // Images anchored after this entry ride newest-first right
        // ahead of it: they are newer than the anchor line and older
        // than everything above, so the window meets them in order.
        // Whole or not at all, like the start card: a half-drawn
        // picture plus a placement sited on rows that moved is worse
        // than a picture one scroll away. Skipped rows still count
        // through a hidden block, so the window never jumps past
        // where the scroll position says it is.
        for image in view.images().iter().rev().filter(|img| img.line == index) {
            let block_len = crate::layout::image_block_rows(
                image.width,
                image.height,
                view.inline_images(),
                area.width,
            );
            if block_len <= skipped {
                skipped -= block_len;
                continue;
            }
            skipped = 0;
            if usize::from(block_len) > budget_left {
                continue;
            }
            let rows = image_block_rows(image, view.inline_images(), area.width, roles);
            debug_assert_eq!(
                rows.len(),
                usize::from(block_len),
                "the block builder emits what the counter promised"
            );
            // Only PNG transmits: the wire speaks PNG bytes
            // untouched (`f=100`) and this tree ships no decoder
            // for the rest, so JPEG, GIF and WebP draw their text
            // rows with no placement behind them.
            let span =
                (view.inline_images() && rows.len() > 1 && image.media == "image/png").then(|| {
                    ImageSpan {
                        id: image.id,
                        cols: crate::layout::image_block_cols(area.width),
                        rows: u16::try_from(rows.len().saturating_sub(1)).unwrap_or(u16::MAX),
                        stored: image.stored.clone(),
                    }
                });
            blocks.push(WindowBlock {
                rows,
                entry: None,
                image: span,
            });
            budget_left -= usize::from(block_len);
        }
        // An entry that ends above the window is skipped on its **count**,
        // never on its rows. Scrolled into a long session that is almost
        // every entry, and building styled rows for each of them — an
        // owned `String` per wrapped row — is what made a frame cost the
        // whole transcript rather than the window.
        let counted = counts
            .and_then(|rows| rows.get(index).copied())
            .unwrap_or_else(|| entry_row_count(entry, usize::from(area.width)));
        if counted <= skipped {
            skipped -= counted;
            continue;
        }
        let rows = entry_rows(entry, area.width, roles);
        let dropped = skipped.min(u16::try_from(rows.len()).unwrap_or(u16::MAX));
        skipped -= dropped;
        let end = rows.len() - usize::from(dropped);
        let start = end.saturating_sub(budget_left);
        blocks.push(WindowBlock {
            rows: rows[start..end].to_vec(),
            entry: Some(index),
            image: None,
        });
        budget_left -= end - start;
    }
    // The start card is the oldest content of the frame: the greeting
    // a fresh session opened with. It is drawn whole or not at all —
    // a card cut in half by the window is a broken box — and it goes
    // away with the conversation, so a long session does not carry it.
    if let Some(block) = view.start() {
        let card = crate::start::card_rows(block, area.width);
        let card_rows = u16::try_from(card.len()).unwrap_or(u16::MAX);
        // Scrolled past, the card is above the window and is not
        // drawn. A card needs all its rows.
        if card_rows > skipped && usize::from(card_rows) <= budget_left {
            blocks.push(WindowBlock {
                rows: card,
                entry: None,
                image: None,
            });
        }
    }
    blocks.reverse();
    let mut zones = Vec::new();
    let mut placements = Vec::new();
    let mut flat: Vec<Line> = Vec::new();
    let mut row = area.y;
    for block in blocks {
        let visible = block.rows;
        if visible.is_empty() {
            continue;
        }
        if let Some(span) = block.image.as_ref() {
            placements.push(ImagePlacement {
                id: span.id,
                col: area.x,
                row: row.saturating_add(1),
                cols: span.cols,
                rows: span.rows,
                stored: span.stored.clone(),
            });
        }
        if let Some(index) = block.entry {
            let line = &lines[index];
            if matches!(line.role, Role::User | Role::Assistant) && !line.text.is_empty() {
                let len = u16::try_from(visible.len()).unwrap_or(u16::MAX);
                zones.push(PromptZone {
                    role: line.role,
                    top: row,
                    bottom: row.saturating_add(len).saturating_sub(1),
                });
            }
        }
        row = row.saturating_add(u16::try_from(visible.len()).unwrap_or(u16::MAX));
        flat.extend(visible);
    }
    frame.render_widget(Paragraph::new(flat), area);
    // The scrollbar: visible while history reaches past the window,
    // so the transcript's extent is not invisible. It is the
    // vendored scrollbar in the transcript's right column, drawn
    // after the text — a marker, not an interaction: the keys and
    // the wheel already scroll.
    if history > budget && area.width > 0 && area.height > 0 {
        let first_visible = history
            .saturating_sub(budget)
            .saturating_sub(usize::from(view.scroll_offset().min(reachable)));
        let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
            .begin_symbol(None)
            .end_symbol(None)
            .track_symbol(None)
            .thumb_symbol("▏")
            .thumb_style(roles.status_strip.resolve(Style::default()));
        let mut state = ScrollbarState::new(history)
            .position(first_visible)
            .viewport_content_length(budget);
        let track = Rect {
            x: area.right().min(frame.area().right().saturating_sub(1)),
            y: area.y,
            width: 1,
            height: area.height,
        };
        frame.render_stateful_widget(scrollbar, track, &mut state);
    }
    (zones, placements)
}

/// One transcript line as rendered rows: the first row carries the role
/// tag, continuation rows are bare text at column 0.
fn entry_rows(entry: &ChatLine, width: u16, roles: &Roles) -> Vec<Line<'static>> {
    #[cfg(test)]
    crate::test_counting::note_count();
    if crate::layout::empty_assistant_entry(entry) {
        return Vec::new();
    }
    let style = style_for(entry.role, roles);
    let width = usize::from(width);
    let tag = tag_for(entry);
    let first_width = entry_text_width(entry, width);
    // The markdown subset is for **assistant** lines and only assistant
    // lines. A user quoting a shell transcript or a system line carrying
    // a path is showing characters, not a document: interpreting those
    // would eat markers out of quoted evidence, which is the one thing a
    // reader of an error message cannot afford.
    //
    // `interpret` is called once per frame per line, and the row count in
    // `layout` calls it too. That is a deliberate trade: the same string
    // would have to be built twice to avoid it, and the count is what
    // keeps the scroll bound honest. One walk per consumer is O(chars)
    // and the frame budget absorbs it; a *disagreement* between the two
    // is not absorbable at any price.
    let mut rows: Vec<Vec<Span<'static>>> = match entry.role {
        Role::Assistant => {
            let parsed = crate::markdown::interpret(&entry.text);
            styled_rows(&parsed.text, first_width, width, &parsed.runs)
        }
        _ => wrap_rows(&entry.text, first_width, width),
    };
    let call_header_rows = if entry.role == Role::Call {
        let header = entry.text.split('\n').next().unwrap_or_default();
        wrap_row_text(header, first_width, width).len()
    } else {
        rows.len()
    };
    if let Some(tag) = tag {
        if let Some(first) = rows.first_mut() {
            let mut spans = vec![Span::styled(
                format!("{tag} "),
                Style::default().add_modifier(Modifier::DIM),
            )];
            spans.append(first);
            *first = spans;
        }
    }
    #[cfg(test)]
    crate::test_counting::note_rows(rows.len());
    // A role that paints a region paints a *block*: the panel reaches
    // the right margin, so the operator's message reads as a region and
    // not as a run of coloured words that happens to end where the text
    // ends. The roles that paint no region are left alone — a pad in
    // the terminal's own colours is a pad.
    let block = paints_a_block(style);
    rows.into_iter()
        .enumerate()
        .map(|(index, spans)| {
            let style = if index < call_header_rows {
                style
            } else {
                roles.status_strip.resolve(Style::default())
            };
            let mut line = Line::from(spans).style(style);
            if block && index < call_header_rows {
                let used: usize = line.spans.iter().map(|span| span.width()).sum();
                let pad = width.saturating_sub(used);
                if pad > 0 {
                    // The pad wears the row's own style: the line's
                    // style reaches every span it owns, so the field
                    // is the same field the text is on.
                    line.spans.push(Span::raw(" ".repeat(pad)));
                }
            }
            line
        })
        .collect()
}

/// Whether a role's style paints a *region*: a filled field the reader
/// can pick out by its shape rather than by reading a tag.
///
/// A background is a region when it is a colour. The terminal's own
/// default (`reset`) is no paint at all, and a row padded with it
/// would be padded in the colours of the page. A reversal is a region
/// even without a colour, because the terminal swaps the two — which is
/// the only shape a monochrome terminal still has.
fn paints_a_block(style: Style) -> bool {
    let filled = style.bg.is_some_and(|bg| bg != Color::Reset);
    let reversed = style.add_modifier.contains(Modifier::REVERSED);
    filled || reversed
}

/// The rows `text` occupies, with the style runs mapped onto them.
///
/// The wrap pass reports each row as a **char** range and the runs are
/// char ranges too, so one forward cursor converts both to byte offsets.
/// Deriving a row's position separately would be a second walk per row —
/// and one that could disagree with the wrap it is decorating, which is
/// how a style run ends up covering a row boundary the wrap never made.
fn styled_rows(
    text: &str,
    first_width: usize,
    width: usize,
    runs: &[crate::markdown::Run],
) -> Vec<Vec<Span<'static>>> {
    let ranges = wrap_row_text_ranges(text, first_width, width);
    let mut out = Vec::with_capacity(ranges.len());
    let mut cursor_chars = 0usize;
    let mut cursor_bytes = 0usize;
    let mut run_at = 0usize;
    for (start, end) in ranges {
        let from = byte_offset_after(text, cursor_bytes, start - cursor_chars);
        let to = byte_offset_after(text, from, end - start);
        out.push(spans_for_row(text, start, end, from, to, runs, &mut run_at));
        cursor_chars = end;
        cursor_bytes = to;
    }
    out
}

/// Byte offset `chars` characters past `from`.
///
/// Rows arrive in order and cover the text without going backwards, so
/// the whole translation is one pass over the line rather than one per
/// row.
fn byte_offset_after(text: &str, from: usize, chars: usize) -> usize {
    match text[from..].char_indices().nth(chars) {
        Some((offset, _)) => from + offset,
        None => text.len(),
    }
}

/// One row's spans, cut at the runs that fall inside it.
///
/// `run_at` only skips runs that ended *before* this row. A run that
/// spans a row boundary is picked up again on the next row, which is why
/// the walk stops at the first run starting past this row instead of
/// consuming the list.
fn spans_for_row(
    text: &str,
    start: usize,
    end: usize,
    from: usize,
    to: usize,
    runs: &[crate::markdown::Run],
    run_at: &mut usize,
) -> Vec<Span<'static>> {
    while *run_at < runs.len() && runs[*run_at].end <= start {
        *run_at += 1;
    }
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut cursor = start;
    let mut cut = from;
    let mut index = *run_at;
    while index < runs.len() && runs[index].start < end {
        let run = &runs[index];
        let rs = run.start.max(start);
        if rs > cursor {
            let stop = byte_offset_after(text, cut, rs - cursor);
            spans.push(Span::raw(text[cut..stop].to_string()));
            cut = stop;
            cursor = rs;
        }
        let re = run.end.min(end);
        let stop = byte_offset_after(text, cut, re - cursor);
        if stop > cut {
            spans.push(Span::styled(
                text[cut..stop].to_string(),
                style_for_mark(run.mark),
            ));
            cut = stop;
        }
        cursor = re;
        index += 1;
    }
    if cursor < end && cut < to {
        spans.push(Span::raw(text[cut..to].to_string()));
    }
    spans
}

/// How each mark in the subset is drawn.
///
/// `Heading` is bold because the contract's table says "bold heading
/// line"; `Code` gets its own colour because the table says "distinct
/// color", and a code run that differed from its surroundings by
/// emphasis alone would not be scannable in a terminal.
fn style_for_tool(status: &str, roles: &Roles) -> Style {
    // The current tool row shows its name and a status word — the
    // status word is colored per the role (running/done/failed),
    // matching what the assistant line itself looks like.
    let spec = match status {
        "running" => &roles.tool_running,
        "done" => &roles.tool_done,
        "failed" => &roles.tool_failed,
        _ => &roles.system,
    };
    spec.resolve(Style::default())
}

fn style_for_mark(mark: crate::markdown::Mark) -> Style {
    use crate::markdown::Mark;
    match mark {
        Mark::Plain => Style::default(),
        Mark::Heading | Mark::Bold => Style::default().add_modifier(Modifier::BOLD),
        Mark::Italic => Style::default().add_modifier(Modifier::ITALIC),
        Mark::Code => Style::default().fg(Color::Cyan),
        Mark::Link => Style::default()
            .add_modifier(Modifier::UNDERLINED)
            .fg(Color::Blue),
        Mark::Quote => Style::default().add_modifier(Modifier::DIM),
    }
}

fn style_for(role: Role, roles: &Roles) -> Style {
    let base = Style::default();
    let spec = match role {
        Role::Assistant => &roles.assistant,
        Role::User => &roles.user,
        Role::System => &roles.system,
        Role::Call => &roles.call,
    };
    spec.resolve(base)
}

/// Greedy word-aware wrap into rendered rows.
///
/// Words keep the spaces between them: a row is joined text, not a
/// sequence of adjacent spans, because ratatui draws spans one after
/// another and a dropped space is a typo the reader sees. A word wider
/// than the window is broken by character rather than clipped.
/// Full-width wrap: every row gets the whole window. Used directly by
/// the wrap tests; production rows come from [`wrap_rows`], which
/// narrows the first row for a role tag.
#[cfg(test)]
fn wrap(text: &str, width: usize) -> Vec<Vec<Span<'static>>> {
    wrap_rows(text, width, width)
}

/// Wrap where the first row is narrower than the rest, because a role
/// tag occupies its columns.
///
/// Getting this wrong is invisible in a unit test that only checks row
/// order and fatal on a terminal: the first row is laid out at the full
/// width, the tag is prepended to it, and the overflow is *clipped*
/// rather than wrapped — so the rest of that line silently disappears.
/// `first_width` is the width the text itself may use on row one.
///
/// The rows come from [`wrap_row_text`], the same engine
/// [`wrapped_rows`] counts: a second copy of this algorithm here is
/// exactly how the count and the draw drifted apart once already.
fn wrap_rows(text: &str, first_width: usize, width: usize) -> Vec<Vec<Span<'static>>> {
    wrap_row_text(text, first_width, width)
        .into_iter()
        .map(|row| vec![Span::raw(row)])
        .collect()
}

/// One row per tool call: `name  subject  status`, hidden when there
/// are none.
///
/// The subject is what the call acted on, so the row says what
/// happened rather than only which tool happened. A failure carries
/// its reason: `failed` alone sends the operator to the journal, and
/// the journal is not where they are.
///
/// When the frame is too short for every row, the *newest* rows are
/// the ones kept: the call that just ran is the one the operator is
/// waiting on, and a strip that shows the oldest calls hides it.
fn draw_tools(frame: &mut Frame, view: &SessionView, area: Rect, roles: &Roles) {
    if area.height == 0 {
        return;
    }
    let all = view.tools();
    let start = all.len().saturating_sub(usize::from(area.height));
    let width = usize::from(area.width);
    let rows: Vec<Line> = all[start..]
        .iter()
        .map(|row| {
            let token = row.status.token();
            let name = truncate_to_columns(&row.name, width.saturating_sub(token.len() + 2));
            let room = width.saturating_sub(display_width(&name) + 2);
            let status = if row.reason.is_empty() || room < token.len() + 3 {
                token.to_string()
            } else {
                truncate_to_columns(&format!("{token}: {}", row.reason), room)
            };
            let mut spans = vec![Span::raw(name)];
            let subject_room = room.saturating_sub(display_width(&status) + 2);
            if !row.subject.is_empty() && subject_room > 0 {
                spans.push(Span::raw(format!(
                    "  {}",
                    truncate_to_columns(&row.subject, subject_room)
                )));
            }
            spans.push(Span::raw("  "));
            spans.push(Span::styled(status, style_for_tool(token, roles)));
            // The settled call says how long it took: a row that says
            // what it did and whether it worked, but not how long,
            // leaves the operator guessing whether it was quick or
            // stuck.
            if let Some(took) = row.took {
                spans.push(Span::raw("  "));
                spans.push(Span::styled(
                    format!("Took {}", format_elapsed(took)),
                    style_for_tool(row.status.token(), roles),
                ));
            }
            Line::from(spans)
        })
        .collect();
    frame.render_widget(Paragraph::new(rows), area);
}

/// The live state's clock marker: the spinner Pi's loader ticks, at the
/// cadence the frame ticks.
///
/// The marker is the title's proof that the frame is working. A title
/// that only says "running" cannot tell a slow provider from a wedged
/// one — both look the same, because a frame that is drawn only when
/// the run has something to say never moves.
const CLOCK_FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// The marker the clock names.
fn clock_marker(clock: u64) -> &'static str {
    CLOCK_FRAMES[(clock as usize) % CLOCK_FRAMES.len()]
}

/// The run's live state: the phase, and what it acts on.
///
/// One row, directly above the composer. The phase leads, because it
/// is the answer to "what is happening", and the subject follows,
/// because it is the answer to "to what".
/// The run's live state, drawn in the composer's top border: the same
/// marker, phase, subject and elapsed the old live row carried, fitted
/// to the border's width.
///
/// The border is the only place the state can move without costing a
/// row: a state row takes the transcript's row every frame the run is
/// live, and the operator reads the composer anyway. The marker and
/// the phase never give up columns — they are what says a run is live
/// at all — and the subject is the detail a narrow frame loses.
///
/// The elapsed time comes last, the way the reference implementation
/// writes its timing: after the thing it times, not in the middle
/// of it. It is the frame's own reading of it (see
/// [`frontend::view::Activity::elapsed`]), so the number on the
/// screen and the number the frame holds cannot disagree — and the
/// driver owns the clock, so the renderer never reaches for one.
fn live_border_title(
    activity: &frontend::view::Activity,
    width: usize,
    roles: &Roles,
) -> Line<'static> {
    let marker = clock_marker(activity.clock);
    let phase = activity.phase.word();
    let subject = activity.subject.as_deref().unwrap_or("");
    let elapsed = format_elapsed(activity.elapsed);
    let fixed = display_width(marker) + 1 + display_width(&elapsed) + 4;
    let head_room = width.saturating_sub(fixed);
    let phase = if head_room == 0 {
        String::new()
    } else {
        fitted_activity(phase, head_room)
    };
    let subject_room = head_room
        .saturating_sub(display_width(&phase))
        .saturating_sub(2);
    let subject = if subject.is_empty() || subject_room == 0 {
        String::new()
    } else {
        fitted_activity(subject, subject_room)
    };
    let mut spans = vec![Span::styled(
        marker.to_string(),
        roles.system.resolve(Style::default()),
    )];
    if !phase.is_empty() {
        spans.push(Span::raw(" "));
        // The phase is the emphasised word: it is the state, and the
        // state is what the title is for. The subject after it is the
        // detail.
        spans.push(Span::styled(
            phase,
            Style::default().add_modifier(Modifier::BOLD),
        ));
    }
    if !subject.is_empty() {
        spans.push(Span::raw(format!("  {subject}")));
    }
    if !elapsed.is_empty() {
        spans.push(Span::raw("  "));
        // The elapsed time is a reading, not a state: it is muted like
        // the marker, so the phase stays the word the eye lands on.
        spans.push(Span::styled(
            elapsed,
            roles.system.resolve(Style::default()),
        ));
    }
    Line::from(spans)
}

/// The row for the operator's own messages waiting for the running
/// turn.
///
/// The row is the queue: a queue the operator cannot see is a queue
/// they cannot trust. It says how many are waiting, names the chord
/// that takes them back, and shows the newest one's first line — the
/// message the operator is most likely to want to change their mind
/// about.
///
/// The row is **terminal-only**. The line surface's piped bytes are a
/// contract, and a queue is a view of what is pending, not part of the
/// conversation: painting it into a pipe would put a fact the journal
/// cannot prove into the middle of a transcript.
fn draw_queued(frame: &mut Frame, view: &SessionView, area: Rect, roles: &Roles) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let queued = view.queued();
    if queued.is_empty() {
        return;
    }
    let count = queued.len();
    let label = if count == 1 { "message" } else { "messages" };
    let chord = if count == 1 {
        "alt+up takes it back"
    } else {
        "alt+up takes them back"
    };
    let newest = queued.last().map(String::as_str).unwrap_or_default();
    let first_line = newest.lines().next().unwrap_or_default();
    let width = usize::from(area.width);
    // The count and the chord are the row's fixed part: they say that
    // something is waiting and how to get it back. The excerpt gives up
    // columns rather than either of them.
    let fixed = display_width("queued")
        + 1
        + display_width(&count.to_string())
        + 1
        + display_width(label)
        + 2
        + display_width(chord);
    let room = width.saturating_sub(fixed);
    let excerpt = if room == 0 {
        String::new()
    } else {
        fitted_activity(first_line, room)
    };
    let mut spans = vec![Span::styled(
        "queued".to_string(),
        roles.system.resolve(Style::default()),
    )];
    // The count is the state, and the state is the word the eye lands
    // on: it is what the row is for.
    spans.push(Span::styled(
        format!(" {count} {label}"),
        Style::default().add_modifier(Modifier::BOLD),
    ));
    spans.push(Span::styled(
        format!("  {chord}"),
        roles.system.resolve(Style::default()),
    ));
    if !excerpt.is_empty() {
        spans.push(Span::raw(format!("  {excerpt}")));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// An elapsed time as Pi writes it: `4.2s` below a minute, then `1m
/// 30s` and `2h 3m 4s`.
///
/// The reference implementation writes its durations this way
/// (`formatToolDuration`), and the border title writes its reading the
/// same way. The reading the frame carries is whole seconds, so it
/// reads `4.0s`; the form itself is the reference's.
fn format_elapsed(elapsed: std::time::Duration) -> String {
    let seconds = elapsed.as_secs_f64();
    if seconds < 60.0 {
        return format!("{seconds:.1}s");
    }
    let total = elapsed.as_secs();
    let minutes = total / 60;
    let remainder = total % 60;
    if minutes < 60 {
        return format!("{minutes}m {remainder}s");
    }
    format!("{}h {}m {}s", minutes / 60, minutes % 60, remainder)
}

/// The live state's text, cut to `width` columns at a word boundary.
///
/// The cut keeps whole words and says that it cut: a row that ends in
/// half a command is a row the operator cannot read, and one that ends
/// without saying it was cut is a row that lies about being whole.
fn fitted_activity(text: &str, width: usize) -> String {
    if display_width(text) <= width {
        return text.to_string();
    }
    // One column of the budget is the ellipsis that says "cut here".
    let budget = width.saturating_sub(1);
    let mut kept = String::new();
    let mut used = 0usize;
    for word in text.split(' ') {
        let word_width = display_width(word);
        let extra = if kept.is_empty() {
            word_width
        } else {
            word_width + 1
        };
        if used + extra > budget {
            break;
        }
        if !kept.is_empty() {
            kept.push(' ');
        }
        kept.push_str(word);
        used += extra;
    }
    if kept.is_empty() {
        // Not even one word fits: the cut is mid-word, and saying so is
        // the only honest thing left to do.
        let mut cut: String = text.chars().take(budget).collect();
        cut.push('…');
        return cut;
    }
    // The separator the last word left behind is not part of the cut.
    kept = kept.trim_end().to_string();
    kept.push('…');
    kept
}

/// The approval hint, in its own region above the banner.
///
/// The exact wording comes from the view model rather than from here:
/// `y allow once / n deny: …` is the contract's text, and duplicating it
/// would be a chance for the two to disagree.
///
/// The question is drawn through the crate's own wrap engine, over as
/// many rows as it needs: a question cut off before its risk marker
/// says the opposite of what it means.
fn draw_permission(frame: &mut Frame, view: &SessionView, area: Rect, roles: &Roles) {
    let text = view
        .question()
        .map(|question| question.ask())
        .or_else(|| view.permission().map(|prompt| prompt.ask()));
    let Some(text) = text else {
        return;
    };
    if area.height == 0 {
        return;
    }
    let style = roles.approval_prompt.resolve(Style::default());
    let width = usize::from(area.width);
    let rows: Vec<Line> = wrap_row_text(&text, width, width)
        .into_iter()
        .take(usize::from(area.height))
        .map(|row| Line::from(Span::styled(row, style)))
        .collect();
    frame.render_widget(Paragraph::new(rows), area);
}

/// One line: `error: …` or `cancelled …`, hidden when there is none.
///
/// The generic `banner` role is the base layer of the whole region:
/// the error/cancelled roles resolve *over* it, so an override of
/// `banner` repaints the strip whatever the variant, and the variant
/// roles only tint their own kind.
fn draw_banner(frame: &mut Frame, view: &SessionView, area: Rect, roles: &Roles) {
    if area.height == 0 {
        return;
    }
    let Some(banner) = view.banner() else {
        return;
    };
    let base = roles.banner.resolve(Style::default());
    let (style, prefix, text) = match banner {
        frontend::view::Banner::Error(text) => (roles.error.resolve(base), "error: ", text),
        frontend::view::Banner::Cancelled(text) => {
            (roles.cancelled.resolve(base), "cancelled ", text)
        }
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(format!("{prefix}{text}"), style))),
        area,
    );
}

/// The status strip at the very bottom while the session publishes a
/// snapshot, hidden otherwise.
///
/// The strip has two lines. The identity line is the bottom row: the
/// live pair stays rightmost, at the bottom-right of the screen, where
/// it is today. The state line sits above it and says where the
/// session is and what it has spent — and it appears only when it has
/// a fact to say, so the strip never grows into a blank row.
///
/// Each line's fitted `line_fit` is the wording at this width — whole
/// fields drop before mid-word clips — and the role is only the paint.
/// Full wording lives on `/status` and the export, where no width
/// exists.
fn draw_status(frame: &mut Frame, view: &SessionView, area: Rect, roles: &Roles) {
    if area.height == 0 {
        return;
    }
    let Some(status) = view.status() else {
        return;
    };
    let style = roles.status_strip.resolve(Style::default());
    let width = usize::from(area.width);
    // The identity line is the strip's bottom row.
    let identity = Rect {
        y: area.y + area.height - 1,
        height: 1,
        ..area
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(status.line_fit(width), style))),
        identity,
    );
    // The state line is the row above it.
    if area.height >= 2 {
        let (text, context) = status.state.line_fit_with_context(width);
        if !text.is_empty() {
            let state = Rect {
                y: area.y,
                height: 1,
                ..area
            };
            use frontend::view::ContextLevel;

            let line = match context {
                Some((start, level)) => {
                    let gauge_style = match level {
                        ContextLevel::Normal => style,
                        ContextLevel::Warning => roles.cancelled.resolve(style),
                        ContextLevel::Critical => roles.error.resolve(style),
                    };
                    Line::from(vec![
                        Span::styled(&text[..start], style),
                        Span::styled(&text[start..], gauge_style),
                    ])
                }
                None => Line::from(Span::styled(text, style)),
            };
            frame.render_widget(Paragraph::new(line), state);
        }
    }
}

/// The bordered composer. Its height is already the caller's decision
/// (see `layout::regions`), so this only draws.
fn draw_input(frame: &mut Frame, view: &SessionView, area: Rect, roles: &Roles) {
    if area.height == 0 {
        return;
    }
    let border_style = if view.activity().is_some() {
        roles.call.resolve(Style::default())
    } else {
        roles.status_strip.resolve(Style::default())
    };
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(border_style);
    let inner_width = usize::from(area.width.saturating_sub(2)).max(1);
    // The block is already sized for the draft; drawing more rows than
    // fit would be clipped by the widget, so the draft is truncated to
    // the rows we have.
    let rows = area.height.saturating_sub(2);
    // Connection input owns the composer while preserving the draft.
    if let Some(masked) = view.masked_prompt() {
        let shown = if masked.endpoint {
            format!("Server URL: {}", masked.buffer)
        } else {
            format!(
                "{} key: {}",
                masked.provider,
                "•".repeat(masked.buffer.chars().count())
            )
        };
        let caret = shown.chars().count();
        let (rows, caret_at) =
            wrap_row_text_with_caret(&shown, inner_width, inner_width, Some(caret));
        let top = rows
            .len()
            .saturating_sub(usize::from(area.height.saturating_sub(2)));
        let lines: Vec<Line<'static>> = rows.into_iter().skip(top).map(Line::from).collect();
        frame.render_widget(Paragraph::new(lines).block(block), area);
        let inner = Rect {
            x: area.x.saturating_add(1),
            y: area.y.saturating_add(1),
            width: area.width.saturating_sub(2),
            height: area.height.saturating_sub(2),
        };
        let Some((row, column)) = caret_at else {
            return;
        };
        let row = row.saturating_sub(top);
        if let Some(cell) = buffer_cell(frame, inner, row, column) {
            let style = cell.style().add_modifier(Modifier::REVERSED);
            cell.set_style(style);
        }
        if let Some((x, y)) = cell_position(inner, row, column) {
            frame.set_cursor_position(ratatui::layout::Position::new(x, y));
        }
        return;
    }
    if view.clipboard_image_staged() {
        block = block.title_bottom(" clipboard.png attached ");
    }
    let hint = view.composer_hint();
    let full_text = match hint {
        Some(hint) if wrapped_rows(hint, inner_width) <= rows => hint,
        Some(_) if inner_width >= 27 => "/ commands · Enter to send",
        Some(_) => "Enter to send",
        None => view.input(),
    };
    // How many draft rows the box hides: the wrap of the full text
    // against the rows the box actually has. A scrolled draft says so
    // in the border, so a cut draft never reads as a short one.
    let hidden = wrapped_rows(full_text, inner_width).saturating_sub(rows);
    let shown = if hidden == 0 {
        std::borrow::Cow::Borrowed(full_text)
    } else {
        std::borrow::Cow::Owned(clipped_draft(full_text, inner_width, rows))
    };
    let caret = view.cursor().min(shown.chars().count());
    // These rows are this crate's wrap engine's, not a widget's own
    // wrapper. The box's height has always come from that engine — a
    // draft that wraps to three rows gets three rows of box — so letting
    // a second wrapper decide where the breaks fall could only ever
    // disagree with the height it was given.
    let (rows, caret_at) = wrap_row_text_with_caret(&shown, inner_width, inner_width, Some(caret));
    // The hint is chrome: dim it so a typed character, which paints in
    // the role's full style, is visibly different from the placeholder
    // the operator is about to replace. The draft and the hint go
    // through the same wrap pass, so a wide terminal and a narrow one
    // wrap the same text the same way; only the colour moves.
    let is_hint = hint.is_some();
    let lines: Vec<Line<'static>> = if is_hint {
        rows.iter()
            .map(|row| {
                Line::from(Span::styled(
                    row.clone(),
                    Style::default().add_modifier(Modifier::DIM),
                ))
            })
            .collect()
    } else {
        rows.into_iter().map(Line::from).collect()
    };
    // The run's live state lives in the top border, where it costs no
    // row of the frame: the marker, the phase and the elapsed time,
    // fitted to the border's width.
    if let Some(activity) = view.activity() {
        let title_width = usize::from(area.width.saturating_sub(2));
        block = block.title_top(live_border_title(activity, title_width, roles));
    }
    // A draft scrolled past the box says so in the same border: the
    // hidden count is a fact of the wrap, not a second look at a
    // clock, so it cannot disagree with the rows on screen.
    if hidden > 0 {
        block = block.title_top(Line::from(format!("\u{2191} {hidden} more")).right_aligned());
    }
    frame.render_widget(Paragraph::new(lines).block(block), area);

    let inner = Rect {
        x: area.x.saturating_add(1),
        y: area.y.saturating_add(1),
        width: area.width.saturating_sub(2),
        height: area.height.saturating_sub(2),
    };
    let Some((row, column)) = caret_at else {
        return;
    };
    // The caret has to name a cell the terminal will draw, and the
    // window's last column is not always one: when a row is full, the
    // cell after the last glyph belongs to that glyph, and ratatui skips
    // those cells when it draws. A block there is a block on nothing.
    let column = column.min(caret_column_cap(frame.buffer_mut(), inner, row));
    // The block is a caret the terminal cannot refuse to draw, and it goes
    // on the cell the next character will occupy.
    //
    // The cell is marked, never the character re-spelled: ratatui
    // segments each span into graphemes and drops the zero-width ones, so
    // a row built one span per character would erase every combining mark
    // in the draft.
    if let Some(cell) = buffer_cell(frame, inner, row, column) {
        // `set_style` replaces, so the cell's own style is the base: the
        // caret block must not erase the colour under it.
        let style = cell.style().add_modifier(Modifier::REVERSED);
        cell.set_style(style);
    }
    // The terminal's own cursor goes to the same place: it is what an
    // input method composes into, and a caret only the surface draws is a
    // caret an IME cannot see.
    if let Some((x, y)) = cell_position(inner, row, column) {
        frame.set_cursor_position(ratatui::layout::Position::new(x, y));
    }
}

/// The longest verbatim prefix of `draft` that fits `rows` rows of
/// `inner_width` columns — line breaks, double spaces and wide glyphs
/// exactly as the operator wrote them.
///
/// A prefix, and not a rebuild from the words that fit: the caret is a
/// char index into the *draft*, and text rebuilt by joining kept words
/// puts it somewhere the operator never typed. The rebuild this
/// replaces also split the draft on whitespace and rejoined with one
/// space, so a multi-line draft typed with Shift+Enter lost every line
/// break in the one place it still had to render — under frame
/// pressure, when the draft wants more rows than the box has. A
/// newline that survives the model but not the frame is a newline the
/// operator cannot see they typed.
///
/// The cut is a char index from the same wrap pass that sizes the box
/// and draws its rows: place the rows of the whole draft, keep the
/// first `rows` of them, and cut at the end of the last one kept. A
/// prefix to that index carries the paragraphs' own breaks, so what is
/// drawn is what was typed, and the caret clamped into it still points
/// at the character the view's index names.
fn clipped_draft(draft: &str, inner_width: usize, rows: u16) -> String {
    let keep = usize::from(rows).max(1);
    let placed = wrap_row_text_ranges(draft, inner_width, inner_width);
    let Some(cut) = placed.iter().take(keep).map(|(_, end)| *end).max() else {
        return String::new();
    };
    let prefix: String = draft.chars().take(cut).collect();
    // A cut that lands inside a run of spaces would draw them and
    // leave the caret a blank cell past the last character typed.
    prefix.trim_end().to_string()
}

/// A palette row's ` — summary` tail, cut to the remaining box width
/// with an ellipsis. `None` when the summary is empty or has no room
/// to say anything: a dangling dash is worse than no description.
fn fitted_summary(summary: &str, room: usize) -> Option<String> {
    const LEAD: &str = " — ";
    const ELLIPSIS: char = '…';
    if summary.is_empty() {
        return None;
    }
    let lead = display_width(LEAD);
    if room <= lead + 4 {
        return None;
    }
    let full = format!("{LEAD}{summary}");
    if display_width(&full) <= room {
        return Some(full);
    }
    let budget = room.saturating_sub(lead + 1);
    let mut kept = String::from(LEAD);
    let mut width = lead;
    for character in summary.chars() {
        let wide = display_width(&character.to_string());
        if width + wide > budget {
            break;
        }
        kept.push(character);
        width += wide;
    }
    kept.push(ELLIPSIS);
    Some(kept)
}

/// The furthest column a caret can sit on this row and still land on a
/// cell that gets drawn: the blank cell after the row's text, or the last
/// glyph's own cell when the row fills the window.
///
/// Read from the cells the widget wrote rather than from the row's text:
/// a two-column glyph occupies two cells, the second of which is blank
/// and skipped by the draw, so the last column of the window is only a
/// caret's cell when the row ends before it.
fn caret_column_cap(buffer: &Buffer, inner: Rect, row: usize) -> usize {
    if inner.width == 0 || inner.height == 0 {
        return 0;
    }
    // `row` is the draft's; the buffer is addressed in the frame's
    // coordinates, so the text area's origin comes into it.
    let edge = inner.x.saturating_add(inner.width);
    let y = inner
        .y
        .saturating_add(u16::try_from(row).unwrap_or(u16::MAX))
        .min(inner.y.saturating_add(inner.height).saturating_sub(1));
    for x in (inner.x..edge).rev() {
        let cell = &buffer[(x, y)];
        if cell.symbol() == " " {
            continue;
        }
        // A wide glyph claims the cells it spans: the caret cannot sit on
        // any of them but the first.
        let glyph = u16::try_from(display_width(cell.symbol()).max(1)).unwrap_or(1);
        let after = x.saturating_add(glyph);
        return usize::from(if after >= edge { x } else { after }) - usize::from(inner.x);
    }
    // An empty row: the caret belongs at its start.
    0
}

/// The cell a draft's row and column name, clamped to the composer's text
/// area: a draft taller than its box has a caret below the fold, and
/// marking a cell outside the area would draw on the transcript or the
/// border.
fn buffer_cell<'a>(
    frame: &'a mut Frame,
    inner: Rect,
    row: usize,
    column: usize,
) -> Option<&'a mut Cell> {
    let (x, y) = cell_position(inner, row, column)?;
    frame
        .buffer_mut()
        .cell_mut(ratatui::layout::Position::new(x, y))
}

/// Where a draft's row and column are on screen, clamped to `inner`.
fn cell_position(inner: Rect, row: usize, column: usize) -> Option<(u16, u16)> {
    if inner.width == 0 || inner.height == 0 {
        return None;
    }
    let row = u16::try_from(row).unwrap_or(u16::MAX).min(inner.height - 1);
    let column = u16::try_from(column)
        .unwrap_or(u16::MAX)
        .min(inner.width.saturating_sub(1));
    Some((inner.x + column, inner.y + row))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{entry_row_count, NAMED_TERMINAL_SIZES};
    use crate::styles::{NamedColor, StyleSpec};
    use frontend::view::{
        ActivityPhase, CommandPalette, CompletionCandidate, HelpEntry, InputKey, PaletteAction,
        PaletteCommand, StatusSnapshot, StripState, ToolStatus,
    };
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;
    use ratatui::Terminal;

    fn draw_view(view: &SessionView, width: u16, height: u16) -> Buffer {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).expect("test terminal opens");
        terminal
            .draw(|frame| {
                let area = Rect {
                    x: 0,
                    y: 0,
                    width,
                    height,
                };
                let roles = Roles::defaults();
                draw_in(frame, view, area, &roles);
            })
            .expect("frame draws");
        terminal.backend().buffer().clone()
    }

    /// The geometry the driver tells the view before it reads a key: the
    /// transcript region's height, and how far the history reaches back
    /// at the width it is drawn at.
    ///
    /// Both come from the same calls the driver makes, so a scrolling
    /// fixture cannot sit at an offset the drawing has no rows for — the
    /// question every one of these tests is about.
    fn fitted(view: &mut SessionView, width: u16, height: u16) {
        crate::layout::fit_scroll(
            view,
            Rect {
                x: 0,
                y: 0,
                width,
                height,
            },
        );
    }

    /// The plain text of one wrapped row, which is what the wrap tests
    /// care about; styles are asserted through the rendered buffer.
    fn joined(spans: &[Span<'_>]) -> String {
        spans.iter().map(|span| span.content.as_ref()).collect()
    }

    /// The scrollbar owns the frame's last column: drop it on both sides
    /// of a comparison, so windowing fixtures assert rows, not chrome.
    /// (The scrollbar itself is pinned by its own tests and the
    /// `scrollback` golden.) Fixture text here is ASCII, so a character
    /// cut is a column cut.
    fn without_chrome_column(row: &str, width: usize) -> String {
        row.chars()
            .take(width.saturating_sub(1))
            .collect::<String>()
            .trim_end()
            .to_string()
    }

    /// The rows of one rectangle, trimmed, which is what a region-scoped
    /// fixture needs: the transcript does not start at row 0.
    fn text_in(buffer: &Buffer, region: Rect) -> Vec<String> {
        (0..region.height)
            .map(|row| {
                (0..region.width)
                    .map(|column| buffer[(region.x + column, region.y + row)].symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect()
    }

    /// A narrow composer has one body row, so an unbounded hint wrapped
    /// past it and `Paragraph` silently dropped the rest: the operator
    /// lost the tail of the hint with nothing on screen saying so.
    #[test]
    fn a_narrow_hint_is_bounded_to_the_rows_it_has() {
        let view = SessionView::new();
        let hint = view.composer_hint().expect("an empty draft has a hint");
        // 40 columns leaves one 38-wide body row, and the hint is longer,
        // so the bound is what is under test.
        assert!(
            hint.chars().count() > usize::try_from(40 - 2).expect("a byte width fits usize"),
            "the hint is wider than one body row: {hint:?}"
        );
        let buffer = draw_view(&view, 40, 5);
        let input_rows = usize::from(crate::layout::regions(buffer.area, &view).input.height);
        assert_eq!(input_rows, usize::from(crate::layout::INPUT_MIN_ROWS));
        // Whatever the hint renders, it must stay inside the body: one
        // row, no wider than the box it was given. The tail is visibly
        // cut rather than silently dropped.
        let text = text_of(&buffer);
        let body: Vec<&str> = text
            .lines()
            .filter_map(|line| {
                line.strip_prefix('\u{2502}')
                    .and_then(|rest| rest.strip_suffix('\u{2502}'))
            })
            .collect();
        assert_eq!(body.len(), 1, "one body row, visibly cut: {text:?}");
        assert!(
            body[0].trim_end().chars().count()
                <= usize::try_from(40 - 2).expect("a byte width fits usize"),
            "the hint stays inside the body: {:?}",
            body[0].trim_end()
        );
    }

    fn text_of(buffer: &Buffer) -> String {
        (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<String>>()
            .join("\n")
    }

    /// The masked prompt draws bullets, never the key.
    ///
    /// The composer shows the provider label and one bullet per
    /// keystroke; the secret bytes appear nowhere on the frame.
    /// What the keystroke test pins at the seam, this pins at the
    /// pixels: a renderer that printed the buffer would fail here.
    #[test]
    fn the_masked_prompt_draws_bullets_never_the_key() {
        let mut view = SessionView::new();
        view.open_masked("openai");
        for character in "sk-secret".chars() {
            view.masked_push(character);
        }
        let buffer = draw_view(&view, 80, 24);
        let text = text_of(&buffer);
        assert!(
            text.contains("openai key: "),
            "the prompt names its provider: {text}"
        );
        assert!(
            text.contains(&"•".repeat("sk-secret".len())),
            "one bullet per keystroke: {text}"
        );
        assert!(
            !text.contains("sk-secret"),
            "the secret appears nowhere: {text}"
        );
    }

    fn view_with_a_turn() -> SessionView {
        let mut view = SessionView::new();
        view.push_user("hello");
        view.begin_assistant();
        view.append_chunk("hi there");
        view
    }

    /// The run's live state is drawn in the composer's border, and it
    /// says what the run is doing.
    ///
    /// The border is the answer to "what is going on", so a frame
    /// that leaves the operator guessing is a frame that failed at its
    /// job — and it costs no row of the frame to say it.
    #[test]
    fn the_composer_border_names_the_phase_and_what_it_acts_on() {
        let mut view = view_with_a_turn();
        view.set_activity(
            ActivityPhase::Running,
            Some("bash/run  cargo test --workspace".to_string()),
        );
        let buffer = draw_view(&view, 80, 24);
        let text = text_of(&buffer);
        assert!(
            text.contains("running  bash/run  cargo test --workspace"),
            "the border title says what is running: {text}"
        );
    }

    /// An idle surface draws no live state at all.
    ///
    /// A border title that is always there is a title the operator
    /// learns to ignore, and the one moment it must be read is the
    /// moment something is running.
    #[test]
    fn an_idle_surface_draws_no_live_state() {
        let view = view_with_a_turn();
        let buffer = draw_view(&view, 80, 24);
        let text = text_of(&buffer);
        assert!(
            !text.contains("running") && !text.contains("streaming"),
            "an idle frame has no live state: {text}"
        );
    }

    /// The border carries the clock's marker, and the marker moves
    /// with the clock.
    ///
    /// The marker is the frame's proof that it is working: a title
    /// that only says "running" cannot tell a slow provider from a
    /// wedged one, because both look the same when the frame is drawn
    /// only when the run has something to say.
    #[test]
    fn the_composer_border_carries_the_clock_s_marker() {
        let mut view = view_with_a_turn();
        view.set_activity(
            ActivityPhase::Running,
            Some("bash/run  cargo test --workspace".to_string()),
        );
        let first = text_of(&draw_view(&view, 80, 24));
        assert!(
            first.contains('⠋'),
            "the border title carries the clock's marker: {first}"
        );
        view.tick_activity();
        let second = text_of(&draw_view(&view, 80, 24));
        assert!(
            second.contains('⠙'),
            "and the marker moves when the frame ticks: {second}"
        );
    }

    /// A pinned clock is a fixed marker, so a frame rendered from a
    /// fixed state is a fixed picture.
    #[test]
    fn a_pinned_clock_draws_its_own_marker() {
        let mut view = view_with_a_turn();
        view.set_activity_with_clock(ActivityPhase::Streaming, Some("openai/mock".to_string()), 3);
        let text = text_of(&draw_view(&view, 80, 24));
        assert!(
            text.contains('⠸'),
            "the marker is the clock's, not a constant: {text}"
        );
    }

    /// The border carries how long the phase has been running.
    ///
    /// The duration is the answer to "is it stuck?", and it is the
    /// frame's own reading of it: the driver pushes the elapsed time
    /// into the frame and the border reads it from there, so the number
    /// on the screen and the number the frame holds cannot disagree.
    #[test]
    fn the_composer_border_carries_the_phase_s_elapsed_time() {
        let mut view = view_with_a_turn();
        view.set_activity(
            ActivityPhase::Running,
            Some("bash/run  cargo test --workspace".to_string()),
        );
        view.set_activity_elapsed(std::time::Duration::from_secs(4));
        let text = text_of(&draw_view(&view, 80, 24));
        assert!(
            text.contains("4.0s"),
            "the border title says how long the phase has been running: {text}"
        );
    }

    /// A draft scrolled past the box says how many lines it hides.
    ///
    /// The hidden count is a fact of the wrap: a draft that is cut
    /// without saying so reads as a short draft, and the border is
    /// where the box confesses.
    #[test]
    fn a_scrolled_draft_says_how_many_lines_it_hides() {
        let mut view = view_with_a_turn();
        for _ in 0..60 {
            for character in "word ".chars() {
                view.insert_char(character);
            }
        }
        // Four wrapped rows in a box with room for three: the frame is
        // short, so the box is clamped and one row hides.
        let text = text_of(&draw_view(&view, 80, 5));
        assert!(
            text.contains("\u{2191} 1 more"),
            "the border says how many draft lines are hidden: {text}"
        );
    }
    /// The transcript's prompt zones cover the operator's and the
    /// assistant's entries, and nothing else.
    ///
    /// The driver wraps exactly these rows in OSC 133, so a zone that
    /// missed an entry would leave it invisible to the terminal, and
    /// a zone on a system row would mark bytes that are not
    /// conversation.
    #[test]
    fn the_prompt_zones_cover_the_operator_and_the_assistant() {
        let mut view = view_with_a_turn();
        view.push_user("second");
        view.begin_assistant();
        view.append_chunk("reply");
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).expect("test terminal opens");
        let mut zones = Vec::new();
        terminal
            .draw(|frame| {
                (zones, _) = draw_in(frame, &view, frame.area(), &Roles::defaults());
            })
            .expect("frame draws");
        let roles: Vec<Role> = zones.iter().map(|zone| zone.role).collect();
        assert_eq!(
            roles,
            vec![Role::User, Role::Assistant, Role::User, Role::Assistant],
            "every operator and assistant entry is zoned: {zones:?}"
        );
        for zone in &zones {
            assert!(
                zone.top <= zone.bottom,
                "a zone covers at least its first row: {zone:?}"
            );
        }
    }

    /// A wide glyph in a candidate keeps the later columns aligned.
    ///
    /// The list's whole point is that the columns start in one place
    /// so it can be read down instead of across. Counting chars
    /// under-pads every wide glyph by one cell, so a CJK model id
    /// pushed the hint and the detail right — the list drifted row by
    /// row, which is exactly what the column layout exists to prevent.
    #[test]
    fn a_wide_glyph_in_a_candidate_keeps_the_columns_aligned() {
        let mut view = view_with_a_turn();
        view.set_completion_candidates(vec![
            frontend::view::CompletionCandidate {
                text: "\u{6A21}\u{578B}/\u{6A21}\u{578B}".to_string(),
                detail: "wide".to_string(),
                argument_hint: "<x>".to_string(),
                source: String::new(),
            },
            frontend::view::CompletionCandidate {
                text: "model".to_string(),
                detail: "narrow".to_string(),
                argument_hint: "<y>".to_string(),
                source: String::new(),
            },
        ]);
        let area = ratatui::layout::Rect::new(0, 0, 60, 10);
        let backend = TestBackend::new(60, 10);
        let mut terminal = Terminal::new(backend).expect("test terminal opens");
        terminal
            .draw(|frame| draw_completion(frame, &view, area, &Roles::defaults()))
            .expect("frame draws");
        let buffer = terminal.backend().buffer().clone();
        // The hint and detail columns start at the same x on both
        // rows: the wide name is padded by the columns it actually
        // occupies, not by how many chars it happens to be.
        // Row 0 is the block's top border; the candidates start
        // under it.
        let hint_col = |row: u16| -> Option<u16> {
            (0..60).find(|x| buffer[(*x, row)].symbol().starts_with('<'))
        };
        let first = hint_col(1);
        let second = hint_col(2);
        assert!(first.is_some(), "the first row renders its hint");
        assert_eq!(
            first, second,
            "the hint column starts at the same x on every row: {first:?} vs {second:?}"
        );
    }

    /// The scrollbar shows while history reaches past the window.
    ///
    /// The transcript's extent is otherwise invisible: a long session
    /// looks exactly like a short one, and the operator cannot tell
    /// how much history is off screen.
    #[test]
    fn the_scrollbar_shows_while_history_reaches_past_the_window() {
        let mut view = view_with_a_turn();
        for index in 0..40 {
            view.push_user(&format!("question {index}"));
            view.begin_assistant();
            view.append_chunk("answer");
        }
        let text = text_of(&draw_view(&view, 80, 24));
        assert!(
            text.contains('▏'),
            "the scrollbar marks the current position: {text}"
        );
    }

    /// No scrollbar when the whole transcript fits.
    ///
    /// A track with nothing past the window is chrome, not
    /// information: it says the session is long when it is not.
    #[test]
    fn no_scrollbar_fits_on_a_short_transcript() {
        let view = view_with_a_turn();
        let text = text_of(&draw_view(&view, 80, 24));
        assert!(
            !text.contains('▏'),
            "a short session draws no scrollbar: {text}"
        );
    }

    /// Queued messages, an open completion list and a live run share
    /// the frame without sharing a cell.
    ///
    /// The queue takes the row above the composer, the completion
    /// list takes rows below it out of the transcript's share, and
    /// the live state lives in the border: three regions the layout
    /// gives out of different shares, so a frame that draws one
    /// over the other is a frame that mismeasured.
    #[test]
    fn the_queue_and_the_completion_list_do_not_share_a_cell() {
        let mut view = view_with_a_turn();
        view.set_activity(
            ActivityPhase::Running,
            Some("bash/run  cargo test --workspace".to_string()),
        );
        view.set_queued(vec!["and now the integration tests".to_string()]);
        view.insert_char('/');
        view.set_completion_candidates(vec![
            CompletionCandidate::new("/model", "switch the live model"),
            CompletionCandidate::new("/models", "list the cached catalogs"),
        ]);
        let buffer = draw_view(&view, 80, 24);
        let text = text_of(&buffer);
        assert!(
            text.contains("queued") && text.contains("completions"),
            "both regions draw: {text}"
        );
        assert!(!text.contains("you: you:"), "no row is drawn twice: {text}");
    }

    /// The elapsed time is written the way the reference implementation
    /// writes its durations.
    #[test]
    fn a_streaming_turn_leaves_the_start_card_intact() {
        let mut view = SessionView::new();
        view.set_start(frontend::view::start_block(
            "wisp 0.1.0",
            "openai/mock-model is live".to_string(),
            "type to prompt".to_string(),
            "note",
        ));
        view.push_user("look at the project and run the tests");
        view.begin_assistant();
        view.append_chunk("Let me look at the project first.");
        view.set_activity(ActivityPhase::Streaming, Some("openai/mock".to_string()));
        let text = text_of(&draw_view(&view, 100, 30));
        let row: String = text.lines().nth(1).unwrap_or("").to_string();
        assert!(
            !row.contains("porj") && !row.contains("dask"),
            "the start card's row is the card's own: {row}"
        );
    }

    /// The elapsed time is written the way the reference implementation
    /// writes its durations.
    #[test]
    fn an_elapsed_time_is_written_the_way_the_reference_writes_it() {
        assert_eq!(
            format_elapsed(std::time::Duration::from_millis(4200)),
            "4.2s"
        );
        assert_eq!(format_elapsed(std::time::Duration::from_secs(59)), "59.0s");
        assert_eq!(format_elapsed(std::time::Duration::from_secs(90)), "1m 30s");
        assert_eq!(
            format_elapsed(std::time::Duration::from_secs(7384)),
            "2h 3m 4s"
        );
    }

    /// The tool strip says what the call acted on, and why it failed.
    #[test]
    fn the_tool_strip_names_the_subject_and_the_reason() {
        let mut view = view_with_a_turn();
        view.set_tool_detail(
            "fs/read",
            ToolStatus::Failed,
            "crates/corelib/src/lib.rs",
            "path escapes the plugin root",
        );
        let buffer = draw_view(&view, 80, 24);
        let text = text_of(&buffer);
        assert!(
            text.contains("fs/read  crates/corelib/src/lib.rs  failed"),
            "the row names the call and what it acted on: {text}"
        );
        assert!(
            text.contains("path escapes the plugin root"),
            "and the reason the call failed: {text}"
        );

        view.set_tool_detail(
            "tool/shell",
            ToolStatus::Failed,
            "cargo test --release --workspace --locked --offline",
            "exit 7",
        );
        let narrow = text_of(&draw_view(&view, 44, 16));
        assert!(narrow.contains("failed: exit 7"), "{narrow}");
    }

    /// The settled call says how long it took.
    ///
    /// A row that says what the call did and whether it worked, but
    /// not how long, leaves the operator guessing whether the call was
    /// quick or stuck.
    #[test]
    fn the_tool_strip_says_how_long_the_call_took() {
        let mut view = view_with_a_turn();
        view.set_tool_detail("bash/run", ToolStatus::Running, "sleep 8", "");
        view.settle_tool(
            "bash/run",
            ToolStatus::Done,
            std::time::Duration::from_millis(4200),
        );
        let buffer = draw_view(&view, 80, 24);
        let text = text_of(&buffer);
        assert!(
            text.contains("bash/run  sleep 8  done  Took 4.2s"),
            "the settled row says how long the call took: {text}"
        );
    }

    /// The search bar draws the query, the caret's position among the
    /// hits, and the current excerpt — the match/excerpt UI the chord
    /// opens, readable over the conversation it searches.
    #[test]
    fn the_search_bar_draws_the_query_and_the_current_hit() {
        use frontend::view::SearchHit;
        let mut view = view_with_a_turn();
        view.open_search();
        for character in "hi".chars() {
            view.search_push_char(character);
        }
        view.set_search_results(
            vec![SearchHit {
                row: 1,
                label: "assistant:0".to_string(),
                excerpt: "hi there".to_string(),
            }],
            2,
            0,
        );
        let buffer = draw_view(&view, 80, 24);
        let text = text_of(&buffer);
        assert!(
            text.contains("search: hi"),
            "the bar shows the query: {text}"
        );
        assert!(
            text.contains("[1/1]"),
            "the bar shows the caret among the hits: {text}"
        );
        assert!(
            text.contains("hi there"),
            "the bar shows the current excerpt: {text}"
        );
    }

    /// The command palette draws the registry's command names under a
    /// "commands" title with a filter prompt — the modal the Ctrl+P
    /// chord opens, distinct from the model/provider pickers that reuse
    /// the same widget.
    #[test]
    fn the_command_palette_draws_registry_rows_under_a_commands_title() {
        use frontend::view::PaletteCommand;
        let mut view = view_with_a_turn();
        view.set_palette_commands(vec![
            PaletteCommand::new(
                "help",
                "",
                "show the command reference",
                "session",
                "session",
                "trusted",
                false,
            ),
            PaletteCommand::new(
                "diff",
                "",
                "show this session's edits",
                "session",
                "session",
                "trusted",
                false,
            ),
            PaletteCommand::new(
                "model",
                "[id]",
                "switch the live model",
                "session",
                "session",
                "trusted",
                false,
            ),
        ]);
        view.open_palette();
        let buffer = draw_view(&view, 80, 24);
        let text = text_of(&buffer);
        assert!(
            text.contains("commands · 1 of 3"),
            "the palette is titled commands: {text}"
        );
        assert!(
            text.contains("filter commands"),
            "the empty query prompts a filter: {text}"
        );
        assert!(
            text.contains("help"),
            "the palette lists the help command: {text}"
        );
        assert!(
            text.contains("diff"),
            "the palette lists the diff command: {text}"
        );
    }

    /// A settled `fs/read` row names the path it acted on and how long
    /// it took: the subject is the answer to "what did it read", the
    /// elapsed the answer to "was it quick or stuck".
    #[test]
    fn a_settled_fs_read_row_names_its_path_and_how_long_it_took() {
        let mut view = view_with_a_turn();
        view.set_tool_detail("fs/read", ToolStatus::Running, "docs/roadmap.md", "");
        view.settle_tool(
            "fs/read",
            ToolStatus::Done,
            std::time::Duration::from_millis(300),
        );
        let buffer = draw_view(&view, 80, 24);
        let text = text_of(&buffer);
        assert!(
            text.contains("fs/read  docs/roadmap.md  done  Took 0.3s"),
            "the settled fs/read row names its path and elapsed: {text}"
        );
    }

    /// A call's result is collapsed to a preview by default: at most
    /// `RESULT_PREVIEW_LINES` lines of the output, then a marker that
    /// names how many lines are hidden and the chord that shows them.
    /// One call does not push the rest of the turn off the screen.
    #[test]
    fn a_call_result_is_collapsed_to_a_preview_by_default() {
        use frontend::view::RESULT_PREVIEW_LINES;
        let mut view = view_with_a_turn();
        let row = view.push_call("fs/read", "docs/roadmap.md");
        let output: String = (1..=RESULT_PREVIEW_LINES + 5)
            .map(|i| format!("row-{i:02}\n"))
            .collect();
        view.attach_result(row, &output);
        let buffer = draw_view(&view, 80, 40);
        let text = text_of(&buffer);
        let last_shown = format!("row-{:02}", RESULT_PREVIEW_LINES);
        let first_hidden = format!("row-{:02}", RESULT_PREVIEW_LINES + 1);
        assert!(
            text.contains(&last_shown),
            "the preview shows the first {RESULT_PREVIEW_LINES} lines: {text}"
        );
        assert!(
            !text.contains(&first_hidden),
            "the preview hides the rest by default: {text}"
        );
        assert!(
            text.contains("5 more lines, Ctrl+T to expand"),
            "the marker names the hidden count and the chord: {text}"
        );
    }

    /// An attached image draws its row, and a placement when inline
    /// is on.
    ///
    /// The text row always paints — name, dimensions, byte size —
    /// and with inline images the block reserves spacer rows and
    /// sites the picture over them. With inline off the spacers
    /// and the placement go away but the row stays: the fallback
    /// reading of the same attachment.
    #[test]
    fn an_attached_image_draws_its_row_and_sites_its_picture() {
        let mut view = view_with_a_turn();
        view.push_system("included @pic.png as image (108 byte(s) → /tmp/x/assets/pic.png)");
        view.push_image(
            "pic.png",
            std::path::PathBuf::from("/tmp/x/assets/pic.png"),
            "image/png",
            108,
            Some(800),
            Some(600),
        );
        view.set_inline_images(true);
        let draw = |view: &SessionView| -> (String, Vec<ImagePlacement>) {
            let backend = TestBackend::new(80, 24);
            let mut terminal = Terminal::new(backend).expect("test terminal opens");
            let mut placements = Vec::new();
            terminal
                .draw(|frame| {
                    (_, placements) = draw_in(frame, view, frame.area(), &Roles::defaults());
                })
                .expect("frame draws");
            let text = text_of(terminal.backend().buffer());
            (text, placements)
        };
        let (text, placements) = draw(&view);
        assert!(
            text.contains("[image pic.png 800×600"),
            "the text row names the picture: {text}"
        );
        assert_eq!(placements.len(), 1, "one picture is sited");
        let placement = &placements[0];
        assert_eq!(placement.id, 1, "the placement carries the image id");
        assert_eq!(placement.cols, 72, "the picture spans the capped width");
        assert!(
            (2..=10).contains(&placement.rows),
            "aspect rows, clamped: {}",
            placement.rows
        );
        assert!(
            placement.row > 0 && placement.row < 24,
            "the picture sits on a frame row: {}",
            placement.row
        );
        view.set_palette_commands(palette_commands());
        view.open_palette();
        let (text, placements) = draw(&view);
        assert!(text.contains("commands · 1 of 3"), "{text}");
        assert!(placements.is_empty(), "an image may not cover the palette");
        view.palette_mut().close();
        assert_eq!(draw(&view).1.len(), 1, "closing restores the image");
        view.set_inline_images(false);
        let (text, placements) = draw(&view);
        assert!(
            text.contains("[image pic.png 800×600"),
            "the text row survives without inline: {text}"
        );
        assert!(
            placements.is_empty(),
            "but no picture is sited: {placements:?}"
        );
    }

    /// The expand chord reveals the whole result: expanded, the row
    /// carries every line and no marker, because nothing is hidden.
    #[test]
    fn the_expand_chord_reveals_the_full_result() {
        use frontend::view::RESULT_PREVIEW_LINES;
        let mut view = view_with_a_turn();
        let row = view.push_call("fs/read", "docs/roadmap.md");
        let output: String = (1..=RESULT_PREVIEW_LINES + 5)
            .map(|i| format!("row-{i:02}\n"))
            .collect();
        view.attach_result(row, &output);
        view.toggle_results();
        let buffer = draw_view(&view, 80, 40);
        let text = text_of(&buffer);
        let last = format!("row-{:02}", RESULT_PREVIEW_LINES + 5);
        assert!(
            text.contains(&last),
            "the chord reveals the whole result: {text}"
        );
        assert!(
            !text.contains("more lines, Ctrl+T to expand"),
            "expanded, nothing is hidden: {text}"
        );
    }

    #[test]
    fn tool_only_rounds_leave_room_for_the_conversation() {
        let mut view = SessionView::new();
        view.push_user("Can you inspect these files?");
        for index in 0..4 {
            view.begin_assistant();
            let name = format!("fs/read-{index}");
            let row = view.push_call(&name, "path=notes.md");
            view.attach_result(
                row,
                &format!("{}\nhidden tail {index}", "raw output\n".repeat(15)),
            );
            view.set_tool(&name, ToolStatus::Done);
        }
        let area = Rect::new(0, 0, 100, 32);
        let regions = regions(area, &view);
        assert_eq!(regions.tools.height, 3);
        let buffer = draw_view(&view, area.width, area.height);
        let text = text_of(&buffer);
        assert!(text.contains("Can you inspect these files?"), "{text}");
        assert!(!text.contains("wisp:"), "{text}");
        assert!(!text.contains("hidden tail"), "{text}");
        let tool_row = row_with(&buffer, "fs/read-0");
        let output_row = row_with(&buffer, "raw output");
        assert_ne!(buffer[(0, tool_row)].fg, buffer[(0, output_row)].fg);
    }

    /// The approval question keeps its risk marker.
    ///
    /// A question cut off before "[destructive]" says the opposite of
    /// what it means, so the question wraps over as many rows as it
    /// needs instead of being clipped to one.
    #[test]
    fn the_approval_question_keeps_its_risk_marker() {
        let mut view = view_with_a_turn();
        view.show_permission("shell", "rm -rf /tmp/wisp-scratch", true, true);
        let buffer = draw_view(&view, 80, 24);
        let text = text_of(&buffer);
        assert!(
            text.contains("[destructive]"),
            "the risk marker survives the width: {text}"
        );
        assert!(
            text.contains("rm -rf /tmp/wisp-scratch"),
            "and so does the detail: {text}"
        );
    }

    /// The border title is cut at a word boundary, and says it was cut.
    #[test]
    fn the_live_title_is_cut_at_a_word_boundary() {
        assert_eq!(
            fitted_activity("running  bash/run  cargo test", 40),
            "running  bash/run  cargo test",
            "a row that fits is untouched"
        );
        assert_eq!(
            fitted_activity("running  bash/run  cargo test --workspace", 24),
            "running  bash/run…",
            "the cut keeps whole words: {}",
            fitted_activity("running  bash/run  cargo test --workspace", 24)
        );
        assert!(
            fitted_activity("running", 3).ends_with('…'),
            "a cut that cannot keep a word still says it was cut"
        );
    }

    /// The provider picker draws provider chrome, not model chrome:
    /// the title names providers, the query hints providers, and each
    /// row reads `name hint — endpoint` with no redundant category.
    #[test]
    fn a_provider_picker_draws_provider_chrome() {
        use frontend::view::PaletteCommand;
        let mut view = SessionView::new();
        view.palette_mut().open_providers(vec![
            PaletteCommand::new(
                "openai",
                "needs login",
                "https://api.openai.com/v1",
                "openai",
                "provider",
                "known",
                false,
            ),
            PaletteCommand::new(
                "ollama",
                "logged in",
                "http://localhost:11434/v1",
                "ollama",
                "provider",
                "known",
                false,
            ),
        ]);
        fitted(&mut view, 80, 24);
        let text = text_of(&draw_view(&view, 80, 24));
        assert!(
            text.contains("providers · 1 of 2"),
            "the title names providers: {text}"
        );
        assert!(
            !text.contains("search models"),
            "the query hint is not the models one: {text}"
        );
        assert!(
            text.contains("openai needs login — https://api.openai.com/v1"),
            "rows read name, state, endpoint: {text}"
        );
        assert!(
            !text.contains("[openai]"),
            "no redundant category bracket: {text}"
        );
    }

    #[test]
    fn typing_after_a_resume_fills_the_viewport_with_recent_history() {
        let mut view = SessionView::new();
        for turn in 0..70 {
            view.push_user(&format!("question {turn}"));
            view.begin_assistant();
            view.append_chunk(&format!("answer {turn}"));
        }
        view.push_system("Resumed session");
        view.push_user("A new question");

        for (width, height) in [(80, 24), (200, 48)] {
            fitted(&mut view, width, height);
            let buffer = draw_view(&view, width, height);
            let text = text_of(&buffer);
            assert!(text.contains("answer 69"), "{text}");
            assert!(text.contains("A new question"), "{text}");
            assert!(!text.contains("question 0"), "{text}");
            let regions = crate::layout::regions(buffer.area, &view);
            assert!(text
                .lines()
                .next()
                .is_some_and(|row| !row.trim().is_empty()));
            assert_eq!(regions.input.x, 0);
            assert_eq!(regions.input.width, width);
        }
        view.scroll_to_top();
        assert!(text_of(&draw_view(&view, 200, 48)).contains("question 0"));
    }

    #[test]
    fn a_short_conversation_starts_at_the_top() {
        let mut view = SessionView::new();
        view.push_user("hello");
        view.begin_assistant();
        view.append_chunk("How can I help?");
        let buffer = draw_view(&view, 200, 48);
        let text = text_of(&buffer);
        assert_eq!(text.lines().next().map(str::trim), Some("you: hello"));
        assert!(text
            .lines()
            .nth(1)
            .is_some_and(|row| row.contains("How can I help?")));
    }

    /// At rest the session opens on the centered hero — the accent logo
    /// and a couple of centered facts — not the replayed tool tail or a
    /// wall of system lines. The first scroll or input dismisses it into
    /// the conversation.
    #[test]
    fn the_start_hero_is_centered_and_dismisses_on_input() {
        let mut view = SessionView::new();
        view.set_start(frontend::view::start_block(
            "wisp 0.1.0",
            "openai/mock is live".to_string(),
            "type to prompt".to_string(),
            "Wisp is not a sandbox",
        ));
        for turn in 0..15 {
            view.push_user(&format!("question {turn}"));
            view.begin_assistant();
            view.push_call("fs/read", &format!("path=file{turn}.md"));
        }
        view.set_hero(true);
        fitted(&mut view, 80, 24);
        let text = text_of(&draw_view(&view, 80, 24));
        assert!(text.contains("███████╗"), "the accent logo draws: {text}");
        assert!(
            text.contains("wisp 0.1.0"),
            "the brand is on the hero: {text}"
        );
        assert!(
            !text.contains("fs/read") && !text.contains("sys:"),
            "no tool wall and no system tags on the hero: {text}"
        );
        // Centered: the brand row is indented, not flush left.
        let brand_row = text
            .lines()
            .find(|row| row.contains("wisp 0.1.0"))
            .expect("brand row");
        assert!(
            brand_row.starts_with(' '),
            "the hero is horizontally centered: {brand_row:?}"
        );
        // Scrolling dismisses the hero into the verbatim conversation.
        view.scroll_up(1);
        let back = text_of(&draw_view(&view, 80, 24));
        assert!(
            !back.contains("███████╗"),
            "the hero is gone once reading back: {back}"
        );
        // A fresh input also dismisses it.
        view.set_hero(true);
        view.insert_char('h');
        let after = text_of(&draw_view(&view, 80, 24));
        assert!(
            !after.contains("███████╗"),
            "the hero is gone once the operator types: {after}"
        );
    }

    #[test]
    fn working_tree_review_pages_independently_of_the_edit_preview() {
        let mut view = SessionView::new();
        view.show_diff("edit-preview.txt", "before", "after");
        let mut patch = String::from("diff --git a/file b/file\n@@ -0,0 +1,70 @@\n");
        for index in 0..70 {
            patch.push_str(&format!("+line-{index:02}\n"));
        }
        view.show_changes("unstaged changes against the index", &patch);
        for (width, height) in [(44, 16), (80, 24)] {
            view.diff_mut().scroll_to(0, 2);
            let first = text_of(&draw_view(&view, width, height));
            assert!(
                first.contains("unstaged changes against the index"),
                "{first}"
            );
            assert!(first.contains("+ line-00"), "{first}");
            assert!(!first.contains("line-69"), "{first}");
            view.diff_mut().scroll_to(u16::MAX, 3);
            let last = text_of(&draw_view(&view, width, height));
            assert!(last.contains("+ line-69"), "{last}");
        }
        view.close_diff();
        view.diff_mut().open();
        let edit = text_of(&draw_view(&view, 80, 24));
        assert!(
            edit.contains("edit-preview.txt") && !edit.contains("line-69"),
            "{edit}"
        );
    }

    #[test]
    fn provider_picker_covers_the_welcome_without_leaving_clipped_text() {
        let mut view = SessionView::new();
        view.set_start(frontend::view::start_block(
            "wisp 0.1.0",
            "choose a model · /model or /login".into(),
            String::new(),
            "Wisp is not a sandbox — run untrusted repos in a container",
        ));
        view.set_hero(true);
        view.palette_mut().open_providers(
            (0..20)
                .map(|i| {
                    PaletteCommand::new(
                        format!("provider-{i}"),
                        "needs login",
                        "",
                        "",
                        "provider",
                        "known",
                        false,
                    )
                })
                .collect(),
        );
        for (width, height) in [(44, 16), (80, 24), (120, 36)] {
            let text = text_of(&draw_view(&view, width, height));
            assert!(
                text.contains("search providers") && text.contains("Enter to send"),
                "{text}"
            );
            for row in text.lines().filter(|line| line.contains("provider-")) {
                let row = row.trim();
                assert!(row.starts_with('│') && row.ends_with('│'), "{text}");
            }
        }
        view.palette_mut().close();
        let text = text_of(&draw_view(&view, 44, 16));
        assert!(text.contains("choose a model"), "{text}");
    }

    #[test]
    fn narrow_start_and_completion_keep_the_connection_action_visible() {
        let mut view = SessionView::new();
        view.set_start(frontend::view::start_block(
            "wisp 0.1.0",
            "no provider · /login to connect".into(),
            "type to prompt".into(),
            "Wisp is not a sandbox",
        ));
        view.set_hero(true);
        let start = text_of(&draw_view(&view, 44, 16));
        assert!(start.contains("/login to connect"), "{start}");
        assert!(start.contains("Enter to send"), "{start}");
        assert!(!start.contains("███████╗"), "{start}");
        view.insert_char('/');
        view.set_hero(true);
        view.set_completion_candidates(
            (0..53)
                .map(|i| CompletionCandidate::new(format!("/command{i}"), "detail"))
                .collect(),
        );
        let menu = text_of(&draw_view(&view, 44, 16));
        assert!(menu.contains("1/53"), "{menu}");
        assert!(menu.contains("Enter/Tab"), "{menu}");
        assert!(menu.contains("no provider"), "{menu}");
    }

    /// The restored last turn's settled calls are history, not live
    /// activity: while the hero is up they must not stack lines above
    /// the composer. Once the hero dismisses, the strip returns.
    #[test]
    fn the_tool_strip_is_hidden_while_the_hero_is_up() {
        let mut view = SessionView::new();
        view.set_start(frontend::view::start_block(
            "wisp 0.1.0",
            "openai/mock is live".to_string(),
            "type to prompt".to_string(),
            "Wisp is not a sandbox",
        ));
        view.set_tool_detail(
            "fs/list",
            frontend::view::ToolStatus::Done,
            "docs/design",
            "",
        );
        view.set_tool_detail("git/status", frontend::view::ToolStatus::Done, "", "");
        view.set_hero(true);
        fitted(&mut view, 80, 24);
        let text = text_of(&draw_view(&view, 80, 24));
        assert!(
            !text.contains("fs/list") && !text.contains("git/status"),
            "no tool lines above the composer at rest: {text}"
        );
        view.push_user("go");
        let after = text_of(&draw_view(&view, 80, 24));
        assert!(
            after.contains("fs/list"),
            "the strip returns once the hero dismisses: {after}"
        );
    }

    /// Six replayed rows against a 24-row terminal: the pending fold
    /// dissolves in `fit_scroll` and the paint is verbatim, no frame.
    #[test]
    fn a_short_resume_draws_verbatim_with_no_frame() {
        let mut view = SessionView::new();
        for turn in 0..3 {
            view.push_user(&format!("question {turn}"));
            view.begin_assistant();
            view.append_chunk(&format!("answer {turn}"));
        }
        fitted(&mut view, 80, 24);
        let text = text_of(&draw_view(&view, 80, 24));
        assert!(
            !text.contains("folded above"),
            "no frame on a short resume: {text}"
        );
        assert!(
            text.contains("question 0") && text.contains("answer 2"),
            "every replayed row draws: {text}"
        );
    }

    #[test]
    fn a_frame_at_80x24_shows_the_four_regions_with_their_tags() {
        let buffer = draw_view(&view_with_a_turn(), 80, 24);
        let text = text_of(&buffer);
        assert!(text.contains("you: hello"), "user line tagged: {text}");
        assert!(text.contains("wisp: hi there"), "answer tagged: {text}");
        // The input block's top border sits three rows above the bottom.
        let rows: Vec<&str> = text.lines().collect();
        assert!(
            rows[21].starts_with('╭'),
            "the composer is bordered at the bottom: {:?}",
            rows[21]
        );
    }

    #[test]
    fn tool_status_banner_and_approval_render_where_the_layout_put_them() {
        let mut view = view_with_a_turn();
        view.set_tool("bash", ToolStatus::Running);
        view.set_tool("edit", ToolStatus::Failed);
        view.show_error("tool execution failed");
        view.show_permission("shell", "rm -rf /tmp/x", true, true);
        let buffer = draw_view(&view, 80, 24);
        let text = text_of(&buffer);
        // The row reads `name  subject  status`: the fields are two
        // columns apart, so a subject and a status can never run
        // together into one word.
        assert!(text.contains("bash  running"), "tool strip: {text}");
        assert!(text.contains("edit  failed"), "and the second row: {text}");
        assert!(
            text.contains("error: tool execution failed"),
            "banner: {text}"
        );
        // The wording is the view model's, verbatim: no quoting is added
        // around the detail. The design doc's example used to show quotes
        // the code never produced; it now matches.
        assert!(
            text.contains(
                "y allow for this session / n deny: allow shell rm -rf /tmp/x? [destructive]"
            ),
            "the approval wording comes from the view model: {text}"
        );
    }

    /// The strip has two lines: the state line above the identity
    /// line, and the live pair stays rightmost on the bottom row.
    ///
    /// The order is the point: the identity line is the strip's bottom
    /// row, so the model stays where it was — the bottom-right of the
    /// screen — and the state line is the row above it.
    #[test]
    fn the_strip_draws_the_state_line_above_the_identity_line() {
        let mut view = SessionView::new();
        view.set_status(StatusSnapshot {
            provider: "openai".into(),
            model: "gpt-4o".into(),
            trust: "trusted".into(),
            policy: "ask".into(),
            state: StripState {
                folder: "~/Dev/wisp".into(),
                branch: "main".into(),
                ..StripState::default()
            },
            ..StatusSnapshot::default()
        });
        let buffer = draw_view(&view, 80, 24);
        let text = text_of(&buffer);
        let rows: Vec<&str> = text.lines().collect();
        assert_eq!(
            rows[22].trim_end(),
            "~/Dev/wisp · (main)",
            "the state line is the strip's top row: {:?}",
            rows[22]
        );
        assert!(
            rows[23].contains("openai/gpt-4o"),
            "the live pair stays rightmost on the strip's bottom row: {:?}",
            rows[23]
        );
    }

    #[test]
    fn context_gauge_uses_warning_and_error_roles_at_usage_thresholds() {
        let roles = Roles::defaults();
        let style = roles.status_strip.resolve(Style::default());
        for (used, expected) in [
            (700, style),
            (701, roles.cancelled.resolve(style)),
            (900, roles.cancelled.resolve(style)),
            (901, roles.error.resolve(style)),
        ] {
            let mut view = SessionView::new();
            let state = StripState {
                folder: "project".into(),
                context_used: used,
                context_window: Some(1000),
                ..StripState::default()
            };
            assert_eq!(state.line_fit_with_context(7), ("project".into(), None));
            view.set_status(StatusSnapshot {
                model: "test".into(),
                state,
                ..StatusSnapshot::default()
            });
            let buffer = draw_with(&view, &roles);
            assert_eq!(buffer[(0, 22)].style().fg, style.fg);
            assert_eq!(buffer[(10, 22)].style().fg, expected.fg, "{used} tokens");
        }
    }

    /// Draw with an explicit role table: `draw_view` bakes in the
    /// defaults, and a role test needs both sides of the comparison.
    fn draw_with(view: &SessionView, roles: &Roles) -> Buffer {
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).expect("test terminal opens");
        terminal
            .draw(|frame| {
                draw_in(
                    frame,
                    view,
                    Rect {
                        x: 0,
                        y: 0,
                        width: 80,
                        height: 24,
                    },
                    roles,
                );
            })
            .expect("frame draws");
        terminal.backend().buffer().clone()
    }

    /// A spec no default resembles (white on black, every modifier):
    /// resolving it over any base yields cells the default draw lacks,
    /// so a buffer that does not change proves the role is never read.
    fn loud() -> StyleSpec {
        StyleSpec {
            bold: Some(true),
            italic: Some(true),
            dim: Some(true),
            underline: Some(true),
            reverse: Some(true),
            fg: Some(NamedColor::White),
            bg: Some(NamedColor::Black),
        }
    }

    /// Whether overriding one role repaints the frame. Same view,
    /// same geometry, one field changed: identical buffers mean the
    /// renderer never consults that role.
    fn role_repaints(view: &SessionView, tweak: impl FnOnce(&mut Roles)) -> bool {
        let plain = draw_with(view, &Roles::defaults());
        let mut roles = Roles::defaults();
        tweak(&mut roles);
        plain != draw_with(view, &roles)
    }

    /// Every named role repaints the frame it styles — fourteen
    /// surfaces, fourteen overrides, fourteen diffs. This is the test
    /// the role table's existence claim rests on: `defaults()` proving
    /// the fields exist is necessary and not sufficient.
    #[test]
    fn every_role_repaints_the_frame_it_styles() {
        let mut turn = view_with_a_turn();
        turn.push_system("disk cache warmed");
        assert!(
            role_repaints(&turn, |roles| roles.assistant = loud()),
            "the assistant role paints assistant rows"
        );
        assert!(
            role_repaints(&turn, |roles| roles.user = loud()),
            "the user role paints user rows"
        );
        assert!(
            role_repaints(&turn, |roles| roles.system = loud()),
            "the system role paints system rows"
        );

        let mut error_view = SessionView::new();
        error_view.show_error("tool execution failed");
        assert!(
            role_repaints(&error_view, |roles| roles.error = loud()),
            "the error role paints the error banner"
        );
        // The generic banner is the base layer under the variant
        // tint: overriding it alone must still repaint the strip.
        assert!(
            role_repaints(&error_view, |roles| roles.banner = loud()),
            "the banner role is the base layer of the banner region"
        );

        let mut cancelled_view = SessionView::new();
        cancelled_view.show_cancelled("operator stopped it");
        assert!(
            role_repaints(&cancelled_view, |roles| roles.cancelled = loud()),
            "the cancelled role paints the cancelled banner"
        );

        let mut running = SessionView::new();
        running.set_tool("bash", ToolStatus::Running);
        assert!(
            role_repaints(&running, |roles| roles.tool_running = loud()),
            "the tool_running role paints a running row"
        );
        let mut done = SessionView::new();
        done.set_tool("bash", ToolStatus::Done);
        assert!(
            role_repaints(&done, |roles| roles.tool_done = loud()),
            "the tool_done role paints a finished row"
        );
        let mut failed = SessionView::new();
        failed.set_tool("bash", ToolStatus::Failed);
        assert!(
            role_repaints(&failed, |roles| roles.tool_failed = loud()),
            "the tool_failed role paints a failed row"
        );

        let mut approval = SessionView::new();
        approval.show_permission("shell", "rm -rf /tmp/x", true, true);
        assert!(
            role_repaints(&approval, |roles| roles.approval_prompt = loud()),
            "the approval_prompt role paints the permission hint"
        );

        let mut status = SessionView::new();
        status.set_status(StatusSnapshot {
            loadout: "coding".into(),
            provider: "loopback".into(),
            model: "smoke".into(),
            trust: "undecided".into(),
            policy: "ask".into(),
            phase: "run".into(),
            status: "idle".into(),
            hints: String::new(),
            ..StatusSnapshot::default()
        });
        assert!(
            role_repaints(&status, |roles| roles.status_strip = loud()),
            "the status_strip role paints the status strip"
        );
        let text = text_of(&draw_with(&status, &Roles::defaults()));
        // The strip is capped to the priority subset (model, policy,
        // trust) regardless of width, so loadout and the phase word are
        // absent here — they live on `/status` instead. The live pair
        // is rightmost, as pi's footer is.
        assert!(
            text.contains("policy ask") && text.contains("loopback/smoke"),
            "the strip shows the snapshot's own capped line, with the live pair: {text}"
        );

        let mut palette = SessionView::new();
        palette.set_palette_commands(palette_commands());
        palette.palette_mut().open();
        assert!(
            role_repaints(&palette, |roles| roles.palette_current = loud()),
            "the palette_current role paints the selected row"
        );
        assert!(
            role_repaints(&palette, |roles| roles.palette_foreign = loud()),
            "the palette_foreign role paints the unselected rows"
        );

        // The destructive mark only fires in the model picker, on the
        // entry whose `destructive` field is set — the producer the
        // previous check (`argument_hint == "destructive"`) had no
        // partner for. The producer is a future feature; this
        // fixture pins the renderer reads the right field.
        let mut models = SessionView::new();
        models.palette_mut().open_models(vec![
            PaletteCommand::new("doom", "", "lab", "lab", "model", "cached", true),
            PaletteCommand::new("safe", "", "lab", "lab", "model", "cached", false),
        ]);
        assert!(
            role_repaints(&models, |roles| roles.palette_destructive = loud()),
            "the palette_destructive role paints the destructive model row"
        );
    }

    /// The operator's message is a block, not a tag: the row is filled
    /// to the right margin, so a long message is a region the operator
    /// can pick out by its shape rather than by reading the tag on its
    /// first row. The assistant's row stays plain — a pad in the
    /// terminal's own colours is a pad.
    #[test]
    fn the_operator_message_is_a_block_and_the_assistants_row_is_not() {
        let mut view = SessionView::new();
        view.push_user("a pasted file");
        view.begin_assistant();
        view.append_chunk("the answer");
        let buffer = draw_view(&view, 80, 24);
        let user = row_with(&buffer, "you: a pasted file");
        let assistant = row_with(&buffer, "wisp: the answer");

        // The operator's row is filled to the last column: the block
        // reaches the margin, so the region is the shape of the whole
        // row and not the length of the message.
        let filled = (0..buffer.area.width)
            .filter(|x| buffer[(*x, user)].style().bg == Some(Color::Black))
            .count();
        assert_eq!(
            filled,
            usize::from(buffer.area.width),
            "the operator's row is filled to the margin: {filled} of {} cells",
            buffer.area.width
        );
        // The assistant's row paints no field at all: it ends where its
        // text ends, and the space after it is the terminal's own.
        // "No field" means no background the terminal did not start
        // with — the buffer's own ground is `reset`, and a row that
        // kept it is a row that painted nothing.
        let painted = (0..buffer.area.width)
            .filter(|x| {
                buffer[(*x, assistant)]
                    .style()
                    .bg
                    .is_some_and(|bg| bg != Color::Reset)
            })
            .count();
        assert_eq!(
            painted, 0,
            "the assistant's row paints no field: {painted} cells carry one"
        );
    }

    /// A terminal with no colour at all: every slot of every role is
    /// the terminal's own default, and the only things left are the
    /// attributes.
    ///
    /// The operator's role keeps the weight and takes the reversal,
    /// which is the shape a monochrome terminal can still show — a
    /// background is a colour, and this table has none.
    fn monochrome_roles() -> Roles {
        let blank = StyleSpec {
            fg: Some(NamedColor::Reset),
            bg: Some(NamedColor::Reset),
            ..StyleSpec::blank()
        };
        let mut roles = Roles::defaults();
        roles.assistant = blank.clone();
        roles.user = StyleSpec {
            bold: Some(true),
            reverse: Some(true),
            ..blank.clone()
        };
        roles.system = blank.clone();
        roles.error = blank.clone();
        roles.cancelled = blank.clone();
        roles.tool_running = blank.clone();
        roles.tool_done = blank.clone();
        roles.tool_failed = blank.clone();
        roles.call = blank.clone();
        roles.approval_prompt = blank.clone();
        roles.status_strip = blank.clone();
        roles.palette_current = blank.clone();
        roles.palette_destructive = blank.clone();
        roles.palette_foreign = blank.clone();
        roles.banner = blank;
        roles
    }

    /// The two roles are told apart with no colour anywhere: the
    /// operator's message is a reversed band that reaches the margin,
    /// the assistant's row is plain. A frame that only told them apart
    /// by hue would show two identical rows here.
    #[test]
    fn the_two_roles_differ_without_a_colour() {
        let mut view = SessionView::new();
        view.push_user("a pasted file");
        view.begin_assistant();
        view.append_chunk("the answer");
        let buffer = draw_with(&view, &monochrome_roles());
        let user = row_with(&buffer, "you: a pasted file");
        let assistant = row_with(&buffer, "wisp: the answer");

        // No cell carries a colour: the whole table is the terminal's
        // own defaults, so anything that tells the rows apart is an
        // attribute.
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                let style = buffer[(x, y)].style();
                assert!(
                    style.fg.is_none_or(|fg| fg == Color::Reset)
                        && style.bg.is_none_or(|bg| bg == Color::Reset),
                    "row {y} column {x} carries a colour: {style:?}"
                );
            }
        }

        assert!(
            row_has(&buffer, user, Modifier::REVERSED),
            "the operator's row is reversed: a shape, not a hue"
        );
        assert!(
            !row_has(&buffer, assistant, Modifier::REVERSED),
            "the assistant's row is not reversed"
        );
        assert!(
            row_has(&buffer, user, Modifier::BOLD),
            "the operator's row keeps its weight"
        );
        assert!(
            !row_has(&buffer, assistant, Modifier::BOLD),
            "the assistant's row carries no weight"
        );
        // And the shape: the operator's row is a band to the margin,
        // the assistant's ends with its text.
        let band = (0..buffer.area.width)
            .filter(|x| {
                buffer[(*x, user)]
                    .style()
                    .add_modifier
                    .contains(Modifier::REVERSED)
            })
            .count();
        assert_eq!(
            band,
            usize::from(buffer.area.width),
            "the operator's row is a band to the margin: {band} of {} cells",
            buffer.area.width
        );
        let plain = (0..buffer.area.width)
            .filter(|x| {
                buffer[(*x, assistant)]
                    .style()
                    .add_modifier
                    .contains(Modifier::REVERSED)
            })
            .count();
        assert_eq!(plain, 0, "the assistant's row is not a band");
    }

    #[test]
    fn a_quiet_view_draws_no_strip_no_banner_and_no_approval() {
        let text = text_of(&draw_view(&SessionView::new(), 80, 24));
        assert!(!text.contains("y allow"), "no approval row: {text}");
        assert!(!text.contains("error:"), "no banner row: {text}");
        assert!(!text.contains("pending"), "no tool strip: {text}");
    }

    #[test]
    fn streaming_extends_the_last_row_and_never_rewrites_earlier_ones() {
        let mut view = view_with_a_turn();
        // One full exchange, then a second answer streams in chunks.
        view.push_user("second question");
        view.begin_assistant();
        view.append_chunk("one ");
        let before = text_of(&draw_view(&view, 80, 24));
        let before_rows: Vec<String> = before.lines().map(str::to_string).collect();

        view.append_chunk("two ");
        let during = text_of(&draw_view(&view, 80, 24));
        assert!(
            during.contains("wisp: one two"),
            "chunks extend the streaming line: {during}"
        );
        let during_rows: Vec<String> = during.lines().map(str::to_string).collect();
        for (index, earlier) in before_rows.iter().enumerate() {
            let later = during_rows.get(index).cloned().unwrap_or_default();
            if !earlier.contains("wisp: one ") {
                assert_eq!(
                    *earlier, later,
                    "row {index} was rewritten by a later chunk"
                );
            }
        }
        assert!(
            before.contains("wisp: one") && during.contains("wisp: one two"),
            "the earlier answer is still there after the stream grows"
        );
    }

    /// A transcript longer than its region shows the *newest* rows, in
    /// chronological order, with a wrapped line's own rows kept
    /// together and in sequence.
    ///
    /// This is the bug the terminal made visible: the transcript holds
    /// the project-docs blob, so on a short window the region was filled
    /// with the oldest rows, the newest answer was pushed off the top,
    /// and every wrapped line appeared tail-first — a line's last row
    /// above its own first row. Pinning oldest-first within the window
    /// and newest-first at the window's bottom is the whole contract.
    #[test]
    fn an_overflowing_transcript_shows_the_newest_rows_in_order() {
        // Five rows of content, a four-row window.
        let mut view = SessionView::new();
        view.push_user("oldest question");
        view.push_user("alpha beta gamma delta epsilon zeta eta theta iota kappa");
        view.push_user("newest question");
        view.begin_assistant();
        view.append_chunk("the newest answer");

        let buffer = draw_view(&view, 40, 7);
        let text = text_of(&buffer);
        // The composer box grows to fit a wrapped hint, so the transcript
        // window is whatever is left of it. Deriving the height from the
        // same `regions` the frame uses keeps this fixture honest when the
        // hint's wrap width changes instead of pinning a row count.
        let input_rows = usize::from(crate::layout::regions(buffer.area, &view).input.height);
        let rows: Vec<String> = text
            .lines()
            .take(usize::from(buffer.area.height) - input_rows)
            .map(|row| without_chrome_column(row, 40))
            .filter(|row| !row.is_empty())
            .collect();

        assert_eq!(
            rows,
            vec![
                // The scrollbar owns the last column: on an exactly-full
                // row it takes a text cell. This row is that case.
                "you: alpha beta gamma delta epsilon zet".to_string(),
                "eta theta iota kappa".to_string(),
                "you: newest question".to_string(),
                "wisp: the newest answer".to_string(),
            ],
            "the window fills with the newest rows, oldest-first, and a wrapped \
             line's rows stay in sequence"
        );
        assert!(
            !text.contains("oldest question"),
            "and the oldest row is what falls off, not the answer being waited for"
        );
    }

    /// Scrolling moves the window up, one row at a time, the top of the
    /// history is reachable, and an offset past the top stays at the top
    /// instead of blanking the window.
    ///
    /// The fixture is fitted the way the loop fits the real view, so the
    /// offsets here are positions inside a history the drawing has, not
    /// requests a renderer has to interpret.
    #[test]
    fn scrolling_moves_the_window_over_the_same_history() {
        fn scrolled(rows_up: u16) -> SessionView {
            let mut view = SessionView::new();
            view.push_user("oldest question");
            view.push_system("alpha beta gamma delta epsilon zeta eta theta iota kappa");
            view.push_user("middle question");
            view.push_system("another long system line about nothing much at all");
            view.push_user("newest question");
            view.begin_assistant();
            view.append_chunk("the newest answer");
            fitted(&mut view, 40, 7);
            view.scroll_up(rows_up);
            view
        }
        fn rows(view: &SessionView) -> Vec<String> {
            let buffer = draw_view(view, 40, 7);
            // The composer grows to fit the wrapped hint, so the window is
            // the frame minus the real input height.
            let input_rows = usize::from(crate::layout::regions(buffer.area, view).input.height);
            // The scrollbar owns the last column: drop it so this
            // windowing fixture asserts rows, not chrome (the scrollbar
            // has its own tests and golden).
            text_of(&buffer)
                .lines()
                .take(usize::from(buffer.area.height) - input_rows)
                .map(|row| without_chrome_column(row, 40))
                .filter(|row| !row.is_empty())
                .filter(|row| !row.starts_with('\u{250c}'))
                .collect()
        }

        let bottom = rows(&scrolled(0));
        assert_eq!(
            bottom.last().map(String::as_str),
            Some("wisp: the newest answer")
        );
        assert!(
            !bottom.iter().any(|row| row.contains("oldest")),
            "unstuck, the oldest rows are off screen"
        );

        let one_up = rows(&scrolled(1));
        assert_eq!(one_up.len(), 4, "the window stays full");
        assert_eq!(
            one_up[1..],
            bottom[..bottom.len() - 1].to_vec(),
            "one row up drops the newest row and keeps everything else"
        );
        assert!(
            one_up[0].contains("middle"),
            "and the row above the window scrolls in: {one_up:?}"
        );

        let mut top = scrolled(1);
        top.scroll_to_top();
        let at_top = rows(&top);
        assert_eq!(
            at_top.first().map(String::as_str),
            Some("you: oldest question"),
            "Home/`g` reaches the oldest row: {at_top:?}"
        );
        assert_eq!(
            at_top.len(),
            4,
            "and the window is full, not blanked: {at_top:?}"
        );
        assert!(
            !at_top.iter().any(|row| row.contains("newest answer")),
            "with nothing from below the fold leaking in"
        );

        assert_eq!(
            rows(&scrolled(9_000)),
            at_top,
            "a scroll the history cannot satisfy is the top, not an empty window"
        );

        let mut stuck_again = scrolled(3);
        stuck_again.stick_to_bottom();
        assert_eq!(
            rows(&stuck_again),
            bottom,
            "End/`G` returns to the newest row"
        );
    }

    /// A newest line longer than the window is pinned by its *last*
    /// rows, and scrolling moves into the ones above it.
    ///
    /// This is the case where the window used to be unwindowed: it took
    /// a long entry's first rows, so a streaming answer's newest text —
    /// the part the operator is waiting for — was off screen, and there
    /// was nothing above the window for `Up` to scroll into. The
    /// transcript's last rows are what the window shows, which is what
    /// "pinned to the latest line" means.
    #[test]
    fn a_newest_line_longer_than_the_window_shows_its_last_rows() {
        fn long_answer() -> SessionView {
            let mut view = SessionView::new();
            view.push_user("the question");
            view.begin_assistant();
            for index in 1..=12 {
                let newline = if index == 12 { "" } else { "\n" };
                view.append_chunk(&format!("row {index} of a long answer{newline}"));
            }
            fitted(&mut view, 40, 6);
            view
        }
        fn rows(view: &SessionView) -> Vec<String> {
            let buffer = draw_view(view, 40, 6);
            let input_rows = usize::from(crate::layout::regions(buffer.area, view).input.height);
            // The scrollbar owns the last column: drop it so this
            // windowing fixture asserts rows, not chrome.
            text_of(&buffer)
                .lines()
                .take(usize::from(buffer.area.height) - input_rows)
                .map(|row| without_chrome_column(row, 40))
                .filter(|row| !row.is_empty())
                .filter(|row| !row.starts_with('\u{250c}'))
                .collect()
        }

        assert_eq!(
            rows(&long_answer()),
            vec![
                "row 10 of a long answer".to_string(),
                "row 11 of a long answer".to_string(),
                "row 12 of a long answer".to_string(),
            ],
            "the newest rows are on screen, not the first ones — and a \
             continuation row carries no tag, because the tag is on the \
             line's own first row"
        );

        let mut scrolled = long_answer();
        scrolled.scroll_up(2);
        assert_eq!(
            rows(&scrolled),
            vec![
                "row 8 of a long answer".to_string(),
                "row 9 of a long answer".to_string(),
                "row 10 of a long answer".to_string(),
            ],
            "two rows up moves two rows earlier in the same long line"
        );

        // The top of that long line, and no further: the question is the
        // only row above it.
        let mut top = long_answer();
        top.scroll_to_top();
        assert_eq!(
            rows(&top),
            vec![
                "you: the question".to_string(),
                "wisp: row 1 of a long answer".to_string(),
                "row 2 of a long answer".to_string(),
            ],
            "Home reaches the beginning of the transcript"
        );
    }

    /// A tagged line that outgrows the window wraps instead of losing
    /// its tail.
    ///
    /// The role tag occupies columns on the first row, so the text's
    /// first row is narrower than the window. Laying it out at the full
    /// width and prepending the tag afterwards fits, passes every
    /// order-and-tag assertion, and silently drops the rest of the
    /// line — which is exactly what happened on a real terminal before
    /// this test existed.
    #[test]
    fn a_long_tagged_line_keeps_every_word_it_was_given() {
        let mut view = SessionView::new();
        let words: Vec<String> = (0..40).map(|index| format!("w{index}")).collect();
        view.push_user(&words.join(" "));
        let buffer = draw_view(&view, 24, 12);
        let text = text_of(&buffer);
        let rendered: String = text
            .lines()
            .map(|row| row.trim_end())
            .collect::<Vec<&str>>()
            .join(" ");
        for word in &words {
            assert!(
                rendered.contains(word.as_str()),
                "{word} was dropped by the wrap: {text}"
            );
        }
        // And the tag is still on the first row, with the narrower text.
        assert!(text.contains("you: w0 w1"), "tagged first row: {text}");
        assert!(
            text.lines().all(|row| row.chars().count() <= 24),
            "no row is laid out wider than the window: {text}"
        );
    }

    #[test]
    fn a_degenerate_area_draws_nothing_and_does_not_panic() {
        for (width, height) in [(0u16, 0u16), (1, 0), (0, 24), (1, 1), (2, 3), (80, 2)] {
            let buffer = draw_view(&view_with_a_turn(), width, height);
            assert_eq!(buffer.area.width, width);
            assert_eq!(buffer.area.height, height);
        }
        // The same sizes carrying text that actually overflows them. The
        // fixture above is short, which is why a zero-width frame with a
        // long unbroken token panicked on a real pty before any test
        // reached it.
        let mut view = view_with_a_turn();
        view.push_system("a-very-long-unbroken-token /home/dev/wisp/crates/tuilib/src/layout.rs");
        for (width, height) in [(0u16, 0u16), (1, 1), (1, 24), (2, 3)] {
            let buffer = draw_view(&view, width, height);
            assert_eq!(buffer.area.height, height);
        }
    }

    #[test]
    fn wrapped_lines_keep_their_words_and_their_width() {
        let rows = wrap("alpha beta gamma delta", 11);
        assert_eq!(rows.len(), 2, "four words at 11 columns: {rows:?}");
        assert_eq!(joined(&rows[0]), "alpha beta");
        assert_eq!(joined(&rows[1]), "gamma delta");
        // At 10 columns the same text needs a third row.
        let rows = wrap("alpha beta gamma delta", 10);
        assert_eq!(rows.len(), 3);
        assert_eq!(joined(&rows[2]), "delta");
        // A long single word is broken, not dropped.
        let rows = wrap("abcdefghijklmnop", 8);
        assert_eq!(rows.len(), 2);
        assert_eq!(joined(&rows[0]), "abcdefgh");
        assert_eq!(joined(&rows[1]), "ijklmnop");
    }

    /// A window that got wider after the measurement shows the top, not
    /// nothing.
    ///
    /// The view clamps its own offsets to the rows the last frame had, so
    /// an offset can only outrun the drawing when the geometry changed
    /// after it was measured — a wider terminal wraps fewer rows, so the
    /// history is shorter than the bound the view still holds. The
    /// renderer counts the rows again for exactly that case: the top of
    /// the shorter history, not an empty region.
    #[test]
    fn a_wider_window_after_the_measurement_shows_the_top() {
        fn measured_narrow() -> SessionView {
            let mut view = SessionView::new();
            for index in 1..=8 {
                view.push_user(&format!("question {index} with a longer tail of words"));
                view.push_system(&format!("answer {index} with a longer tail of words"));
            }
            // Measured in a narrow window, where these lines wrap into far
            // more rows than they will in a wide one.
            fitted(&mut view, 20, 9);
            view.scroll_to_top();
            view
        }
        fn rows(view: &SessionView, width: u16) -> Vec<String> {
            let buffer = draw_view(view, width, 9);
            let input_rows = usize::from(crate::layout::regions(buffer.area, view).input.height);
            text_of(&buffer)
                .lines()
                .take(usize::from(buffer.area.height) - input_rows)
                .map(|row| row.trim_end().to_string())
                .collect()
        }

        let narrow = measured_narrow();
        let bound = narrow.scroll_offset();
        assert!(
            bound > 6,
            "the narrow window had rows to scroll back: {bound}"
        );

        // The same view, drawn wider: fewer rows above the window than the
        // offset claims.
        let wide = rows(&narrow, 80);
        assert_eq!(
            wide.iter().filter(|row| !row.is_empty()).count(),
            6,
            "the wider window still shows a full transcript: {wide:?}"
        );
        assert!(
            !wide.iter().any(|row| row.trim().is_empty()),
            "with no row left blank by an offset past the top: {wide:?}"
        );

        // And the top is the same window whether or not the view's bound
        // has caught up yet.
        let mut caught_up = measured_narrow();
        fitted(&mut caught_up, 80, 9);
        caught_up.scroll_to_top();
        assert_eq!(rows(&caught_up, 80), wide, "the top is the top");
    }

    /// From the top, the keys that go back down the history work.
    ///
    /// `Home` used to be a request no view could answer — an offset only
    /// the renderer interpreted — so `Down` and `PageDown` subtracted
    /// from a number far above the history: the frame never changed while
    /// every press claimed it had, and only `End` could recover. The
    /// view now knows how far the history reaches (`set_max_scroll`),
    /// and this is what that buys — one row down is one row down, in
    /// pixels, and a downward key at the newest row says it has nothing
    /// to draw.
    #[test]
    fn from_the_top_the_downward_keys_move_the_window() {
        fn history() -> SessionView {
            let mut view = SessionView::new();
            for index in 1..=6 {
                view.push_user(&format!("question {index}"));
                view.push_system(&format!("answer {index} with a second row of it"));
            }
            fitted(&mut view, 40, 9);
            view
        }
        fn rows(view: &SessionView) -> Vec<String> {
            let buffer = draw_view(view, 40, 9);
            let input_rows = usize::from(crate::layout::regions(buffer.area, view).input.height);
            // The scrollbar owns the last column: drop it so this
            // windowing fixture asserts rows, not chrome. These rows
            // are padded, so nothing of the text is lost with it.
            text_of(&buffer)
                .lines()
                .take(usize::from(buffer.area.height) - input_rows)
                .map(|row| without_chrome_column(row, 40))
                .collect()
        }

        let bottom = history();
        assert_eq!(bottom.max_scroll(), 6, "six rows above the window");
        let at_top = {
            let mut view = history();
            view.handle_key(InputKey::Home);
            assert_eq!(view.scroll_offset(), 6, "`Home` is the top of it");
            view
        };
        assert_eq!(
            rows(&at_top).first().map(String::as_str),
            Some("you: question 1"),
            "and the top is the oldest row: {:?}",
            rows(&at_top)
        );

        let one_down = {
            let mut view = history();
            view.handle_key(InputKey::Home);
            // The render is what this test is checking; the keymap
            // is upstream. Under T05 the arrow keys browse history
            // rather than scroll the transcript, but the render's
            // answer to "one row down" is the same either way, so
            // the view's own scroll helper is the honest call here
            // — the test is asking the render, not the keymap.
            view.scroll_down(1);
            assert_eq!(
                view.scroll_offset(),
                5,
                "one row down from the top is one row down"
            );
            view
        };
        let (top_rows, down_rows) = (rows(&at_top), rows(&one_down));
        assert_eq!(
            down_rows[..top_rows.len() - 1],
            top_rows[1..],
            "the window moves down exactly one row: {down_rows:?}"
        );
        assert_ne!(
            down_rows[top_rows.len() - 1],
            top_rows[top_rows.len() - 1],
            "and the row below the old window scrolls in behind it"
        );

        let page_down = {
            let mut view = history();
            view.handle_key(InputKey::Home);
            view.handle_key(InputKey::PageDown);
            assert_eq!(
                view.scroll_offset(),
                0,
                "a page down from the top reaches the newest rows"
            );
            view
        };
        assert_eq!(rows(&page_down), rows(&bottom));

        let mut spent = history();
        spent.handle_key(InputKey::Home);
        // T05: `Down` is the history-recall key, so a transcript
        // scroll uses the view's own scroll helper. The render is
        // what this test is checking; the keymap is upstream.
        for _ in 0..6 {
            spent.scroll_down(1);
        }
        assert_eq!(spent.scroll_offset(), 0, "six presses reach the bottom");
        spent.scroll_down(1);
        assert_eq!(
            spent.scroll_offset(),
            0,
            "and one more says there is nothing to draw"
        );
        spent.handle_key(InputKey::PageDown);
        assert_eq!(
            spent.scroll_offset(),
            0,
            "a whole page below the newest row, too"
        );
        // T05: `Up` is the history-recall key, so a transcript
        // scroll uses the view's own scroll helper. The render is
        // what this test is checking; the keymap is upstream.
        spent.scroll_up(1);
        assert_eq!(spent.scroll_offset(), 1);
    }

    /// One composer frame with `draft` in it and the caret `caret` chars
    /// from its start: the buffer, the cell drawn as the caret, where the
    /// terminal cursor went, and the draft's column zero.
    fn composer(draft: &str, caret: usize) -> (Buffer, (usize, usize), (usize, usize), usize) {
        composer_in(draft, caret, 20, 9)
    }

    /// [`composer`] in a window of the given size, for the cases where the
    /// window is what makes the case — a full row, a narrow composer.
    fn composer_in(
        draft: &str,
        caret: usize,
        width: u16,
        height: u16,
    ) -> (Buffer, (usize, usize), (usize, usize), usize) {
        let mut view = SessionView::new();
        view.push_user("a question");
        for character in draft.chars() {
            view.insert_char(character);
        }
        // The caret starts at the end of what was typed; walk it back
        // through the keys the operator uses.
        for _ in 0..draft.chars().count().saturating_sub(caret) {
            assert!(view.handle_key(InputKey::Left), "`Left` moves the caret");
        }
        assert_eq!(view.cursor(), caret, "the view's caret is a char index");

        let area = Rect {
            x: 0,
            y: 0,
            width,
            height,
        };
        let input = regions(area, &view).input;
        let backend = TestBackend::new(area.width, area.height);
        let mut terminal = Terminal::new(backend).expect("test terminal opens");
        terminal
            .draw(|frame| {
                draw_in(frame, &view, area, &Roles::defaults());
            })
            .expect("frame draws");
        let position = terminal
            .get_cursor_position()
            .expect("the terminal reports where it drew the cursor");
        let buffer = terminal.backend().buffer().clone();
        let mut marked = None;
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                if buffer[(x, y)].modifier.contains(Modifier::REVERSED) {
                    marked = Some((usize::from(y), usize::from(x)));
                }
            }
        }
        (
            buffer,
            marked.expect("a caret is drawn in the composer"),
            (usize::from(position.y), usize::from(position.x)),
            usize::from(input.x) + 1,
        )
    }

    /// An empty composer teaches its two gestures instead of showing a
    /// blank box; the first keystroke replaces the hint with the draft.
    /// The hint is chrome — it never journals, submits, or exports —
    /// so this asserts screen text, not view lines.
    #[test]
    fn the_empty_composer_shows_its_hint() {
        let view = SessionView::new();
        assert_eq!(
            view.composer_hint(),
            Some("Ask anything…  ·  / for commands  ·  Enter to send"),
            "the hint carries the friendly prompt and the two gestures"
        );
        let text = text_of(&draw_with(&view, &Roles::defaults()));
        assert!(
            text.contains("Ask anything"),
            "the friendly prompt is on screen: {text:?}"
        );
        assert!(
            text.contains("/ for commands"),
            "the slash-gesture hint is on screen: {text:?}"
        );
        assert!(
            text.contains("Enter to send"),
            "the Enter-gesture hint is on screen: {text:?}"
        );

        let mut typed = SessionView::new();
        typed.insert_char('h');
        assert_eq!(typed.composer_hint(), None);
        let text = text_of(&draw_with(&typed, &Roles::defaults()));
        assert!(
            !text.contains("/ for commands"),
            "draft replaces the hint: {text:?}"
        );
    }

    /// The composer draws a caret where the operator is typing, in
    /// display columns.
    ///
    /// Wide, combining and ASCII characters in one draft, because that is
    /// where a column goes wrong: a char index is not a column. A
    /// two-column glyph advances the caret two columns and a combining
    /// mark advances it none, so counting characters puts the caret half a
    /// glyph inside 界 and a column past the e of a decomposed é. The
    /// marked cell is the assertion, and the terminal cursor goes to the
    /// same column.
    #[test]
    fn the_composer_draws_the_caret_in_display_columns() {
        // a (1 column) 界 (2) e + U+0301 (1) b (1): 5 columns, 5 chars.
        let draft = "a\u{754c}e\u{301}b";
        assert_eq!(display_width(draft), 5);
        assert_eq!(draft.chars().count(), 5);

        // Five chars over five columns. Caret 4 is between the mark and
        // the `b`, which is the column the `b` occupies: the mark itself
        // is in no cell of its own.
        for (caret, column) in [(0, 0), (1, 1), (2, 3), (3, 4), (4, 4), (5, 5)] {
            let (_buffer, (row, marked_column), cursor, left) = composer(draft, caret);
            assert_eq!(
                marked_column - left,
                column,
                "caret at char {caret} of {draft:?} is display column {column}"
            );
            assert_eq!(
                cursor,
                (row, marked_column),
                "the terminal cursor is there too"
            );
        }

        // The mark over the `e` survives being drawn: a caret is a block
        // on a cell, not a re-spelling of the character. ratatui drops
        // zero-width graphemes, so a row built one span per character
        // would erase it.
        let (buffer, (row, column), _, left) = composer(draft, 5);
        let row_text: String = (0..20)
            .map(|x| buffer[(x, u16::try_from(row).expect("a small row"))].symbol())
            .collect();
        assert!(
            row_text.contains('\u{301}'),
            "the combining mark is still drawn: {row_text:?}"
        );
        assert_eq!(column - left, 5, "the caret at the end is after the draft");

        // An empty draft has a caret too: the operator has to be able to
        // see where the first character will land.
        let (_, (row, column), cursor, left) = composer("", 0);
        assert_eq!((row, column), (row, left));
        assert_eq!(cursor, (row, column));
    }

    /// A draft that wraps puts its caret on the row its text is on.
    ///
    /// The composer grows with the draft, so a caret can be on its second
    /// or third row. Putting it on the first row looks like a wrapped
    /// draft that is not: the text is there, the caret is elsewhere, and
    /// the next character lands elsewhere again.
    #[test]
    fn a_wrapped_draft_puts_its_caret_on_its_own_row() {
        // 18 columns of text is "one two three four" — which is 18
        // characters too, since every glyph here is one column wide.
        let words = "one two three four five six seven";
        let first_row_chars = "one two three four".chars().count();
        assert_eq!(first_row_chars, 18);
        let (at_edge_buffer, at_edge, at_edge_cursor, left) = composer(words, first_row_chars - 1);
        let (second_buffer, on_second, on_second_cursor, _) = composer(words, first_row_chars + 1);

        assert_eq!(
            at_edge.1,
            left + 17,
            "at the last character of the first wrapped row — which fills the \
             18-column inner width, so its last cell is the caret's"
        );
        let row_text: String = (0..20)
            .map(|x| {
                String::from(
                    at_edge_buffer[(x, u16::try_from(at_edge.0).expect("a small row"))].symbol(),
                )
            })
            .collect();
        assert!(
            row_text.contains("four"),
            "and that row holds the first four words: {row_text:?}"
        );
        // The space at the break is in no row: it is where the break
        // happened, not a cell anything is drawn in. A caret there and a
        // caret before the next character are the same place, and that
        // place is the start of the row that draws the character after.
        for (caret, why) in [
            (first_row_chars, "the break's own space"),
            (first_row_chars + 1, "before the `f` of `five`"),
        ] {
            let (_, (row, column), _, _) = composer(words, caret);
            assert_eq!(row, at_edge.0 + 1, "{why}: on the second row");
            assert_eq!(column, left, "{why}: at that row's start");
        }
        let second_row_text: String = (0..20)
            .map(|x| {
                String::from(
                    second_buffer[(x, u16::try_from(on_second.0).expect("a small row"))].symbol(),
                )
            })
            .collect();
        assert!(
            second_row_text.contains("five"),
            "and that row is the rest of the draft: {second_row_text:?}"
        );
        assert_eq!(
            at_edge_cursor, at_edge,
            "the terminal cursor on the first row"
        );
        assert_eq!(on_second_cursor, on_second, "and on the second");
    }

    /// A caret at the end of a full row of wide glyphs lands on a
    /// glyph, not on the blank half of one.
    ///
    /// The window's last column is not automatically a caret's cell. A
    /// two-column glyph occupies two cells and the second of them is
    /// blank and skipped by the draw, so a caret clamped to the last
    /// column lands there — and a block on a skipped cell never reaches
    /// the terminal, which is an invisible caret at the end of a row.
    #[test]
    fn a_full_row_of_wide_glyphs_still_shows_the_caret() {
        let glyph = "\u{754c}";
        // A six-column window has a four-column composer, so two
        // two-column glyphs fill its first row exactly. The caret at the
        // end of that row is past its last column: it names the cell the
        // text does not reach, which a wide glyph's second cell is.
        let full = format!("{glyph}{glyph}");
        let (buffer, (row, column), cursor, left) = composer_in(&full, 2, 6, 9);
        assert_eq!(
            cursor,
            (row, column),
            "the terminal cursor is on the same cell"
        );
        assert_eq!(column - left, 2, "on the last glyph, not past the window");
        let cell = (
            u16::try_from(column).expect("a small column"),
            u16::try_from(row).expect("a small row"),
        );
        assert_eq!(
            buffer[cell].symbol(),
            glyph,
            "and the marked cell holds a glyph, so the block is drawn"
        );

        // A third glyph wraps, and the caret in front of it is on the row
        // that draws it — a caret left at the end of the full row would
        // sit in the cell the wrapped glyph is not in.
        let wrapped = format!("{glyph}{glyph}{glyph}");
        let (buffer, (row, column), _, left) = composer_in(&wrapped, 2, 6, 9);
        assert_eq!(column - left, 0, "in front of the wrapped glyph");
        let cell = (
            u16::try_from(column).expect("a small column"),
            u16::try_from(row).expect("a small row"),
        );
        assert_eq!(buffer[cell].symbol(), glyph);
        let above: String = (0..6)
            .map(|x| {
                String::from(
                    buffer[(
                        x,
                        u16::try_from(row).expect("a small row").saturating_sub(1),
                    )]
                        .symbol(),
                )
            })
            .collect();
        assert_eq!(
            above,
            format!("\u{2502}{glyph} {glyph} \u{2502}"),
            "so it really is on the row below the full one"
        );

        // At the end of the draft the caret is on the blank cell after
        // that glyph: a blank cell is one a terminal can draw, unlike the
        // cell a wide glyph owns.
        let (buffer, (row, column), _, left) = composer_in(&wrapped, 3, 6, 9);
        assert_eq!(column - left, 2, "just past that row's glyph");
        let cell = (
            u16::try_from(column).expect("a small column"),
            u16::try_from(row).expect("a small row"),
        );
        assert_eq!(
            buffer[cell].symbol(),
            " ",
            "which is the cell the next character would occupy"
        );
    }

    /// One composer frame with `draft` typed the way the operator types
    /// it: a `\n` is a `Shift+Enter` through the key path rather than a
    /// poke at the draft, so the fixture drives the handler a keystroke
    /// drives. Returns the buffer, the composer's region, and where the
    /// terminal cursor was put.
    fn composer_typed(draft: &str, width: u16, height: u16) -> (Buffer, Rect, (u16, u16)) {
        let mut view = SessionView::new();
        view.push_user("a question");
        for character in draft.chars() {
            if character == '\n' {
                assert!(
                    view.handle_key(InputKey::ShiftEnter),
                    "Shift+Enter inserts a newline: the frame has to change"
                );
            } else {
                view.insert_char(character);
            }
        }
        let area = Rect {
            x: 0,
            y: 0,
            width,
            height,
        };
        let input = regions(area, &view).input;
        let backend = TestBackend::new(area.width, area.height);
        let mut terminal = Terminal::new(backend).expect("test terminal opens");
        terminal
            .draw(|frame| {
                draw_in(frame, &view, area, &Roles::defaults());
            })
            .expect("frame draws");
        let cursor = terminal
            .get_cursor_position()
            .expect("the cursor is placed");
        (
            terminal.backend().buffer().clone(),
            input,
            (cursor.x, cursor.y),
        )
    }

    /// The text drawn on one row of the composer's body, trailing blanks
    /// trimmed: the blanks past a line are the box's, not the draft's.
    fn drawn_row(buffer: &Buffer, y: u16, input: Rect) -> String {
        let left = input.x.saturating_add(1);
        let right = input.x.saturating_add(input.width).saturating_sub(1);
        (left..right)
            .map(|x| buffer[(x, y)].symbol())
            .collect::<String>()
            .trim_end()
            .to_string()
    }

    /// T05, on the frame: a Shift+Enter newline is a row of its own.
    ///
    /// The model half of the clause lives upstream (`insert_newline`,
    /// and the session fixture that proves it never submits); this is
    /// the other half — a newline the operator typed has to reach the
    /// screen as a line break, because a draft that renders as one long
    /// row is a draft whose shape the operator cannot see. The composer
    /// grows with the draft, so two lines are two body rows, each
    /// starting at its own row's first column.
    #[test]
    fn a_shift_enter_newline_draws_on_its_own_composer_row() {
        let (buffer, input, cursor) = composer_typed("first\nsecond", 20, 9);
        assert_eq!(input.height, 4, "two body rows plus the border");
        assert_eq!(drawn_row(&buffer, input.y + 1, input), "first");
        assert_eq!(drawn_row(&buffer, input.y + 2, input), "second");
        // The caret is where the draft ends: past `second`, on the row
        // that draws it.
        assert_eq!(cursor.1, input.y + 2, "the caret is on the second row");
        assert_eq!(cursor.0, input.x + 1 + 6, "and six columns into it");
    }

    /// T05, under frame pressure: a clipped multi-line draft keeps its
    /// line breaks.
    ///
    /// The clip is a prefix of what was typed, never a rebuild. The
    /// rebuild this pins against joined the draft's words with single
    /// spaces, so under pressure — the smallest box a multi-line draft
    /// ever draws in, with the transcript squeezed to nothing — every
    /// Shift+Enter newline flattened into a space and the last shape the
    /// operator saw of their own draft was not the draft. A prefix
    /// keeps the breaks, and the caret, a char index into the whole
    /// draft, still names a character inside it.
    #[test]
    fn a_clipped_multiline_draft_keeps_its_line_breaks() {
        // Seven one-word lines in a six-row window: the box keeps four
        // body rows, and the clip lands at the end of the fourth.
        let draft = "one\ntwo\nthree\nfour\nfive\nsix\nseven";
        let (buffer, input, cursor) = composer_typed(draft, 20, 6);
        assert_eq!(
            input.height, 6,
            "the box takes every row the window yields, under pressure"
        );
        let rows: Vec<String> = (1..5)
            .map(|row| drawn_row(&buffer, input.y + row, input))
            .collect();
        assert_eq!(
            rows,
            vec!["one", "two", "three", "four"],
            "the first four lines, verbatim"
        );
        // The caret is a char index into the whole draft, and the end of
        // the draft is below the fold: it belongs on the last row the
        // box drew, never past the box onto the transcript.
        assert_eq!(
            cursor.1,
            input.y + 4,
            "the caret is on the last row the box drew"
        );
    }

    /// The block sits on the character the caret index names.
    ///
    /// The caret is an insertion index: it names the character typing
    /// will push along. Reading the column off the row's *words* instead
    /// of the row's *text* covered the wrong character after every word —
    /// `echo hi` at index 4 drew the same cell as index 5, so two
    /// different keystrokes looked like one caret and the block hid the
    /// first character of the next word.
    ///
    /// The one index with no cell of its own is a space the wrap
    /// consumed at a break: nothing draws it, so the caret goes to the
    /// start of the row that draws the character after it. Both are
    /// asserted here, against the rows the engine actually produced.
    #[test]
    fn the_block_is_on_the_character_the_caret_names() {
        for (text, width) in [
            ("echo hi", 20u16),
            ("a界b 界", 20),
            ("go now 界 ok", 20),
            ("hello world", 30),
            ("aa bb cc", 6),
            ("one two three four five", 7),
            ("hello world", 6),
        ] {
            // The composer draws inside its border, so this is the width
            // the engine wraps at.
            let inner = usize::from(width.saturating_sub(2));
            let rows = wrap_row_text(text, inner, inner);
            // Where each row sits in the draft: rows are verbatim slices,
            // so each one is found after the one before it.
            let mut spans: Vec<(usize, usize)> = Vec::new();
            let mut at = 0;
            for row in &rows {
                let byte = text
                    .get(at..)
                    .and_then(|rest| rest.find(row.as_str()))
                    .expect("a row is a slice of the draft");
                let start = text[..at + byte].chars().count();
                spans.push((start, start + row.chars().count()));
                at += byte + row.len();
            }
            for caret in 0..text.chars().count() {
                let (buffer, (row, column), _, left) = composer_in(text, caret, width, 9);
                let cell = (
                    u16::try_from(column).expect("a small column"),
                    u16::try_from(row).expect("a small row"),
                );
                let drawn = spans
                    .iter()
                    .position(|(start, end)| *start <= caret && caret < *end);
                let named = text.chars().nth(caret).expect("an index in the draft");
                match drawn {
                    Some(_index) => assert_eq!(
                        buffer[cell].symbol(),
                        named.to_string(),
                        "caret {caret} of {text:?} at width {width} covers the \
                         character it names, in row {row} {rows:?}"
                    ),
                    None => {
                        let index = spans
                            .iter()
                            .position(|(start, _)| *start > caret)
                            .unwrap_or_else(|| panic!("a caret has a row in {text:?}"));
                        assert_eq!(
                            column, left,
                            "caret {caret} of {text:?} names a space the wrap \
                             consumed, so it is at the start of row {index} {rows:?}"
                        );
                        assert!(
                            named.is_whitespace(),
                            "and only a whitespace character can be consumed by a break: {text:?}"
                        );
                    }
                }
            }
        }
    }

    /// A view with every region occupied and every awkward string in it.
    ///
    /// Degenerate frames only fail on content: a short fixture fits
    /// anywhere, so the case that panics is a window too small for a long
    /// unbroken token, a wide glyph, a decomposed accent, a multi-row
    /// draft, a tool row, a banner and an approval at once.
    fn view_with_everything_drawn() -> SessionView {
        let mut view = SessionView::new();
        view.push_user("what is the build status?");
        view.begin_assistant();
        view.append_chunk("building \u{754c}e\u{301} \u{754c}e\u{301} now");
        view.set_tool("bash", ToolStatus::Running);
        view.set_tool("cargo", ToolStatus::Done);
        view.show_error("one tool call failed");
        view.show_permission("shell", "rm -rf /tmp/x", true, true);
        for character in
            "a draft long enough to wrap onto a second row even in a narrow window".chars()
        {
            view.insert_char(character);
        }
        for _ in 0..40 {
            view.push_system(
                "a-very-long-unbroken-token /home/dev/wisp/crates/tuilib/src/layout.rs",
            );
        }
        view
    }

    /// A frame draws at every named terminal size: no panic, no cell
    /// outside the window, and every row claimed once.
    ///
    /// This is the resize matrix. The layout is already degenerate-safe
    /// and the degenerate draw is already pinned, but "degenerate sizes
    /// do not crash" is not the same claim as "the frame is right at the
    /// sizes a person actually resizes to" — one is the absence of a
    /// failure and the other is the presence of a layout, and only the
    /// second one is what an operator sees after dragging a window edge.
    #[test]
    fn every_named_terminal_size_lays_out_a_whole_frame() {
        let view = view_with_everything_drawn();
        for &(width, height) in NAMED_TERMINAL_SIZES {
            let buffer = draw_view(&view, width, height);
            assert_eq!(
                (buffer.area.width, buffer.area.height),
                (width, height),
                "the frame is the window it was handed at {width}x{height}"
            );

            let area = Rect {
                x: 0,
                y: 0,
                width,
                height,
            };
            let found = regions(area, &view);
            assert_eq!(
                found.rows(),
                height,
                "every row is claimed exactly once at {width}x{height}: {found:?}"
            );
            let all = [
                ("transcript", found.transcript),
                ("tools", found.tools),
                ("permission", found.permission),
                ("banner", found.banner),
                ("input", found.input),
            ];
            for (name, rect) in &all {
                assert!(
                    rect.x + rect.width <= width && rect.y + rect.height <= height,
                    "{name} {rect:?} is inside the {width}x{height} frame"
                );
            }
            for (index, (name, rect)) in all.iter().enumerate() {
                for (other_name, other) in &all[index + 1..] {
                    assert!(
                        !crate::layout::shares_a_cell(*rect, *other),
                        "{name} {rect:?} and {other_name} {other:?} share a cell at \
                         {width}x{height}"
                    );
                }
            }

            // And the drawing agrees with that geometry: a composer with
            // room for its border is *bordered* at the row the layout
            // gave it. This is what catches a frame that is laid out one
            // place and drawn in another — a claim about the cells the
            // window actually has, not about arithmetic the layout
            // repeats about itself.
            if found.input.height >= crate::layout::INPUT_MIN_ROWS && found.input.width > 0 {
                let top = found.input.y;
                let bottom = found.input.y + found.input.height - 1;
                assert!(
                    buffer[(found.input.x, top)].symbol() == "╭",
                    "the composer's top border is drawn at the row the layout gave it, \
                     at {width}x{height}"
                );
                assert!(
                    buffer[(found.input.x, bottom)].symbol() == "╰",
                    "and its bottom border too, at {width}x{height}"
                );
            }
        }
    }

    /// A resize is a sequence of frames, not a set of sizes.
    ///
    /// Every other test here hands the layout one size at a time. That is
    /// not what a window does: it is small, then large, then small again,
    /// and each frame inherits the *view* the last one left behind —
    /// including the viewport height and scroll bound the last frame
    /// measured at its own width. A layout that cached a rectangle, or a
    /// viewport that was never re-measured, would pass every single-size
    /// assertion here and still show a stale frame after a drag.
    #[test]
    fn resizing_through_the_matrix_re_derives_every_frame() {
        let mut view = view_with_everything_drawn();
        // History long enough that the bottom is pinned at every size.
        for index in 0..60 {
            view.push_system(&format!(
                "line {index} of history that has to wrap at every width"
            ));
        }

        // The sizes in the order a window visits them, with the
        // transcript height each one is expected to measure. The expected
        // heights are written out rather than recomputed from the layout,
        // so a measurement that stopped moving fails here.
        //
        // Two sizes are visited *twice*, and that is the point. A layout
        // that carried a rectangle or a viewport from the previous frame
        // draws the same cells every time regardless of size, and a
        // sequence of distinct sizes cannot notice that — the frames all
        // differ, so "no two frames are equal" would pass. Coming back to a
        // size and getting the same frame is what re-derivation means: the
        // second visit has the frames in between behind it and must not
        // show them.
        let sequence: [(u16, u16, u16); 7] = [
            (20, 5, 0),
            (80, 24, 17),
            (13, 7, 0),
            (20, 5, 0),
            (1, 1, 0),
            (80, 24, 17),
            (20, 5, 0),
        ];
        let mut frames: Vec<((u16, u16), String)> = Vec::new();
        for (width, height, transcript_rows) in sequence {
            // Each frame re-measures, exactly as the driver does before it
            // reads a key: the previous frame's geometry is not carried.
            fitted(&mut view, width, height);
            assert_eq!(
                view.viewport_height(),
                transcript_rows,
                "the viewport moved to what {width}x{height} measures"
            );

            let buffer = draw_view(&view, width, height);
            assert_eq!(
                (buffer.area.width, buffer.area.height),
                (width, height),
                "the drawn frame is this size, not the last one"
            );
            let drawn = text_of(&buffer);

            if let Some((_, earlier)) = frames.iter().find(|(size, _)| *size == (width, height)) {
                assert_eq!(
                    earlier, &drawn,
                    "{width}x{height} drawn again after other sizes shows the same cells: \
                     a layout carrying state from the frames between them would not"
                );
            }
            for (size, other) in &frames {
                if *size != (width, height) {
                    assert_ne!(
                        other, &drawn,
                        "a frame at {width}x{height} is not the frame at {size:?}"
                    );
                }
            }
            frames.push(((width, height), drawn));
        }

        // The composer's rows and its caret follow the width: a window
        // too narrow for the draft shows fewer draft rows, and the caret
        // lands on the row that width puts it on.
        let mut draft = view_with_everything_drawn();
        let wide_caret = caret_cell(&mut draft, 80, 24);
        let narrow_caret = caret_cell(&mut draft, 20, 5);
        assert_eq!(
            wide_caret.0, 0,
            "the draft is one row at 80 columns: {wide_caret:?}"
        );
        assert!(
            narrow_caret.0 > wide_caret.0,
            "and the caret is on a later draft row at 20, where the draft wraps: \
             {narrow_caret:?} vs {wide_caret:?}"
        );
    }

    /// Where the composer draws its caret at this size, counted from the
    /// composer's own text area — (draft row, draft column).
    ///
    /// Absolute frame coordinates are not comparable across sizes: the
    /// composer sits at a different `y` in a five-row frame than in a
    /// twenty-four-row one, so a raw row says nothing about which draft
    /// row the caret is on.
    fn caret_cell(view: &mut SessionView, width: u16, height: u16) -> (u16, u16) {
        fitted(view, width, height);
        let buffer = draw_view(view, width, height);
        let input = crate::layout::regions(
            Rect {
                x: 0,
                y: 0,
                width,
                height,
            },
            view,
        )
        .input;
        let mut marked = None;
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                if buffer[(x, y)].modifier.contains(Modifier::REVERSED) {
                    marked = Some((y, x));
                }
            }
        }
        let (y, x) = marked.expect("the composer draws a caret");
        (
            y.saturating_sub(input.y).saturating_sub(1),
            x.saturating_sub(input.x).saturating_sub(1),
        )
    }

    /// The bottom stays the bottom, and the top stays the top, as the
    /// width changes.
    ///
    /// The width decides how many rows the history has, so a resize moves
    /// both ends of the scroll range. The newest line must remain visible
    /// at the bottom after every resize, and an operator parked at the top
    /// must not be left pointing past a history that just got shorter — the
    /// offset is clamped by the measurement that replaced it. Both are
    /// things only a *sequence* of sizes can show: each one on its own is
    /// a perfectly good frame.
    #[test]
    fn the_bottom_and_the_top_survive_a_resize() {
        // History and a short draft, and no approval or banner: at every
        // named size below, this view leaves the transcript rows to show
        // the newest line in. That is the point — "the newest line stays
        // visible after a resize" has to be asserted on a view where it is
        // *possible*, or the assertion quietly tests the branch where it
        // cannot happen.
        //
        // The newest lines are short enough to draw whole in a narrow
        // window, so "on screen" is an exact claim rather than "some
        // fragment of it"; the long lines earlier in the history are what
        // makes the width decide how tall the history is.
        let mut view = SessionView::new();
        view.push_user("a question with a few words in it");
        view.set_tool("bash", ToolStatus::Done);
        for index in 0..10 {
            view.push_system(&format!(
                "line {index} with enough words to wrap onto several rows in a narrow window"
            ));
        }
        for index in 10..60 {
            view.push_system(&format!("line {index}"));
        }
        for character in "ok".chars() {
            view.insert_char(character);
        }
        // The same string the view pushes, built the same way, so the two
        // cannot drift apart and make an assertion vacuously true.
        let newest = format!("line {}", 59);

        fitted(&mut view, 40, 10);
        view.stick_to_bottom();
        let bound_wide = view.max_scroll();
        assert!(bound_wide > 4, "there is history to scroll: {bound_wide}");
        assert!(text_of(&draw_view(&view, 40, 10)).contains(newest.as_str()));

        // Narrower: the same history is far taller, so the bound grows.
        fitted(&mut view, 20, 5);
        assert!(
            view.max_scroll() > bound_wide,
            "a narrower window wraps more, so the history is taller: {} vs {bound_wide}",
            view.max_scroll()
        );
        view.stick_to_bottom();
        assert_eq!(view.scroll_offset(), 0, "still pinned to the newest line");
        let squeezed_20x5 = text_of(&draw_view(&view, 20, 5));
        assert!(
            squeezed_20x5.contains(newest.as_str()),
            "the newest line is on screen at 20x5, in the one transcript row it has: \
             {squeezed_20x5}"
        );

        // Wider again: the history is shorter, and an operator parked at
        // the top is still at the top rather than past the end of it.
        let bound_tall = view.max_scroll();
        assert!(
            bound_tall > bound_wide,
            "the narrow frame measured more history: {bound_tall} vs {bound_wide}"
        );
        view.scroll_to_top();
        assert_eq!(
            view.scroll_offset(),
            bound_tall,
            "at the top of the tall history"
        );
        fitted(&mut view, 80, 24);
        assert!(
            view.max_scroll() < bound_wide,
            "a wider window wraps less, so the history is shorter"
        );
        assert_eq!(
            view.scroll_offset(),
            view.max_scroll(),
            "the offset is clamped to the history the new width actually has"
        );
        let top_frame = text_of(&draw_view(&view, 80, 24));
        assert!(
            top_frame.contains("you: a question with a few words in it"),
            "and the first line of the history is what the frame shows: {top_frame}"
        );
        assert!(
            !top_frame.contains(newest.as_str()),
            "while the newest line is not: {top_frame}"
        );

        view.stick_to_bottom();
        assert!(
            text_of(&draw_view(&view, 80, 24)).contains(newest.as_str()),
            "the newest line is on screen at the wide size too"
        );

        // The other half of the same claim, which a frame that always
        // says "visible" cannot state: a view whose draft needs more rows
        // than the frame has takes them, and the history is gone rather
        // than drawn on top of the composer.
        let mut greedy = view_with_everything_drawn();
        for index in 0..60 {
            greedy.push_system(&format!("line {index} with enough words to wrap somewhere"));
        }
        fitted(&mut greedy, 20, 5);
        greedy.stick_to_bottom();
        let squeezed = text_of(&draw_view(&greedy, 20, 5));
        let squeezed_transcript = crate::layout::regions(
            Rect {
                x: 0,
                y: 0,
                width: 20,
                height: 5,
            },
            &greedy,
        )
        .transcript
        .height;
        if squeezed_transcript == 0 {
            assert!(
                !squeezed.contains(newest.as_str()),
                "a frame with no transcript row shows no history: {squeezed}"
            );
        } else {
            assert!(squeezed.contains(newest.as_str()), "and otherwise it does");
        }
    }

    /// The rows the transcript counts and the rows it draws agree, for
    /// every role and every width — including the lines that fit the
    /// window but not row one's tag.
    ///
    /// The clamp on a scroll past the top counts rows without drawing
    /// them; the window draws them. When the two disagree, the clamp
    /// reaches past the history and `Home`/`gg` shows an empty
    /// transcript. Counting every row at the tag-narrowed width was one
    /// such disagreement, and it was invisible to the single-width test
    /// above, which is why this one asks for the entry's rows directly.
    #[test]
    fn an_entry_counts_the_rows_it_will_draw_at_every_width() {
        // Lines one to five columns wider than `40 - 5`, so they only
        // fit a continuation row; the rest are the shapes that have
        // broken row counting before.
        fn wide_line(width: usize) -> String {
            let head = "the quick brown fox jumps over";
            let mut line = head.to_string();
            while display_width(&line) < width + 4 {
                line.push('x');
            }
            line
        }
        for role in [Role::User, Role::Assistant, Role::System, Role::Call] {
            for text in [
                String::new(),
                "short".to_string(),
                wide_line(20),
                format!("done\n{}\n", wide_line(20)),
                wide_line(20),
                "\u{754c}".repeat(30),
            ] {
                for width in 1..=64u16 {
                    let entry = ChatLine {
                        role,
                        text: text.clone(),
                    };
                    assert_eq!(
                        usize::from(entry_row_count(&entry, usize::from(width))),
                        entry_rows(&entry, width, &Roles::defaults()).len(),
                        "counted rows must equal drawn rows for role {role:?} \
                         and {text:?} at width {width}"
                    );
                }
            }
        }
    }

    /// The top of the transcript is the top, even when the newest entry
    /// has lines too wide for its own first row.
    ///
    /// This is the operator-visible half of the invariant above: a
    /// window clamped past the history is a blank screen, not the top.
    #[test]
    fn a_top_past_lines_wider_than_the_first_row_still_shows_rows() {
        // 36 columns: wider than `40 - 5` for "wisp: ", narrower than the
        // window, so only a continuation row fits these lines.
        fn wide(index: usize) -> String {
            let head = format!("line {index}");
            format!("{head}{}", "x".repeat(36 - head.len()))
        }
        fn scrolled(rows_up: u16) -> SessionView {
            let mut view = SessionView::new();
            view.push_user("the question");
            view.begin_assistant();
            view.append_chunk("done\n");
            for index in 1..=5 {
                let newline = if index == 5 { "" } else { "\n" };
                view.append_chunk(&wide(index));
                view.append_chunk(newline);
            }
            fitted(&mut view, 40, 9);
            view.scroll_up(rows_up);
            view
        }
        fn rows(view: &SessionView) -> Vec<String> {
            let buffer = draw_view(view, 40, 9);
            let input_rows = usize::from(crate::layout::regions(buffer.area, view).input.height);
            // The scrollbar owns the last column: strip its marks so
            // this windowing fixture asserts rows, not chrome.
            text_of(&buffer)
                .lines()
                .take(usize::from(buffer.area.height) - input_rows)
                .map(|row| without_chrome_column(row, 40))
                .collect()
        }

        let bottom = rows(&scrolled(0));
        assert_eq!(
            bottom.last().map(String::as_str),
            Some(wide(5).as_str()),
            "unstuck, the newest row is the last line of the answer"
        );
        assert_eq!(
            bottom.iter().filter(|row| !row.is_empty()).count(),
            6,
            "the window is full: {bottom:?}"
        );

        let at_top = rows(&scrolled(u16::MAX));
        assert_eq!(
            at_top.first().map(String::as_str),
            Some("you: the question"),
            "`Home`/`gg` shows the transcript's first row: {at_top:?}"
        );
        assert_eq!(
            at_top.iter().filter(|row| !row.is_empty()).count(),
            6,
            "with a full window, not a blanked one: {at_top:?}"
        );
        assert!(
            !at_top.iter().any(|row| row.contains(&wide(5))),
            "and nothing from below the fold leaking in: {at_top:?}"
        );

        assert_eq!(
            rows(&scrolled(50)),
            at_top,
            "a scroll past the top is the top, whatever the lines are"
        );
    }

    /// The rows the layout reserves and the rows drawn here come from
    /// one engine, and this is what keeps them that way: every width,
    /// wide glyphs, an emoji ZWJ sequence whose characters are wider
    /// apart than its string, and a word after a word too long for the
    /// window.
    ///
    /// The last of those is the regression. A two-column glyph cannot
    /// straddle the right edge, so an oversized wide word leaves its
    /// last row a column short and the word after it starts a fresh row;
    /// counting that remainder in arithmetic reserved one row too few,
    /// and the composer clipped what the count had promised it.
    #[test]
    fn the_row_count_equals_the_rows_drawn_at_every_width() {
        let wide = "\u{754c}".repeat(26);
        let texts = [
            String::new(),
            "short".to_string(),
            "aaa bbb ccc".to_string(),
            "abcdefghij".to_string(),
            "a\n\nb".to_string(),
            "\u{754c}\u{754c}\u{754c}".to_string(),
            wide.clone(),
            format!("{wide} {}", "a".repeat(25)),
            format!("{wide}{wide}"),
            format!("{}\u{1f600} tail", "x".repeat(40)),
            "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467} tail".to_string(),
            format!("\n{wide} \n\n"),
        ];
        for text in &texts {
            for width in 1..=64usize {
                let rows = wrap(text, width);
                assert_eq!(
                    usize::from(wrapped_rows(text, width)),
                    rows.len(),
                    "count must equal drawn rows for {text:?} at width {width}"
                );
                for row in &rows {
                    let drawn = joined(row);
                    let columns = display_width(&drawn);
                    assert!(
                        columns <= width || display_width(drawn.trim()) > width,
                        "{drawn:?} is {columns} columns at width {width}, and \
                         nothing that could be broken would have fitted"
                    );
                }
            }
        }
    }

    /// The palette the fixtures draw: two commands share a category so a
    /// query can match both and `Down` has somewhere to go, and a third
    /// matches nothing so a wrong filter is visible as a missing row.
    fn palette_commands() -> Vec<PaletteCommand> {
        vec![
            PaletteCommand::new(
                "diff",
                "",
                "show drift",
                "navigation",
                "session",
                "builtin",
                false,
            ),
            PaletteCommand::new(
                "undo",
                "",
                "remove the last exchange",
                "navigation",
                "session",
                "builtin",
                true,
            ),
            PaletteCommand::new(
                "trust",
                "<plugin>",
                "review a plugin",
                "safety",
                "session",
                "builtin",
                false,
            ),
        ]
    }

    /// One row of rendered text, trimmed of the trailing blank cells
    /// ratatui pads with.
    fn row_text(buffer: &Buffer, y: u16) -> String {
        (0..buffer.area.width)
            .map(|x| buffer[(x, y)].symbol())
            .collect::<String>()
            .trim_end()
            .to_string()
    }

    /// Whether any cell in a row carries the modifier, which is how the
    /// selection is seen: the highlight is a cell style, not a character,
    /// so asserting on the text could never see it move.
    fn row_has(buffer: &Buffer, y: u16, modifier: Modifier) -> bool {
        (0..buffer.area.width).any(|x| buffer[(x, y)].style().add_modifier.contains(modifier))
    }

    fn row_with(buffer: &Buffer, needle: &str) -> u16 {
        (0..buffer.area.height)
            .find(|y| row_text(buffer, *y).contains(needle))
            .unwrap_or_else(|| panic!("no rendered row contains {needle:?}\n{}", text_of(buffer)))
    }

    /// A terminal palette that opens, filters, selects and closes — and
    /// matches the shared palette at every step.
    ///
    /// The parity half is the point. The same key sequence runs through a
    /// bare `CommandPalette`, the shared state machine (the retired web
    /// surface drove it before `docs/design/web-retirement.md`),
    /// and the names it filters to and the index it selects are compared
    /// against what this surface actually drew. That makes the fixture a
    /// statement about *delegation*: if `draw_palette` ever grew its own
    /// matching, or the shared rules moved under it, the drawn rows and
    /// the reference would part company here instead of drifting quietly
    /// into two different palettes.
    ///
    /// Nothing here re-implements a rule either — every keystroke goes
    /// through `handle_key`, which is why the fixture can claim
    /// behaviour it did not write.
    #[test]
    fn model_picker_draws_models_provider_current_and_scrolls_selection() {
        let mut view = SessionView::new();
        let models = (0..40)
            .map(|i| {
                PaletteCommand::new(
                    format!("model-{i:02}"),
                    if i == 0 { "current" } else { "" },
                    "mock",
                    "mock",
                    "model",
                    "cached",
                    false,
                )
            })
            .collect();
        view.palette_mut().open_models(models);
        let text = text_of(&draw_view(&view, 80, 24));
        assert!(text.contains("search models"), "{text}");
        assert!(text.contains("model-00 current  [mock]"), "{text}");
        assert!(!text.contains("/model-00"), "not a command list");
        for _ in 0..30 {
            view.palette_mut().handle_key(InputKey::Down);
        }
        let text = text_of(&draw_view(&view, 80, 24));
        assert!(
            text.contains("model-30"),
            "selected row stays visible: {text}"
        );
        view.palette_mut().handle_key(InputKey::Char('z'));
        let text = text_of(&draw_view(&view, 80, 24));
        assert!(text.contains("no matching model"), "{text}");
    }

    #[test]
    fn the_palette_opens_filters_selects_and_closes_like_the_shared_one() {
        let mut view = SessionView::new();
        view.set_palette_commands(palette_commands());
        // The reference: the shared palette state machine itself (no
        // second implementation; the retired browser surface drove this
        // same machine before `docs/design/web-retirement.md`).
        let mut reference = CommandPalette::new(palette_commands());

        // Closed is closed: nothing on screen, and no query row. The
        // needle is the framed title (`commands` runs into the box
        // border), not the bare word: the empty composer now teaches
        // `/ for commands`, so the word alone is on screen by design.
        let buffer = draw_view(&view, 80, 24);
        assert!(
            !text_of(&buffer).contains("commands ─"),
            "a closed palette draws nothing:\n{}",
            text_of(&buffer)
        );

        let keys = [
            InputKey::Char('n'),
            InputKey::Char('a'),
            InputKey::Char('v'),
            InputKey::Down,
            InputKey::Esc,
        ];

        view.palette_mut().open();
        reference.open();
        assert!(view.palette_is_open(), "the palette opened");

        // Opened and empty: every command is on offer.
        let buffer = draw_view(&view, 80, 24);
        let text = text_of(&buffer);
        assert!(text.contains("commands"), "the palette is framed: {text}");
        assert!(text.contains("/diff"), "and lists every command: {text}");
        assert!(
            text.contains("/undo"),
            "including the destructive one: {text}"
        );

        for key in keys {
            let drawn = view.palette_mut().handle_key(key);
            let expected = reference.handle_key(key);
            assert_eq!(
                drawn, expected,
                "the terminal palette and the shared palette disagree on {key:?}"
            );

            // Parity on the facts the drawing is made of.
            let names: Vec<&str> = reference
                .filtered()
                .iter()
                .map(|c| c.name.as_str())
                .collect();
            assert_eq!(
                view.palette()
                    .filtered()
                    .iter()
                    .map(|c| c.name.as_str())
                    .collect::<Vec<_>>(),
                names,
                "filtered() disagrees with the reference after {key:?}"
            );
            assert_eq!(
                view.palette().selected_index(),
                reference.selected_index(),
                "the selection disagrees with the reference after {key:?}"
            );
        }
    }

    /// Filtering and selection are *visible*: the query narrows the rows
    /// on screen, and the selected row is the highlighted one.
    ///
    /// This is the half that rendering could get wrong while every
    /// behavioural test stayed green — a surface that drew all the
    /// commands regardless of the query, or drew them without marking
    /// which one a keypress would take, would pass an open/filter/
    /// select/close fixture that only inspected state.
    #[test]
    fn the_filtered_rows_and_the_selection_are_the_ones_on_screen() {
        let mut view = SessionView::new();
        view.set_palette_commands(palette_commands());
        view.palette_mut().open();
        for character in "nav".chars() {
            view.palette_mut().handle_key(InputKey::Char(character));
        }

        let buffer = draw_view(&view, 80, 24);
        let text = text_of(&buffer);
        assert_eq!(
            view.palette()
                .filtered()
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>(),
            vec!["diff", "undo"],
            "the query matches the two navigation commands"
        );
        assert!(text.contains("/nav"), "the query is drawn: {text}");
        assert!(
            !text.contains("/trust"),
            "a command the query excludes is not on screen: {text}"
        );

        // The selection starts on the first match and uses the dark-text
        // on accent-field semantic pair from the default theme.
        let first = row_with(&buffer, "/diff");
        let uses_pair = |buffer: &Buffer, row, bg| {
            (0..buffer.area.width).any(|x| {
                let style = buffer[(x, row)].style();
                style.fg == Some(Color::Black) && style.bg == Some(bg)
            })
        };
        let selection_bg: Color = Roles::defaults()
            .palette_current
            .bg
            .expect("the default palette selection names a field")
            .into();
        assert!(
            uses_pair(&buffer, first, selection_bg),
            "the first match is highlighted:\n{text}"
        );

        // `Down` moves the highlight, and only the highlight.
        view.palette_mut().handle_key(InputKey::Down);
        let buffer = draw_view(&view, 80, 24);
        let second = row_with(&buffer, "/undo");
        assert!(
            uses_pair(&buffer, second, Color::LightRed),
            "the selected destructive match uses the danger field:\n{}",
            text_of(&buffer)
        );
        assert!(
            !uses_pair(&buffer, first, selection_bg),
            "and the accent selection is no longer on the first"
        );
        // The destructive mark travels with the row, so the operator can
        // see what the highlighted keypress would take.
        assert!(
            row_text(&buffer, second).contains("destructive"),
            "the selected row carries its destructive mark:\n{}",
            text_of(&buffer)
        );

        // `Esc` closes it, and closing really removes it from the screen
        // rather than leaving the state behind the border.
        let action = view.palette_mut().handle_key(InputKey::Esc);
        assert_eq!(action, PaletteAction::Close);
        assert!(!view.palette_is_open(), "Esc closed the palette");
        let buffer = draw_view(&view, 80, 24);
        let text = text_of(&buffer);
        assert!(
            !text.contains("commands ─"),
            "a closed palette leaves no rows behind:\n{text}"
        );
        assert!(
            !text.contains("/undo"),
            "and no stale command rows either:\n{text}"
        );
    }

    /// Palette rows pair the command with its description (pi's menu
    /// habit): the head keeps the name and hint first, and the
    /// summary rides after them, cut to the box with an ellipsis. A
    /// narrow box keeps the head and clips the description, never the
    /// other way around.
    #[test]
    fn palette_rows_show_their_summaries_cut_to_the_box() {
        let mut view = SessionView::new();
        view.set_palette_commands(palette_commands());
        view.palette_mut().open();
        let text = text_of(&draw_view(&view, 80, 24));
        assert!(
            text.contains("/diff") && text.contains("show drift"),
            "row pairs name and description: {text}"
        );

        // A head that always fits and a summary that never does at
        // this width, so the assertions hold whatever the exact
        // column math around them is.
        let mut narrow_view = SessionView::new();
        narrow_view.set_palette_commands(vec![PaletteCommand::new(
            "go",
            "",
            "a very long description that will not fit in a narrow box",
            "c",
            "s",
            "b",
            false,
        )]);
        narrow_view.palette_mut().open();
        let narrow = text_of(&draw_view(&narrow_view, 40, 24));
        assert!(
            narrow.contains("/go"),
            "narrow box keeps the head: {narrow}"
        );
        assert!(
            narrow.contains('…'),
            "and clips the description with an ellipsis: {narrow}"
        );
        assert!(
            !narrow.contains("narrow box"),
            "the tail is cut, not wrapped: {narrow}"
        );
    }

    #[test]
    fn a_short_palette_keeps_the_selected_action_and_warning_visible() {
        let mut view = SessionView::new();
        view.set_palette_commands(vec![PaletteCommand::new(
            "destructive-action-with-a-long-name",
            "",
            "delete stored state",
            "session",
            "session",
            "builtin",
            true,
        )]);
        view.open_palette();
        let roles = Roles::defaults();
        let mut terminal = Terminal::new(TestBackend::new(24, 3)).expect("test terminal opens");
        terminal
            .draw(|frame| {
                let area = frame.area();
                assert!(draw_palette(frame, &view, area, &roles).is_some());
            })
            .expect("frame draws");
        let buffer = terminal.backend().buffer();
        let text = text_of(buffer);
        assert!(
            text.contains("›! /destructive") && text.contains('…'),
            "{text}"
        );
        assert!(text.contains("Enter run · Esc"), "{text}");
        assert_eq!(buffer[(22, 1)].bg, Color::LightRed);
    }

    #[test]
    fn a_narrow_model_picker_shows_the_provider_when_the_id_fills_the_row() {
        let mut view = SessionView::new();
        let model = "fixture-model-with-a-long-shared-identifier";
        view.palette_mut().open_models(
            ["local-provider", "other-provider"]
                .map(|name| PaletteCommand::new(model, "", name, name, "model", "cached", false))
                .into(),
        );
        for provider in ["local-provider", "other-provider"] {
            let text = text_of(&draw_view(&view, 44, 16));
            assert!(text.contains("› fixture-model-with-a-long-"), "{text}");
            assert!(text.contains(provider), "{text}");
            assert!(text.contains("Enter switch"), "{text}");
            view.palette_mut().handle_key(InputKey::Down);
        }
    }

    /// The column a needle starts at in a row, so a style can be asserted
    /// on the characters themselves.
    ///
    /// Runs that share a row cannot be told apart by asking whether the
    /// *row* carries a modifier: "bold", "italic" and "code" all land on
    /// one row here, so a row-level question is true of all three at once
    /// and would pass for a style that had spread over the whole line.
    fn row_column_of(buffer: &Buffer, y: u16, needle: &str) -> u16 {
        let line: String = (0..buffer.area.width)
            .map(|x| buffer[(x, y)].symbol())
            .collect();
        line.find(needle)
            .map(|column| u16::try_from(column).expect("a terminal row fits u16"))
            .unwrap_or_else(|| panic!("{needle:?} is not on row {y}: {line:?}"))
    }

    /// The markdown subset, drawn on an assistant line: every row of the
    /// contract's table reaches the cells.
    ///
    /// The parser has its own fixtures for what it produces; this one is
    /// about the half between that and a terminal — that the runs survive
    /// the wrap (a run that straddles a row boundary has to be cut and
    /// restarted, not dropped), that markers are gone from the text, and
    /// that each mark reaches the screen as its own style.
    #[test]
    fn the_subset_is_drawn_on_an_assistant_line() {
        let mut view = SessionView::new();
        view.begin_assistant();
        view.append_chunk("# Title\nplain **bold** and *italic* and `code`\n- bullet\n> quoted\n```\nfenced **literal**\n```");

        let buffer = draw_view(&view, 80, 24);
        let text = text_of(&buffer);

        // Headings: markers stripped, the line bold.
        assert!(
            text.contains("Title"),
            "the heading marker is stripped: {text}"
        );
        assert!(
            !text.contains("# Title"),
            "no `#` survives on screen: {text}"
        );
        let heading = row_with(&buffer, "Title");
        assert!(
            row_has(&buffer, heading, Modifier::BOLD),
            "a heading is a bold line:\n{text}"
        );

        // Inline runs. Asserted per row, not as a blanket "no `**` on
        // screen": the fenced row below *must* keep its markers, so a
        // whole-screen scan would assert the opposite of the contract.
        let inline = row_with(&buffer, "plain");
        assert_eq!(
            row_text(&buffer, inline),
            "plain bold and italic and code",
            "the inline row shows the words with their markers stripped"
        );
        let bold = row_with(&buffer, "bold");
        let italic_col = row_column_of(&buffer, bold, "italic");
        let bold_col = row_column_of(&buffer, bold, "bold");
        let code_col = row_column_of(&buffer, bold, "code");
        assert!(row_has(&buffer, bold, Modifier::BOLD), "**bold** is bold");
        // Cell-level, not row-level: all three runs share one row, so
        // asking whether "the row" is italic would be true for the bold
        // word too and the assertion could not tell a correct run from a
        // style that had spread across the whole line.
        assert!(
            buffer[(bold_col, bold)]
                .style()
                .add_modifier
                .contains(Modifier::BOLD)
                && !buffer[(bold_col, bold)]
                    .style()
                    .add_modifier
                    .contains(Modifier::ITALIC),
            "the bold cells are bold and not italic"
        );
        assert!(
            buffer[(italic_col, bold)]
                .style()
                .add_modifier
                .contains(Modifier::ITALIC)
                && !buffer[(italic_col, bold)]
                    .style()
                    .add_modifier
                    .contains(Modifier::BOLD),
            "the italic cells are italic and not bold: the two runs did not merge"
        );
        assert_eq!(
            buffer[(code_col, bold)].style().fg,
            Some(Color::Cyan),
            "the code cells carry their own colour, per the table's \"distinct \
             color\", and the words beside them carry none"
        );
        assert_ne!(
            buffer[(bold_col, bold)].style().fg,
            Some(Color::Cyan),
            "so the colour did not spread onto the bold word"
        );

        // Bullet: the marker is KEPT.
        assert!(
            text.contains("- bullet"),
            "a bullet keeps its marker: {text}"
        );

        // Quote: a dimmed prefix run.
        let quote = row_with(&buffer, "quoted");
        assert!(
            row_has(&buffer, quote, Modifier::DIM),
            "a quote row is dimmed at the prefix:\n{text}"
        );

        // A paired fence hides its markers and makes its rows literal.
        assert!(
            !text.contains("```"),
            "a paired fence shows no markers:\n{text}"
        );
        assert!(
            text.contains("fenced **literal**"),
            "fenced rows keep their markers as characters:\n{text}"
        );
    }

    /// User and system lines are never interpreted — the same markdown in
    /// a user's message stays exactly the characters they typed.
    ///
    /// This is the half that would be invisible if only the parser were
    /// tested: `interpret` is correct for assistant text, and the gate
    /// is *who calls it*. A user pasting a shell transcript with
    /// `--**bold**` in it, or a system line carrying a path, would watch
    /// markers vanish from quoted evidence if the role check went.
    #[test]
    fn user_and_system_lines_are_never_interpreted() {
        let source = "# not a heading and **not bold** and `not code`";
        let mut view = SessionView::new();
        view.push_user(source);
        view.push_system(source);

        let buffer = draw_view(&view, 80, 24);
        let text = text_of(&buffer);

        for needle in ["# not a heading", "**not bold**", "`not code`"] {
            assert!(
                text.contains(needle),
                "a user line keeps {needle:?} verbatim:\n{text}"
            );
        }
        let user_row = row_with(&buffer, "# not a heading");
        assert!(
            !row_has(&buffer, user_row, Modifier::ITALIC)
                && buffer[(2, user_row)].style().fg != Some(Color::Cyan),
            "and carries no markdown style:\n{text}"
        );
        assert!(
            row_has(&buffer, user_row, Modifier::BOLD),
            "the bold on it is the user *role's*, not the subset's: Role::User is \
             drawn bold whatever it says, which is why the negative above is \
             about italic and the code colour specifically"
        );
    }

    /// An unclosed marker on an assistant line still draws the whole
    /// line: the marker shows and the text after it survives.
    ///
    /// "Never swallows the line" is the property. An implementation that
    /// dropped the rest of the row when it hit an unmatched marker would
    /// look fine on every closed case and silently lose the tail of any
    /// answer containing a stray `*`.
    #[test]
    fn an_unclosed_marker_draws_the_whole_line() {
        let mut view = SessionView::new();
        view.begin_assistant();
        view.append_chunk("the tail of this sentence matters");

        let buffer = draw_view(&view, 80, 24);
        let text = text_of(&buffer);
        assert!(
            text.contains("the tail of this sentence matters"),
            "the line is drawn in full:\n{text}"
        );

        let mut star = SessionView::new();
        star.begin_assistant();
        star.append_chunk("a *dangling marker and the rest");
        let buffer = draw_view(&star, 80, 24);
        let text = text_of(&buffer);
        assert!(
            text.contains("a *dangling marker and the rest"),
            "an unclosed `*` shows and swallows nothing:\n{text}"
        );
        assert!(
            !text.contains("dangling marker and the rest\"") && !text.contains("a dangling"),
            "and the marker was not quietly applied as italic:\n{text}"
        );

        let mut fence = SessionView::new();
        fence.begin_assistant();
        fence.append_chunk("```\nstill **bold** below");
        let buffer = draw_view(&fence, 80, 24);
        let text = text_of(&buffer);
        assert!(
            text.contains("```"),
            "an unpaired fence shows all three of its backticks:\n{text}"
        );
        // The lines after an unpaired fence are ordinary lines — an
        // unpaired fence opened no region, so there is nothing for them
        // to be literal with respect to. Stated here as well as in the
        // parser fixture, because it is the half a reader is most likely
        // to hold the opposite expectation about.
        let below = row_with(&buffer, "still bold below");
        assert_eq!(
            row_text(&buffer, below),
            "still bold below",
            "the line after the fence is scanned as ordinary text"
        );
        assert!(
            row_has(&buffer, below, Modifier::BOLD),
            "so its `**…**` is a bold run:\n{text}"
        );
    }

    /// The row count and the drawn rows must measure the same text — the
    /// scroll bound is sized from the count.
    ///
    /// Interpreting an assistant line removes characters: `**bold**` loses
    /// four, `` `code` `` two, a `## ` heading three, a fence delimiter
    /// six. A line that wrapped to two rows raw can fit one row
    /// interpreted. If the count still measured the raw text it would
    /// over-report, `max_scroll` would be too large, and scrolling to the
    /// top of the history would land *past* the real rows — a window of
    /// blank screen where the start of the answer should be.
    ///
    /// Invisible at the bottom of a transcript, which is where every
    /// earlier fixture looked.
    #[test]
    fn the_row_count_measures_the_text_the_renderer_draws() {
        /// A paragraph padded until its **raw** form wraps to one more row
        /// than its **interpreted** form — which is the whole condition,
        /// and is not something hand-written text reliably produces. At
        /// 80 columns an ordinary sentence barely loses a row across a
        /// whole answer; here each paragraph loses exactly one, so the
        /// count drifts by one row per paragraph and a 32-paragraph answer
        /// drifts by 32.
        fn sensitive_paragraph(index: usize, width: usize) -> String {
            let mut text = format!("Paragraph {index} has a **bold** and a `tick`");
            let tag = 5usize; // the `wisp:` tag, as `entry_text_width` allows for
            let rows = |candidate: &str| {
                usize::from(crate::layout::wrapped_rows_at(
                    candidate,
                    width - tag,
                    width,
                ))
            };
            for _ in 0..1_000 {
                if rows(&text) > rows(&crate::markdown::interpret(&text).text) {
                    return text;
                }
                text.push_str(" more");
            }
            panic!("a paragraph sensitive to the marker count was not found");
        }

        fn answer(paragraphs: usize, width: usize) -> String {
            (0..paragraphs)
                .map(|index| sensitive_paragraph(index, width))
                .collect::<Vec<String>>()
                .join("\n")
        }

        // The invariant itself, over answer sizes and window widths.
        for width in [40u16, 61, 80] {
            for paragraphs in [1usize, 8, 32] {
                let mut view = SessionView::new();
                view.push_user("the question");
                view.begin_assistant();
                view.append_chunk(&answer(paragraphs, usize::from(width)));
                let counted = crate::layout::transcript_rows(&mut view, width);
                assert_eq!(
                    counted,
                    crate::layout::count_transcript_rows(&view, width),
                    "{paragraphs} paragraphs at {width}: the cached count is the \
                     count, not a number that drifted from it"
                );
                let drawn: usize = view
                    .lines()
                    .iter()
                    .map(|line| usize::from(entry_rows(line, width, &Roles::defaults()).len()))
                    .sum();
                assert_eq!(
                    usize::from(counted),
                    drawn,
                    "{paragraphs} paragraphs at {width}: the counted rows and the \
                     drawn rows must agree on the text they measure"
                );
            }
        }

        // And the symptom it caused: an answer long enough to drift, then
        // scrolled to the top of its own history, must still show its
        // first paragraph.
        let (width, height) = (80u16, 24u16);
        let mut view = SessionView::new();
        view.push_user("the question");
        view.begin_assistant();
        view.append_chunk(&answer(32, usize::from(width)));
        fitted(&mut view, width, height);
        view.scroll_up(view.max_scroll());
        let text = text_of(&draw_view(&view, width, height));
        assert!(
            text.contains("Paragraph 0 has"),
            "scrolled to the top of the history, the first paragraph is on \
             screen:\n{text}"
        );
    }

    /// A run that crosses a row boundary is cut at the boundary and
    /// restarted, not dropped or doubled.
    ///
    /// The wrap splits a long marked run across rows, and the rows are
    /// built independently. A run-handling path that treated each row as
    /// its own text would either lose the tail or re-emit it twice, and
    /// neither shows up in a fixture whose runs fit inside one row.
    #[test]
    fn a_run_that_crosses_a_row_boundary_is_cut_and_restarted() {
        let mut view = SessionView::new();
        view.begin_assistant();
        // Wide enough to need four rows at 20 columns: the `**` markers
        // leave 56 characters, and a 15-column tagged first row plus three
        // 20-column rows is 75 — so the run is cut three times, not once.
        // The last row holds a single character, which is the case a
        // handler that only re-starts a run when a row is *full* would
        // miss.
        view.append_chunk(&format!("**{}**", "b".repeat(56)));

        let width = 20u16;
        let buffer = draw_view(&view, width, 24);
        let text = text_of(&buffer);

        // Every `b` is on screen exactly once: no tail dropped, no repeat.
        let drawn = text.chars().filter(|c| *c == 'b').count();
        assert_eq!(drawn, 56, "every bolded character is drawn once:\n{text}");
        // No `**` survives, and the total width is respected.
        assert!(!text.contains("**"), "the marker is stripped:\n{text}");
        // Locate the first styled row in the window.
        let first = (0..24u16)
            .find(|y| row_has(&buffer, *y, Modifier::BOLD))
            .expect("the run is drawn");
        for y in first..first + 4 {
            let row: String = (0..width).map(|x| buffer[(x, y)].symbol()).collect();
            assert!(
                row.trim_end().chars().count() <= usize::from(width),
                "row {y} does not exceed the window"
            );
        }
        // And the style is continuous: bold on the first row, on the
        // continuation rows, and off past the end of the run.
        let bold_rows: Vec<u16> = (0..24u16)
            .filter(|y| row_has(&buffer, *y, Modifier::BOLD))
            .collect();
        assert_eq!(
            bold_rows,
            vec![first, first + 1, first + 2, first + 3],
            "the run stays bold across all four rows it spans:\n{text}"
        );
        assert!(
            !row_has(&buffer, first + 4, Modifier::BOLD),
            "and stops at the end of the run:\n{text}"
        );
    }

    /// A session of `lines` messages, each long enough to wrap, with
    /// markdown on the assistant ones so the transcript carries the subset
    /// as well as the wrapping.
    fn long_session(lines: usize) -> SessionView {
        let mut view = SessionView::new();
        for index in 0..lines {
            if index % 2 == 0 {
                view.push_system(&format!(
                    "system {index} says something long enough to wrap at the \
                     window widths these fixtures use"
                ));
            } else {
                view.begin_assistant();
                view.append_chunk(&format!(
                    "assistant {index} answers **in bold** with a `tick` and \
                     enough ordinary words that the line wraps more than once"
                ));
            }
        }
        view
    }

    /// One frame's work over a session of `lines` messages: the styled
    /// rows it built, and the lines it had to count.
    ///
    /// Measured after the count cache is warm, which is the steady state a
    /// TUI spends essentially all of its time in.
    fn frame_work(lines: usize, scroll: u16) -> (usize, usize) {
        let (width, height) = (80u16, 24u16);
        let mut view = long_session(lines);
        fitted(&mut view, width, height);
        view.scroll_up(scroll);
        // One warm frame, then the measured one: the first pays for the
        // counts and for whatever lazy state the terminal holds, and
        // neither is what a per-frame bound is about.
        drop(draw_view(&view, width, height));
        crate::test_counting::arm();
        drop(draw_view(&view, width, height));
        crate::test_counting::taken()
    }

    /// Tens of thousands of lines render at a cost set by the window,
    /// not by the transcript.
    ///
    /// A frame's work is `O(viewport)`, and the way to show a bound like
    /// that is to change one variable and nothing else: the same frame,
    /// the same window, the same scroll, against 100 messages and against
    /// 20,000. A transcript-proportional cost is a factor of 200 here; a
    /// viewport-proportional one is about one.
    ///
    /// Both at the bottom of the transcript and scrolled into it, because
    /// they take different paths: at the bottom the walk stops as soon as
    /// the window fills, and scrolled up it walks the whole session
    /// skipping entries on their counts. A windowed transcript that only
    /// passed the first would be no use to the person reading history.
    #[test]
    fn a_tens_of_thousands_of_lines_session_renders_at_the_cost_of_the_window() {
        for (name, scroll) in [
            ("stuck to the newest rows", 0u16),
            ("in the history", 1_000),
        ] {
            let (small_rows, small_counts) = frame_work(100, scroll);
            let (large_rows, large_counts) = frame_work(20_000, scroll);

            assert!(
                large_rows <= small_rows + 8,
                "{name}: 20,000 messages built {large_rows} styled rows against \
                 {small_rows} for 100. A frame must build the rows it draws and \
                 no others, however long the session is"
            );
            assert_eq!(
                large_counts, small_counts,
                "{name}: 20,000 messages counted {large_counts} lines against \
                 {small_counts} for 100. The counts are cached, so a frame that \
                 draws the window must not re-wrap the lines above it"
            );
        }
    }

    /// A streamed chunk re-counts the line it changed, not the session.
    ///
    /// The cache is keyed on what changed: every transcript mutation marks
    /// each cached width with the lowest line index that changed, so a chunk
    /// that grows the last assistant line re-counts one line rather than the
    /// session. A cache that dropped to zero on each chunk would re-wrap the
    /// whole history once per chunk — 2,000 lines per chunk, 100,000 over 50
    /// chunks — which is the cost the cache exists to remove. The counters
    /// read the rework directly, so this cannot be flaky the way a wall
    /// clock is.
    #[test]
    fn a_streamed_chunk_recounts_only_the_line_it_changed() {
        let width = 80u16;
        let mut view = long_session(2_000);
        crate::layout::transcript_rows(&mut view, width);
        let mut total = 0usize;
        for chunk in 0..50 {
            crate::test_counting::arm();
            view.append_chunk(
                " and more text arrives, long enough to change what this line wraps to",
            );
            let _ = crate::layout::transcript_rows(&mut view, width);
            let (rows_built, lines_counted) = crate::test_counting::taken();
            assert_eq!(
                lines_counted, 1,
                "chunk {chunk}: a streamed chunk re-counts the one line it changed, \
                 not the 2,000-line session"
            );
            assert_eq!(
                rows_built, 0,
                "chunk {chunk}: re-counting wraps lines, it does not build styled rows"
            );
            total += lines_counted;
        }
        assert_eq!(
            total, 50,
            "50 chunks over a 2,000-line session re-count 50 lines in total, one per chunk"
        );
    }

    /// The window is exact at every scroll position: the rows on screen
    /// are the rows the transcript holds at that offset.
    ///
    /// "Exact" is taken from the whole transcript's rows rather than from
    /// a second windowing of the same code — a window that is merely
    /// self-consistent would pass a fixture that compared it with itself.
    /// So the expectation is a flat list of every row of every entry, and
    /// the frame is compared against the slice that offset names.
    #[test]
    fn the_window_is_exact_at_every_offset_of_a_long_session() {
        let (width, height) = (80u16, 24u16);
        let mut view = long_session(400);
        fitted(&mut view, width, height);

        let roles = Roles::defaults();
        let all_rows: Vec<String> = view
            .lines()
            .iter()
            .flat_map(|line| entry_rows(line, width, &roles))
            // The scrollbar owns the last column on both sides of this
            // comparison, so the fixture asserts the window, not chrome.
            .map(|row| without_chrome_column(&joined(&row.spans), width as usize))
            .collect();
        let transcript_height = usize::from(
            crate::layout::regions(
                Rect {
                    x: 0,
                    y: 0,
                    width,
                    height,
                },
                &view,
            )
            .transcript
            .height,
        );
        let max_scroll = view.max_scroll();
        assert!(
            max_scroll > 200,
            "this fixture needs a session taller than the window to scroll: \
             max_scroll is {max_scroll}"
        );

        for offset in [
            0u16,
            1,
            2,
            7,
            40,
            max_scroll / 2,
            max_scroll - 1,
            max_scroll,
        ] {
            view.scroll_up(offset);
            let drawn: Vec<String> = text_of(&draw_view(&view, width, height))
                .lines()
                .take(transcript_height)
                .map(|row| without_chrome_column(row, width as usize))
                .collect();

            // The window is anchored to the newest row and reaches back
            // `offset` rows from there, so its first row is this one.
            let end = all_rows.len() - usize::from(offset);
            let start = end.saturating_sub(transcript_height);
            assert_eq!(
                drawn,
                all_rows[start..end],
                "offset {offset}: the rows on screen are rows {start}..{end} of \
                 the transcript's {} rows",
                all_rows.len()
            );
            view.scroll_down(offset);
        }
    }

    /// The counts survive what actually changes a transcript: a streamed
    /// answer, a resized window, and a cleared session.
    ///
    /// A cache keyed on anything weaker than the text would pass every
    /// fixture above and then show a scroll bound computed from counts
    /// that no longer describe the session. Each of these mutates the
    /// transcript in a way that changes its rows — a line that was one row
    /// long is now three — so a stale count is a wrong `max_scroll`, and
    /// the window is wrong with it.
    #[test]
    fn the_counts_follow_a_stream_a_resize_and_a_clear() {
        let (width, height) = (80u16, 24u16);
        let mut view = long_session(40);
        fitted(&mut view, width, height);
        let before = view.max_scroll();

        // A streamed chunk grows the last line in place, so the line count
        // does not move while the row count must.
        view.append_chunk(
            " and then a great deal more arrives, long enough that this \
             single assistant line is now several rows tall rather than one",
        );
        fitted(&mut view, width, height);
        assert!(
            view.max_scroll() > before,
            "a streamed chunk that adds rows must move the bound: {before} -> {}",
            view.max_scroll()
        );
        assert_eq!(
            view.max_scroll().saturating_add(transcript_height(&view)),
            crate::layout::transcript_rows(&mut view, width),
            "the view's bound and the cached count agree after streaming: the \
             bound is the count less the window"
        );

        // A different width is a different count, and coming back to the
        // first width must be the first width's answer.
        let at_eighty = view.max_scroll();
        fitted(&mut view, 61, height);
        let at_sixty_one = view.max_scroll();
        assert_ne!(
            at_eighty, at_sixty_one,
            "a narrower window wraps more rows and reaches further back"
        );
        fitted(&mut view, width, height);
        assert_eq!(
            view.max_scroll(),
            at_eighty,
            "the first width is remembered"
        );

        // A cleared session has no rows to scroll back into.
        view.clear_transcript();
        fitted(&mut view, width, height);
        assert_eq!(
            view.max_scroll(),
            0,
            "a cleared session has no history to scroll"
        );
        let text = text_of(&draw_view(&view, width, height));
        assert!(
            !text.contains("system 0"),
            "and nothing of it is left on screen:\n{text}"
        );
    }

    /// The height of the transcript region, read the way a frame reads
    /// it, so the fixtures above do not re-derive the geometry by hand.
    fn transcript_height(view: &SessionView) -> u16 {
        crate::layout::regions(
            Rect {
                x: 0,
                y: 0,
                width: 80,
                height: 24,
            },
            view,
        )
        .transcript
        .height
    }

    /// Every cached width survives every other width's re-counting.
    ///
    /// The watermark that says "this width's counts are stale below here"
    /// has to belong to the width, not to the view. A shared one is
    /// consumed by whichever width is asked first: the second width reads
    /// "nothing has changed", keeps its stale prefix, and re-stamps it as
    /// fresh. Nothing looks wrong afterwards — the count is returned, the
    /// scroll bound is set, the frame draws — and the session carries a
    /// bound computed from counts that stopped describing it, one row more
    /// wrong with every chunk.
    ///
    /// The fixture that already existed could not see this: it re-fits the
    /// first width straight after the chunk, so that width is refreshed
    /// before the second one recounts, and the interleaving that breaks it
    /// never happens. So both widths are fitted, the transcript moves, and
    /// the *other* width is refreshed first.
    #[test]
    fn the_counts_of_every_width_survive_each_other() {
        let (first, second) = (80u16, 61u16);

        /// The cached count for `width`, and the count of the truth.
        fn check(view: &mut SessionView, width: u16, round: usize, order: &str) {
            let cached = crate::layout::transcript_rows(view, width);
            let truth = crate::layout::count_transcript_rows(view, width);
            assert_eq!(
                cached, truth,
                "round {round}, {order}: the cached count at {width} is the count"
            );
        }

        for order in ["the other width first", "the same width twice"] {
            let mut view = long_session(20);
            // Both widths fitted, so both hold entries.
            crate::layout::transcript_rows(&mut view, first);
            crate::layout::transcript_rows(&mut view, second);

            for round in 0..4 {
                // A streamed chunk, which is the change that makes a
                // width stale without changing how many lines there are.
                view.append_chunk(
                    " and a great deal more text arrives, long enough that \
                     this one line is now several rows rather than one",
                );
                if order == "the other width first" {
                    crate::layout::transcript_rows(&mut view, second);
                    check(&mut view, first, round, order);
                } else {
                    crate::layout::transcript_rows(&mut view, first);
                    check(&mut view, first, round, order);
                }
                check(&mut view, second, round, order);
            }
        }
    }

    /// The drawn window is still the transcript's slice after the widths
    /// have been interleaved.
    ///
    /// The cache defect above is invisible in a count: it returns a number
    /// and the frame draws. It shows as a window one row out of place, so
    /// this asserts the drawing, not the count — at an offset chosen so
    /// the error cannot land on a row boundary and look right.
    #[test]
    fn the_window_is_still_exact_after_the_widths_interleave() {
        let (first, second) = (80u16, 61u16);
        let (width, height) = (80u16, 24u16);
        let mut view = long_session(20);
        crate::layout::transcript_rows(&mut view, first);
        crate::layout::transcript_rows(&mut view, second);

        for round in 0..3 {
            view.append_chunk(
                " and a great deal more text arrives, long enough that this \
                 one line is now several rows rather than one",
            );
            // Refresh the width the frame is not drawn at, first.
            crate::layout::transcript_rows(&mut view, second);
            fitted(&mut view, width, height);

            let roles = Roles::defaults();
            let all_rows: Vec<String> = view
                .lines()
                .iter()
                .flat_map(|line| entry_rows(line, width, &roles))
                // The scrollbar owns the last column on both sides of
                // this comparison.
                .map(|row| without_chrome_column(&joined(&row.spans), width as usize))
                .collect();
            let offset = view.max_scroll() / 2;
            view.scroll_up(offset);
            // Read the transcript's own rectangle out of the frame rather
            // than its first N rows: the region does not start at row 0,
            // and a fixture that assumes it does compares against the
            // composer box and fails for the wrong reason.
            let region = crate::layout::regions(
                Rect {
                    x: 0,
                    y: 0,
                    width,
                    height,
                },
                &view,
            )
            .transcript;
            let drawn = text_in(&draw_view(&view, width, height), region);
            // The scrollbar owns the last column on both sides of this
            // comparison.
            let drawn: Vec<String> = drawn
                .iter()
                .map(|row| without_chrome_column(row, width as usize))
                .collect();
            let end = all_rows.len() - usize::from(offset);
            let start = end.saturating_sub(usize::from(region.height));
            assert_eq!(
                drawn,
                all_rows[start..end],
                "round {round}: the window must be the transcript's rows {start}..{end}"
            );
            view.scroll_down(offset);
        }
    }

    /// The diff view is a window over the rows, and the window moves.
    ///
    /// A diff that cannot be scrolled is a truncated diff that looks
    /// complete, which is the failure mode the view's own bounds exist to
    /// prevent: the rows are capped at [`MAX_DIFF_ROWS`] and the window is
    /// clamped to them, so scrolling past the end shows blank space that
    /// reads as "no more changes" rather than as the end of the list.
    #[test]
    fn the_diff_view_scrolls_over_its_rows_and_stops_at_the_end() {
        let mut view = SessionView::new();
        let patch = (1..=60)
            .map(|n| format!("patch line {n:02}"))
            .collect::<Vec<_>>()
            .join("\n");
        view.show_changes("changes", &patch);
        assert!(view.diff_is_open(), "recording an edit opens the view");

        let rows = view.diff().rows().len();
        let height = DiffView::page_height(transcript_height(&view));
        assert!(rows > usize::from(height));
        assert_eq!(view.diff().scroll(), 0, "a new view starts at the top");

        view.diff_mut().scroll_by(5, height);
        assert_eq!(view.diff().scroll(), 5, "up and down move the window");

        // Pushed past the end by *scrolling*, not by `End`. Both paths
        // have to clamp, and a fixture that only drove `scroll_to` would
        // leave `scroll_by` free to run the window off its own rows and
        // show blank space where there are none left to show.
        view.diff_mut().scroll_by(i16::MAX, height);
        let reach = u16::try_from(rows)
            .unwrap_or(u16::MAX)
            .saturating_sub(height);
        assert_eq!(
            view.diff().scroll(),
            reach,
            "scrolling past the end stops at the end"
        );

        // Past the end: clamped, and the drawn frame is still a full box
        // with rows in it rather than blank space.
        view.diff_mut().scroll_to(u16::MAX, height);
        assert_eq!(view.diff().scroll(), reach);
        let buffer = draw_view(&view, 80, 24);
        let text = text_of(&buffer);
        assert!(
            text.contains("patch line 60") && text.contains("60/60"),
            "the last added line is on screen at the end:\\n{text}"
        );

        // And closing takes it off the screen entirely.
        view.close_diff();
        assert!(!view.diff_is_open());
        let closed = text_of(&draw_view(&view, 80, 24));
        assert!(
            !closed.contains("patch line"),
            "a closed diff view draws nothing:\\n{closed}"
        );
    }

    /// The view's own rows are the renderer's rows.
    ///
    /// The panel colours by `DiffLine`, and the text it draws is
    /// `DiffLine::text`. If those two came from different places a removal
    /// would be drawn with the sign of an addition, or the number beside
    /// it would count something other than what is printed.
    #[test]
    fn the_diff_view_draws_the_views_own_rows_in_order() {
        let mut view = SessionView::new();
        view.show_diff(
            "f.txt",
            "keep\ndrop me\nkeep too\n",
            "keep\nadd me\nkeep too\n",
        );
        let buffer = draw_view(&view, 80, 24);
        let text = text_of(&buffer);

        let rows_of_view: Vec<&str> = view.diff().rows().iter().map(|line| line.text()).collect();
        assert_eq!(rows_of_view[0], "--- f.txt", "headers name the file");
        // Located by content rather than by index: the property is that
        // the panel shows the rows the view holds, and an index would be
        // asserting a row order this test has no stake in.
        let at = |needle: &str| {
            rows_of_view
                .iter()
                .position(|row| *row == needle)
                .unwrap_or_else(|| panic!("{needle:?} is not one of the rows: {rows_of_view:?}"))
        };
        assert!(
            at("drop me") < at("add me"),
            "a removal precedes its addition"
        );

        // The sign beside each printed row is the one that row carries.
        let rows_with = |needle: &str| {
            (0..buffer.area.height)
                .find(|y| {
                    (0..buffer.area.width)
                        .map(|x| buffer[(x, *y)].symbol())
                        .collect::<String>()
                        .contains(needle)
                })
                .unwrap_or_else(|| panic!("{needle:?} is not on screen:\n{text}"))
        };
        let removed = rows_with("drop me");
        let added = rows_with("add me");
        let header = rows_with("--- f.txt");
        // By colour anywhere on the row rather than by column: the column
        // is a layout detail, and what is being asserted is that the
        // removal carries the removal's colour wherever it is drawn.
        let has_colour = |row: u16, colour: Color| {
            (0..buffer.area.width).any(|x| buffer[(x, row)].style().fg == Some(colour))
        };
        assert!(
            has_colour(removed, Color::Red),
            "a removed row is drawn in red:\n{text}"
        );
        assert!(
            !has_colour(removed, Color::Green),
            "and not in the colour of an addition:\n{text}"
        );
        assert!(
            has_colour(added, Color::Green),
            "an added row is drawn in green:\n{text}"
        );
        assert!(
            !has_colour(added, Color::Red),
            "and not in the colour of a removal:\n{text}"
        );
        assert!(
            !has_colour(header, Color::Red) && !has_colour(header, Color::Green),
            "a header is neither a removal nor an addition:\n{text}"
        );
    }

    /// The help panel shows the view's entries, grouped, coloured, and
    /// scrollable — and stops at the end rather than past it.
    #[test]
    fn the_help_panel_groups_the_entries_it_is_given_and_stops_at_the_end() {
        let mut view = SessionView::new();
        view.show_help(many_commands());
        assert!(view.help_is_open(), "showing help opens it");

        let buffer = draw_view(&view, 80, 24);
        let text = text_of(&buffer);
        assert!(text.contains("Navigation commands"), "a heading:\n{text}");
        assert!(text.contains("  /nav0"), "and a command:\n{text}");
        assert!(
            text.contains("[surface=session; trust=builtin]"),
            "and its markers while they fit:\n{text}"
        );

        // Headings are drawn where the category changes, so the first
        // heading follows the first entry and the panel is never headed by
        // a category with nothing under it.
        let rows_with = |needle: &str| {
            (0..buffer.area.height)
                .find(|y| {
                    (0..buffer.area.width)
                        .map(|x| buffer[(x, *y)].symbol())
                        .collect::<String>()
                        .contains(needle)
                })
                .unwrap_or_else(|| panic!("{needle:?} is not on screen:\n{text}"))
        };
        let first_command = rows_with("  /nav0");
        assert!(
            first_command > rows_with("Navigation commands"),
            "a heading is drawn above the entries it heads:\n{text}"
        );

        // A destructive command's markers are red; an ordinary one's dim.
        let destructive = rows_with("  /diff");
        let ordinary = rows_with("  /nav0");
        assert_ne!(
            buffer[(3, destructive)].style().fg,
            buffer[(3, ordinary)].style().fg,
            "a destructive command's name is coloured differently:\n{text}"
        );

        // And the window is clamped, so scrolling to the end still shows
        // the last commands rather than blank space.
        let total = view.help().row_count();
        // The same number the driver computes, so the fixture is bound by
        // the rule the real key path uses rather than by a literal.
        let body = crate::layout::overlay_body_height(transcript_height(&view));
        assert!(
            total > usize::from(body),
            "the fixture needs more rows than the window"
        );
        view.help_mut().scroll_by(i16::MAX, body);
        assert_eq!(
            view.help().scroll(),
            u16::try_from(total)
                .unwrap_or(u16::MAX)
                .saturating_sub(body),
            "scrolling past the end stops at the end"
        );
        let end = text_of(&draw_view(&view, 80, 24));
        assert!(
            end.contains("/edit"),
            "the last command is on screen at the end, and nothing is blank:\n{end}"
        );
        assert!(
            end.contains("TrustPolicy commands"),
            "and so is the category that heads it:\n{end}"
        );

        // Closing takes it off the screen entirely.
        view.close_help();
        assert!(!view.help_is_open());
        let closed = text_of(&draw_view(&view, 80, 24));
        assert!(
            !closed.contains("Navigation commands"),
            "a closed help panel draws nothing:\n{closed}"
        );
    }

    /// A row whose markers do not fit drops them whole.
    ///
    /// A clipped `[surface=session; trust` reads as a command with no
    /// trust level, which is exactly the reading the marker exists to
    /// prevent — and it is a *plausible* reading, so nothing downstream
    /// would catch it.
    #[test]
    fn a_help_row_that_does_not_fit_drops_its_markers_whole() {
        let mut view = SessionView::new();
        view.show_help(vec![HelpEntry {
            category: "TrustPolicy".into(),
            name: "edit".into(),
            argument: "<path> :: <old> :: <new>".into(),
            summary: "propose a file edit".into(),
            surface: "session".into(),
            trust: "approval".into(),
            destructive: true,
        }]);
        let text = text_of(&draw_view(&view, 80, 24));
        assert!(
            text.contains("propose a file edit"),
            "the command itself is on screen:\n{text}"
        );
        assert!(
            !text.contains("trust"),
            "and the markers are dropped rather than clipped mid-word:\n{text}"
        );
        assert!(
            !text.contains("surface=session;"),
            "no half-written marker block either:\n{text}"
        );
    }

    /// Enough commands to scroll, across three categories.
    fn many_commands() -> Vec<HelpEntry> {
        let one = |category: &str, name: &str, trust: &str, destructive: bool| HelpEntry {
            category: category.into(),
            name: name.into(),
            argument: String::new(),
            summary: format!("run {name}"),
            surface: "session".into(),
            trust: trust.into(),
            destructive,
        };
        // A destructive command first, so it is above the fold at scroll
        // zero and the colouring can be compared without scrolling.
        vec![one("Navigation", "diff", "approval", true)]
            .into_iter()
            .chain((0..12).map(|n| one("Navigation", &format!("nav{n}"), "builtin", false)))
            .chain((0..6).map(|n| one("Tools", &format!("tool{n}"), "builtin", false)))
            .chain([one("TrustPolicy", "edit", "approval", true)])
            .collect()
    }
}
