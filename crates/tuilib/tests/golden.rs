//! The golden gate: every named state, cell for cell.
//!
//! Everything else in this crate's fixtures asks a question — is the tag
//! there, does the row count agree, does the window land on the right
//! rows. Those questions are answered by looking for something, and a
//! frame can be wrong in a place nobody thought to look for. A golden
//! gate asks the other kind of question: *is this frame exactly this
//! frame*, so a change to any cell of any named state is a failure
//! whether or not anyone knew to assert about it.
//!
//! The encoding is per cell and includes the style, not just the glyph.
//! A text-only golden would be blind to a colour change, and a colour
//! change is a change: `Mark::Code` is drawn in a distinct colour
//! precisely so it is visible, and nothing else in the suite would notice
//! if it were dropped.
//!
//! No TTY is involved anywhere. `TestBackend` is an in-memory grid, so
//! this runs headless in CI, and it needs no terminal to restore.
//!
//! Regenerating is explicit and never implicit:
//!
//! ```sh
//! WISP_UPDATE_GOLDENS=1 cargo test -p tui --test golden
//! ```
//!
//! A gate that silently rewrote itself would be a gate that agreed with
//! whatever the code did today, which is the one thing a golden gate is
//! not.

use std::fs;
use std::path::{Path, PathBuf};

use frontend::view::{
    ActivityPhase, CompletionCandidate, HelpEntry, PaletteCommand, SessionView, StatusSnapshot,
    StripState, ToolStatus,
};
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier, Style};
use ratatui::Terminal;

use tuilib::layout::overlay_body_height;
use tuilib::render::draw_in;
use tuilib::styles::Roles;

/// The size every golden is rendered at. Fixed, because a golden at a
/// fixed size is reviewable in a diff; the resize matrix is a separate
/// fixture that re-derives every frame at every size it names.
const WIDTH: u16 = 80;
const HEIGHT: u16 = 24;

/// One named state: how to build it, and what it is for.
struct State {
    name: &'static str,
    /// What this state exists to pin. Named in the failure output, so a
    /// reviewer reading a red build knows what they are looking at
    /// without opening the file.
    intent: &'static str,
    build: fn() -> SessionView,
    /// The width to draw at, when the state is about a size rather than
    /// about a view. `None` is the golden size.
    width: Option<u16>,
    /// The role table to draw with, when the state is about the roles
    /// rather than about the view. `None` is the default table.
    roles: Option<fn() -> Roles>,
}

/// The default first paint: the start card a fresh root with no login
/// (echo fallback) opens with.
///
/// The card is built by the same builder the session uses, so the
/// words and the shape are the session's; the model and keys values
/// are the ones a fresh root has (no provider, the fullscreen
/// surface's own keys). The session fixtures pin the card's shape and
/// the `startup` goldens pin the rendered rows, wrap included, at full
/// and narrow widths.
fn startup_view() -> SessionView {
    let mut view = SessionView::new();
    view.set_start(frontend::view::start_block(
        &format!("wisp {}", env!("CARGO_PKG_VERSION")),
        "no provider yet — run `wisp login <provider>` for a real AI".to_string(),
        "type to prompt · / commands · Tab completes · ↑/↓ pick · Ctrl+L model · Ctrl+O help · Ctrl+T expand · Esc interrupts a turn · Ctrl+D leaves · `y`/`n` approves".to_string(),
        "Wisp is not a sandbox — run untrusted repos in a container",
    ));
    view.set_status(StatusSnapshot {
        loadout: "coding".into(),
        provider: "echo".into(),
        model: "local".into(),
        thinking: String::new(),
        trust: "undecided".into(),
        policy: "allow+destructive-ask".into(),
        phase: "startup".into(),
        status: "ready".into(),
        hints: "/help · y/n approvals".into(),
        // The strip's second line: a fresh session still knows where
        // it is.
        state: StripState {
            folder: "~/Dev/wisp".into(),
            branch: "main".into(),
            ..StripState::default()
        },
    });
    view
}

fn states() -> Vec<State> {
    vec![
        State {
            name: "empty",
            intent: "a fresh session: no transcript, no strips, composer only",
            build: || {
                let view = SessionView::new();
                view
            },
            width: None,
            roles: None,
        },
        State {
            name: "startup",
            intent: "first paint: one summary line, the grouped strip, the composer hint",
            build: startup_view,
            width: None,
            roles: None,
        },
        State {
            name: "startup-narrow",
            intent: "first paint at 60 columns: the strip drops hints, liveness, and trust before identity and policy",
            build: startup_view,
            width: Some(60),
            roles: None,
        },
        State {
            name: "streaming",
            intent: "a user turn and a partial answer, pinned to the newest rows",
            build: || {
                let mut view = SessionView::new();
                view.push_user("why does the window skip lines?");
                view.begin_assistant();
                view.append_chunk("it counts them from the cached row ");
                view
            },
            width: None,
            roles: None,
        },
        State {
            name: "completion",
            intent: "the completion list under the caret: the candidates, the pick, the argument hint, and where the candidate came from",
            build: || {
                let mut view = SessionView::new();
                view.insert_char('/');
                view.set_completion_candidates(vec![
                    CompletionCandidate::sourced(
                        "/model",
                        "switch the live model",
                        "<provider/model>",
                        "",
                    ),
                    CompletionCandidate::sourced("/models", "list the cached catalogs", "", ""),
                    CompletionCandidate::sourced(
                        "/owner/thing",
                        "do the contributed thing",
                        "<args>",
                        "project",
                    ),
                ]);
                view
            },
            width: None,
            roles: None,
        },
        State {
            name: "tool",
            intent: "the tool strip: what each call acted on, and how it ended",
            build: || {
                let mut view = SessionView::new();
                view.push_user("run the tests");
                view.set_tool_detail("shell", ToolStatus::Done, "cargo test --workspace", "");
                view.set_tool_detail("read", ToolStatus::Running, "crates/corelib/src/lib.rs", "");
                view.set_tool_detail(
                    "write",
                    ToolStatus::Failed,
                    "notes.txt",
                    "path escapes the plugin root",
                );
                // The settled row carries its duration: the golden pins
                // the words on screen, so a renderer that drops `Took`
                // fails the suite rather than silently changing the strip.
                view.settle_tool(
                    "shell",
                    ToolStatus::Done,
                    std::time::Duration::from_millis(4200),
                );
                view
            },
            width: None,
            roles: None,
        },
        State {
            name: "activity",
            intent: "the run's live state in the composer's top border: the phase, what it acts on, the clock's marker and how long the phase has run, costing no row",
            build: || {
                let mut view = SessionView::new();
                view.push_user("run the tests");
                // The clock is pinned: the marker is read from it, so a
                // golden that carries the border state must not race the
                // frame's own repaints.
                view.set_activity_with_clock(
                    ActivityPhase::Running,
                    Some("bash/run  cargo test --workspace".to_string()),
                    0,
                );
                // The elapsed time is pinned for the same reason the
                // clock is: it is a reading of the frame, and a golden
                // that carries it must not race it.
                view.set_activity_elapsed(std::time::Duration::from_secs(4));
                view
            },
            width: None,
            roles: None,
        },
        State {
            name: "queued",
            intent: "the operator's own messages waiting for the running turn: how many, the chord that takes them back, and the newest one's first line",
            build: || {
                let mut view = SessionView::new();
                view.push_user("run the tests");
                view.set_activity_with_clock(
                    ActivityPhase::Running,
                    Some("bash/run  cargo test --workspace".to_string()),
                    0,
                );
                view.set_queued(vec![
                    "and now the integration tests".to_string(),
                    "then look at the slow one".to_string(),
                ]);
                view
            },
            width: None,
            roles: None,
        },
        State {
            name: "scrollback",
            intent: "the transcript scrollbar: history past the window, the thumb showing how far up the operator has read",
            build: || {
                let mut view = SessionView::new();
                for index in 0..40 {
                    view.push_user(&format!("question {index}"));
                    view.begin_assistant();
                    view.append_chunk("answer");
                }
                // The frame measured forty rows above the window, and
                // the operator read twenty up: the thumb sits between
                // the track's ends rather than at either.
                view.set_max_scroll(40);
                view.scroll_up(20);
                view
            },
            width: None,
            roles: None,
        },
        State {
            name: "activity-narrow",
            intent: "the live state in the border at 60 columns: the subject gives up columns, the clock and the elapsed time do not",
            build: || {
                let mut view = SessionView::new();
                view.push_user("run the tests");
                view.set_activity_with_clock(
                    ActivityPhase::Running,
                    Some("bash/run  cargo test --workspace".to_string()),
                    0,
                );
                // The elapsed time is pinned for the same reason the
                // clock is: it is a reading of the frame, and a golden
                // that carries it must not race it.
                view.set_activity_elapsed(std::time::Duration::from_secs(4));
                view
            },
            width: Some(60),
            roles: None,
        },
        State {
            name: "error",
            intent: "an error banner above the transcript",
            build: || {
                let mut view = SessionView::new();
                view.push_user("go on");
                view.begin_assistant();
                view.append_chunk("the plugin exited");
                view.show_error("shell exited 2");
                view
            },
            width: None,
            roles: None,
        },
        State {
            name: "approval",
            intent: "a pending tool permission, which outranks the banner",
            build: || {
                let mut view = SessionView::new();
                view.push_user("remove the scratch directory");
                view.show_permission("shell", "rm -rf /tmp/wisp-scratch", true, true);
                view
            },
            width: None,
            roles: None,
        },
        State {
            name: "palette",
            intent: "the command palette open over a session with content",
            build: || {
                let mut view = SessionView::new();
                view.push_user("what can I do here?");
                view.set_palette_commands(palette_commands());
                view.open_palette();
                view
            },
            width: None,
            roles: None,
        },
        State {
            name: "markdown",
            intent: "the assistant subset drawn: heading, emphasis, code, quote",
            build: || {
                let mut view = SessionView::new();
                view.begin_assistant();
                view.append_chunk(
                    "## Summary\nplain **bold** and *italic* and `cargo test`\n> a quote\n- a bullet",
                );
                view
            },
            width: None,
            roles: None,
        },
        State {
            name: "help",
            intent: "the help overlay: category headings, commands, markers",
            build: || {
                let mut view = SessionView::new();
                view.push_user("what can I do here?");
                view.show_help(sample_help());
                view
            },
            width: None,
            roles: None,
        },
        State {
            name: "help-narrow",
            intent: "the same reference below the panel's width floor: nothing at all",
            build: || {
                let mut view = SessionView::new();
                view.show_help(sample_help());
                view
            },
            width: Some(30),
            roles: None,
        },
        State {
            name: "help-scrolled",
            intent: "the same reference scrolled into its middle",
            build: || {
                let mut view = SessionView::new();
                view.show_help(long_help());
                // Scrolled by the rule the driver uses, and by more than
                // zero: a "scrolled" golden that did not scroll would pin
                // the unscrolled frame under a misleading name.
                view.help_mut().scroll_by(8, overlay_body_height(21));
                view
            },
            width: None,
            roles: None,
        },
        State {
            name: "diff",
            intent: "the diff view: headers, context, removals, additions",
            build: || {
                let mut view = SessionView::new();
                view.push_user("rename the helper");
                view.show_diff(
                    "src/registry.rs",
                    "fn stage(plugin) {\n    plugin.load();\n    plugin.check();\n}\n",
                    "fn stage(plugin) -> Result<()> {\n    plugin.load();\n    plugin.check();\n    Ok(())\n}\n",
                );
                view
            },
            width: None,
            roles: None,
        },
        State {
            name: "diff-narrow",
            intent: "the same diff in a window too narrow to draw it: nothing at all",
            build: || {
                let mut view = SessionView::new();
                view.show_diff("a.txt", "one\n", "two\n");
                view
            },
            width: Some(24),
            roles: None,
        },
        State {
            name: "diff-unchanged",
            intent: "an identical pair of inputs reports no change rather than a whole-file diff",
            build: || {
                let mut view = SessionView::new();
                view.show_diff("a.txt", "one\ntwo\n", "one\ntwo\n");
                view
            },
            width: None,
            roles: None,
        },
        State {
            name: "status",
            intent: "every strip at once: tools, banner, permission and status",
            build: || {
                let mut view = SessionView::new();
                view.push_user("everything at once");
                view.begin_assistant();
                view.append_chunk("working on it");
                view.set_tool("shell", ToolStatus::Done);
                view.show_error("one call failed");
                view.show_permission("shell", "rm -rf /tmp/x", true, true);
                view.set_status(StatusSnapshot {
                    loadout: "default".into(),
                    provider: "local".into(),
                    model: "none".into(),
                    thinking: String::new(),
                    trust: "trusted".into(),
                    policy: "ask".into(),
                    phase: "run".into(),
                    status: "streaming".into(),
                    hints: String::new(),
                    state: strip_state(),
                });
                view
            },
            width: None,
            roles: None,
        },
        State {
            name: "strip",
            intent: "the strip's two lines: the identity line and the state line, with every fact the state carries",
            build: || {
                let mut view = SessionView::new();
                view.set_status(StatusSnapshot {
                    loadout: "coding".into(),
                    provider: "openai".into(),
                    model: "gpt-4o".into(),
                    thinking: String::new(),
                    trust: "undecided".into(),
                    policy: "allow+destructive-ask".into(),
                    phase: "run".into(),
                    status: "streaming".into(),
                    hints: String::new(),
                    state: strip_state(),
                });
                view
            },
            width: None,
            roles: None,
        },
        State {
            name: "strip-narrow",
            intent: "the same strip at 60 columns: the spend goes before the place does",
            build: || {
                let mut view = SessionView::new();
                view.set_status(StatusSnapshot {
                    loadout: "coding".into(),
                    provider: "openai".into(),
                    model: "gpt-4o".into(),
                    thinking: String::new(),
                    trust: "undecided".into(),
                    policy: "allow+destructive-ask".into(),
                    phase: "run".into(),
                    status: "streaming".into(),
                    hints: String::new(),
                    state: strip_state(),
                });
                view
            },
            width: Some(60),
            roles: None,
        },
        State {
            name: "monochrome",
            intent: "the two roles told apart by shape at a monochrome terminal: the operator's message is a reversed band, the assistant's row is plain",
            build: || {
                let mut view = SessionView::new();
                view.push_user("a pasted message, long enough to be a wall");
                view.begin_assistant();
                view.append_chunk("the answer");
                view
            },
            width: None,
            roles: Some(|| shipped_theme_roles("mono")),
        },
        State {
            name: "github-dark",
            intent: "the GitHub-inspired dark theme on a real transcript: the operator's message is a block on the raised field, the assistant's row is plain white, the system's is the muted grey",
            build: || {
                let mut view = SessionView::new();
                view.push_user("a pasted message, long enough to be a wall");
                view.begin_assistant();
                view.append_chunk("the answer");
                view.push_system("a system line, in the muted grey");
                view
            },
            width: None,
            roles: Some(|| shipped_theme_roles("github-dark")),
        },
    ]
}

/// The state line's facts, every one of them present.
///
/// The strip's second line carries six facts, and each one drops out
/// when it is unknown. A fixture with all six is what pins the
/// wording; the empty ones are pinned by the unit tests.
fn strip_state() -> StripState {
    StripState {
        folder: "~/Dev/wisp".into(),
        branch: "main".into(),
        session: "parity".into(),
        tokens_in: 12_300,
        tokens_out: 4_500,
        cost_micro: 12_000,
        context_used: 12_300,
        context_window: Some(200_000),
    }
}

/// The shipped theme, as the renderer sees it.
///
/// This is the table the operator gets at the terminal: the theme
/// file, read from the workspace rather than restated here, so the
/// golden pins the theme that ships and not a table that merely
/// resembles it. A colour that leaked into the monochrome theme
/// would show up here as a colour on the frame, and a colour the
/// GitHub-inspired theme does not carry would show up here too.
fn shipped_theme_roles(name: &str) -> Roles {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("dist")
        .join("themes")
        .join(format!("{name}.toml"));
    let body = fs::read_to_string(&path).expect("the shipped theme is readable");
    let (overlay, errors) = tuilib::styles::parse_overlay_with_errors(&body);
    assert!(
        errors.is_empty(),
        "the shipped {name} theme parses: {errors:?}"
    );
    Roles::defaults().merged_with_overlay(overlay)
}

/// A small command reference with the shapes that matter: a heading
/// change, an empty argument slot, and a destructive command whose
/// markers are red rather than dim.
fn sample_help() -> Vec<HelpEntry> {
    vec![
        HelpEntry {
            category: "Navigation".into(),
            name: "diff".into(),
            argument: String::new(),
            summary: "show view versus journal state".into(),
            surface: "session".into(),
            trust: "builtin".into(),
            destructive: false,
        },
        HelpEntry {
            category: "Navigation".into(),
            name: "help".into(),
            argument: String::new(),
            summary: "list commands".into(),
            surface: "session".into(),
            trust: "builtin".into(),
            destructive: false,
        },
        HelpEntry {
            category: "TrustPolicy".into(),
            name: "edit".into(),
            argument: "<path> :: <old> :: <new>".into(),
            summary: "propose a file edit".into(),
            surface: "session".into(),
            trust: "approval".into(),
            destructive: true,
        },
    ]
}

/// A reference long enough to scroll, so the scrolled golden shows a
/// window part-way down rather than the whole list under a misleading
/// name.
fn long_help() -> Vec<HelpEntry> {
    let one = |category: &str, name: &str, trust: &str, destructive: bool| HelpEntry {
        category: category.into(),
        name: name.into(),
        argument: String::new(),
        summary: format!("run {name}"),
        surface: "session".into(),
        trust: trust.into(),
        destructive,
    };
    let mut entries: Vec<HelpEntry> = (0..14)
        .map(|n| one("Navigation", &format!("nav{n}"), "builtin", false))
        .collect();
    entries.extend((0..8).map(|n| one("Tools", &format!("tool{n}"), "builtin", false)));
    entries.push(one("TrustPolicy", "edit", "approval", true));
    entries
}

/// Built-in commands with a deliberate spread of shapes: one with a key
/// binding, one flagged dangerous, one empty argument slot.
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
            "path",
            "trust a directory",
            "navigation",
            "project",
            "builtin",
            false,
        ),
    ]
}

fn golden_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("golden")
}

fn golden_path(name: &str) -> PathBuf {
    golden_dir().join(format!("{name}.snap"))
}

/// Draw a view at the golden size, with no terminal anywhere.
fn draw(view: &SessionView) -> Buffer {
    draw_at(view, WIDTH, HEIGHT)
}

fn draw_at(view: &SessionView, width: u16, height: u16) -> Buffer {
    draw_at_with(view, width, height, &Roles::defaults())
}

/// Draw a view at a size with a role table of the fixture's choosing.
fn draw_at_with(view: &SessionView, width: u16, height: u16, roles: &Roles) -> Buffer {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).expect("a test backend opens without a TTY");
    terminal
        .draw(|frame| {
            draw_in(frame, view, frame.area(), roles);
        })
        .expect("the frame draws");
    terminal.backend().buffer().clone()
}

/// A short, stable name for a colour.
///
/// First letters collide (`Red`/`Reset`, `Gray`/`Green`), so each named
/// colour gets its own token. An exact colour is spelled out as
/// `Cx` plus its six hex digits, because the default theme's accent is
/// painted as 24-bit teal and a golden that collapsed it to one
/// anonymous token would not notice a change from `#2dd4bf` to any
/// other exact colour.
fn colour_token(colour: Color) -> String {
    match colour {
        Color::Reset => "Rs",
        Color::Black => "Bk",
        Color::Red => "Rd",
        Color::Green => "Gn",
        Color::Yellow => "Yl",
        Color::Blue => "Bu",
        Color::Magenta => "Mg",
        Color::Cyan => "Cy",
        Color::Gray => "Gy",
        Color::DarkGray => "Dg",
        Color::LightRed => "Lr",
        Color::LightGreen => "Lg",
        Color::LightYellow => "Ly",
        Color::LightBlue => "Lb",
        Color::LightMagenta => "Lm",
        Color::LightCyan => "Lc",
        Color::White => "Wh",
        Color::Rgb(red, green, blue) => return format!("Cx{red:02x}{green:02x}{blue:02x}"),
        Color::Indexed(index) => return format!("Ci{index:02x}"),
    }
    .to_string()
}

fn style_token(style: Style) -> String {
    if style == Style::default() {
        return "d".to_string();
    }
    let foreground = style.fg.map_or_else(|| "-".to_string(), colour_token);
    let background = style.bg.map_or_else(|| "-".to_string(), colour_token);
    let mut modifiers = String::new();
    for (bit, letter) in [
        (Modifier::BOLD, 'B'),
        (Modifier::ITALIC, 'I'),
        (Modifier::DIM, 'D'),
        (Modifier::REVERSED, 'R'),
        (Modifier::CROSSED_OUT, 'X'),
        (Modifier::SLOW_BLINK, 's'),
        (Modifier::RAPID_BLINK, 'f'),
    ] {
        if style.add_modifier.contains(bit) {
            modifiers.push(letter);
        }
    }
    if modifiers.is_empty() {
        modifiers.push('-');
    }
    format!("{foreground}-{background}-{modifiers}")
}

/// Escape the three characters the run encoding uses, so a frame
/// containing them cannot forge a run boundary.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '\\' => out.push_str("\\\\"),
            ']' => out.push_str("\\]"),
            '|' => out.push_str("\\|"),
            other => out.push(other),
        }
    }
    out
}

/// The whole frame as text: one line per row, one run per style change.
///
/// Runs rather than one entry per cell, because a bordered row is three
/// runs and 80 entries would bury the change a reviewer is looking for.
/// The loss is bounded and declared: a golden catches every cell whose
/// *glyph or style* differs, not a style change that produces an
/// identical glyph in an identical run — which is not a change a reader
/// could see either.
fn encode(buffer: &Buffer) -> String {
    let mut out = format!("# {}x{}\n", buffer.area.width, buffer.area.height);
    for y in 0..buffer.area.height {
        out.push_str(&format!("row {y:02} | "));
        let mut run: Option<(String, String)> = None;
        for x in 0..buffer.area.width {
            let cell = &buffer[(x, y)];
            let style = style_token(cell.style());
            let symbol = cell.symbol();
            match &mut run {
                Some((open, text)) if *open == style => text.push_str(symbol),
                _ => {
                    if let Some((open, text)) = run.take() {
                        out.push_str(&format!("{open}[{}] ", escape(&text)));
                    }
                    run = Some((style, symbol.to_string()));
                }
            }
        }
        if let Some((open, text)) = run {
            out.push_str(&format!("{open}[{}]", escape(&text)));
        }
        out.push('\n');
    }
    out
}

/// Where two frames first differ, named the way a person would say it.
///
/// A golden failure that says "row 12 differs" sends a reviewer hunting;
/// one that says "row 12, column 41, d[?] vs Cy[?]" sends them straight
/// there.
fn first_difference(left: &str, right: &str) -> String {
    let left: Vec<&str> = left.lines().collect();
    let right: Vec<&str> = right.lines().collect();
    for (index, (one, other)) in left.iter().zip(right.iter()).enumerate() {
        if one != other {
            let column = one
                .chars()
                .zip(other.chars())
                .position(|(a, b)| a != b)
                .unwrap_or(0);
            return format!(
                "row {index:02}, character {column}: snapshot {one:?} vs drawn {other:?}"
            );
        }
    }
    if left.len() == right.len() {
        return "the frames differ only in their trailing bytes".to_string();
    }
    let (shorter, longer, at) = if left.len() < right.len() {
        (left.len(), right.len(), left.len())
    } else {
        (right.len(), left.len(), right.len())
    };
    let _ = shorter;
    format!(
        "the snapshot has {at} rows and the frame has {longer} rows; \
         the snapshot stops at {:?}",
        left.get(at).copied().unwrap_or("<end of file>")
    )
}

/// Every named state matches its snapshot, cell for cell.
#[test]
fn every_named_state_matches_its_golden() {
    let updating = std::env::var_os("WISP_UPDATE_GOLDENS").is_some();
    let mut failures = Vec::new();
    for state in states() {
        let (width, height) = (state.width.unwrap_or(WIDTH), HEIGHT);
        let roles = match state.roles {
            Some(make) => make(),
            None => Roles::defaults(),
        };
        let drawn = encode(&draw_at_with(&(state.build)(), width, height, &roles));
        let path = golden_path(state.name);
        if updating {
            fs::create_dir_all(golden_dir()).expect("the golden directory is created");
            write_atomically(&path, &drawn);
            continue;
        }
        let Ok(snapshot) = fs::read_to_string(&path) else {
            failures.push(format!(
                "{}: no snapshot at {}. Regenerate with \
                 WISP_UPDATE_GOLDENS=1 cargo test -p tui --test golden",
                state.name,
                path.display()
            ));
            continue;
        };
        if snapshot != drawn {
            failures.push(format!(
                "{} ({}):\n  {}",
                state.name,
                state.intent,
                first_difference(&snapshot, &drawn)
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "golden frames differ from the surface ({}/{} states):\n\n{}\n\
         If the change is intended, regenerate with \
         WISP_UPDATE_GOLDENS=1 cargo test -p tui --test golden and read \
         the diff before committing it.",
        failures.len(),
        states().len(),
        failures.join("\n\n")
    );
}

/// A golden's sensitivity is itself a pinned property.
///
/// Every other fixture in this crate can be satisfied by a frame that is
/// wrong somewhere nobody thought to look for. That is exactly what the
/// golden gate is for, and it would be the first thing to rot: a
/// comparison that quietly compared less than it claims to — trimmed
/// trailing whitespace, skipped a row, compared only the glyphs — would
/// keep passing while the gate above it stopped meaning anything.
///
/// So this changes one cell of a drawn frame and asserts the comparison
/// rejects it, naming that cell. It fails if the encoder starts ignoring
/// a cell, a row, or a style.
#[test]
fn one_changed_cell_is_rejected_and_named() {
    let mut buffer = draw(&(states()[1].build)());
    let before = encode(&buffer);

    // One cell, in the middle of the frame, changed to a different glyph
    // *and* a different style — the two things a golden is meant to hold.
    let (x, y) = (17u16, 3u16);
    let original = buffer[(x, y)].clone();
    buffer[(x, y)].set_symbol("Z").set_style(
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    );
    let after = encode(&buffer);

    assert_ne!(
        before, after,
        "a one-cell change must change the encoding, or the gate compares \
         less than it claims to"
    );
    let reported = first_difference(&before, &after);
    assert!(
        reported.contains(&format!("row {y:02}")),
        "the difference is named by row: {reported}"
    );

    // And the style alone, with the glyph untouched.
    let mut recoloured = draw(&(states()[1].build)());
    recoloured[(x, y)].set_style(Style::default().fg(Color::LightGreen));
    assert_ne!(
        before,
        encode(&recoloured),
        "a style-only change must change the encoding too; a text-only \
         golden would be blind to it"
    );

    // Sanity in the other direction: the frame is comparable at all, and
    // a change in the very last cell of the very last row is still caught.
    // A gate that only notices changes near the top of the frame is a gate
    // that stops covering the bottom of it.
    let mut at_the_end = draw(&(states()[1].build)());
    at_the_end[(WIDTH - 1, HEIGHT - 1)].set_symbol("Z");
    assert_ne!(
        before,
        encode(&at_the_end),
        "the last cell of the last row is covered too (the cell mutated \
         above at {x},{y} held {:?})",
        original.symbol()
    );
}

/// Snapshot files are written whole or not at all.
///
/// A half-written golden is worse than a missing one: it reads as a
/// deliberate expectation, and the gate passes on it. So the write goes
/// to a temporary file in the same directory and is renamed into place,
/// which is atomic on the same filesystem.
fn write_atomically(path: &Path, contents: &str) {
    let temporary = path.with_extension("snap.tmp");
    fs::write(&temporary, contents).expect("the temporary golden is written");
    fs::rename(&temporary, path).expect("the temporary golden is renamed into place");
}

/// The palette clears the region it covers.
///
/// The palette golden pins a one-line transcript at row 00, so the
/// centred box lands on blank space and a missing `Clear` is invisible
/// there: `Paragraph` writes only the glyphs it owns and
/// `Cell::set_style(Style::default())` is a no-op, so whatever the
/// transcript put under the box survives in both glyph and colour.
/// This fixture fills the rows the box covers and then opens the
/// palette, so a regression is a transcript artifact inside the box.
#[test]
fn the_palette_clears_the_transcript_it_covers() {
    // Every interior cell holds `@` from the transcript, so any cell the
    // palette does not itself write must be cleared to a space. `@`
    // appears nowhere in the palette's chrome.
    let filler = "@".repeat(60);
    let mut view = SessionView::new();
    for _ in 0..12 {
        view.push_user(&filler);
    }
    view.set_palette_commands(palette_commands());
    view.open_palette();
    let buffer = draw(&view);
    // The box `draw_palette` centres at the 80x24 geometry: borders at
    // x=10 and x=69, y=7 and y=12, so the interior is x 11..69, y 8..12.
    let box_area = ratatui::layout::Rect::new(10, 7, 60, 6);
    let mut leaked = Vec::new();
    for y in (box_area.top() + 1)..(box_area.bottom() - 1) {
        let mut tail = String::new();
        for x in (box_area.left() + 1)..(box_area.right() - 1) {
            if buffer[(x, y)].symbol() == "@" {
                tail.push('@');
            }
        }
        if !tail.is_empty() {
            leaked.push(format!("row {y}: {tail}"));
        }
    }
    assert!(
        leaked.is_empty(),
        "the palette box leaked the transcript it covers: {leaked:?}"
    );
}
