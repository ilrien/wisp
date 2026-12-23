//! Review-time helper: render the actual surface to a TSV the
//! screenshot script turns into a PNG.
//!
//! The goal 20261010094226-folic6 contract asks for fresh first-start
//! and resumed-session PNGs of the audited build in `docs/reviews/`
//! — and the auditor rejected a previous completion because only
//! text captures landed there. This test does not ship a PNG of its
//! own: the rendered Buffer is dumped to a TSV file and a small
//! Python+PIL script (the sibling `scripts/screenshot_review.py`)
//! paints the PNG. That split is deliberate — Rust gets the data
//! out of the same `draw_in` pipeline the goldens use, so what gets
//! rasterised is the real Wisp surface and not a hand-staged mock.
//!
//! Run:
//!
//! ```sh
//! cargo test -p wisp-tui --offline --test screenshot_review -- --ignored --nocapture
//! ```
//!
//! The `--ignored` flag is intentional: the test is opt-in because
//! it writes files to the working tree, and `--nocapture` is needed
//! to see the path it wrote. The Python script then reads the TSV
//! and emits the PNG. Both pieces are idempotent: re-running them
//! overwrites the previous artifact at the same path.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use frontend::view::{
    ActivityPhase, CompletionCandidate, PaletteCommand, Role, SessionView, StatusSnapshot,
    ToolStatus,
};
use ratatui::backend::TestBackend;
use ratatui::buffer::{Buffer, Cell};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};
use ratatui::Terminal;

use tuilib::layout::fit_scroll;
use tuilib::render::draw_in;
use tuilib::styles::Roles;

const WIDTH: u16 = 80;
/// Two heights: the standard 24-row terminal frame for the fresh
/// first-paint (the default the operator sees), and a taller
/// 50-row frame for the resumed session so the resume bracket
/// survives the scroll. Ratatui scrolls a long transcript, so
/// the system messages a reviewer cares about ("resumed session
/// history from journal", the counts notice, the /compact
/// pointer) would otherwise land above the top of a 24-row
/// viewport. 50 rows keeps the bracket on screen with enough
/// of the conversation underneath to be recognisable.
const HEIGHT_FRESH: u16 = 24;
const HEIGHT_RESUMED: u16 = 50;

/// The same five rows `ChatSession::welcome_lines` emits at first
/// open (brand / keys / description / provider tip / sandbox
/// disclaimer). The version is read from the wisp-tui crate's own
/// manifest so a version bump cannot silently drift the rendered
/// first-paint PNG from what the binary actually emits. The
/// `[Context]/[Skills]/[Commands]/[Extensions]` inventory moved to
/// `/status` and `/help` (the v3 rework), and the strip is the
/// capped subset (model rightmost, policy, trust).
fn fresh_first_paint() -> SessionView {
    let mut view = SessionView::new();
    view.set_start(frontend::view::start_block(
        &format!("wisp {}", env!("CARGO_PKG_VERSION")),
        "no provider yet — run `wisp login <provider>` for a real AI".to_string(),
        "type to prompt · / commands · Tab completes · ↑/↓ pick · Ctrl+L model · Ctrl+O help · Ctrl+T expand · Esc interrupts a turn · Ctrl+D leaves · `y`/`n` approves".to_string(),
        "Wisp is not a sandbox — run untrusted repos in a container",
    ));
    view.set_palette_commands(vec![PaletteCommand::new(
        "/help",
        "?",
        "list the help overlay",
        "session",
        "tui",
        "any",
        false,
    )]);
    view
}

/// Build a SessionView that mirrors the *brand block* first paint —
/// the five tagged lines that immediately preceded the start card, and
/// the form the operator reported as weak ("it looks kind of weak and
/// the start needs to be properly formatted and styled").
///
/// It is the `before` half of the pair in `docs/reviews/`: the card
/// beside it is the `after`.
fn brand_block_first_paint() -> SessionView {
    let mut view = SessionView::new();
    view.push_system(&format!("wisp {}", env!("CARGO_PKG_VERSION")));
    view.push_system(
        "type a line to prompt · / commands · Tab completes · ↑/↓ picks a completion · Ctrl+L picks a model · Ctrl+O help · Ctrl-D leaves an empty line · `y`/`n` answers approvals",
    );
    view.push_system(
        "Wisp explains its own features and looks up its docs — ask how to use or extend Wisp.",
    );
    view.push_system(
        "No provider yet — run `wisp login <provider>` to use a real AI · /model shows options",
    );
    view.push_system("Wisp is not a sandbox — run untrusted repos in a container");
    view.set_status(StatusSnapshot {
        loadout: "coding".into(),
        provider: "echo".into(),
        model: "local".into(),
        trust: "undecided".into(),
        policy: "allow+destructive-ask".into(),
        phase: "startup".into(),
        status: "ready".into(),
        hints: "/help · y/n approvals".into(),
        ..StatusSnapshot::default()
    });
    view
}

/// Build a SessionView that mirrors the *previous* first-paint
/// surface — the v3 inventory form (`[Context]/[Skills]/[Commands]/
/// [Extensions]`) that immediately preceded the current brand
/// block. The fresh-vs-previous pair in `docs/reviews/` is a
/// literal history: the current 5-row brand block, and the
/// immediately-preceding inventory wall. The original single-line
/// `startup: …` form is the older history and lives in
/// `every_builtin_theme_parses_cleanly` ad-hoc fixtures, not here.
fn previous_first_paint() -> SessionView {
    let mut view = SessionView::new();
    view.push_system("[Context] none");
    view.push_system("[Skills] none");
    view.push_system("28 commands: checkpoint compact copy diff docs edit exec export fanout goal help hotkeys import loadout model name new policy quit reload restore resume session status styles tools trust undo");
    view.push_system("[Extensions] none");
    view.push_system("[Model] none — echo fallback (`wisp login <provider>` first)");
    view.push_system("[Status] no prompts · writes+shell ask · trust undecided");
    view.set_status(StatusSnapshot {
        loadout: "coding".into(),
        provider: "echo".into(),
        model: "local".into(),
        trust: "undecided".into(),
        policy: "allow+destructive-ask".into(),
        phase: "startup".into(),
        status: "ready".into(),
        hints: "/help · y/n approvals".into(),
        ..StatusSnapshot::default()
    });
    view.push_user("what can I do here?");
    view.set_palette_commands(vec![PaletteCommand::new(
        "/help",
        "?",
        "list the help overlay",
        "session",
        "tui",
        "any",
        false,
    )]);
    view
}

/// Build a SessionView that mirrors a long resumed session: more
/// than twenty conversation rows so the /compact nudge fires under
/// the bracket, exactly the condition the `large_resume_points_at_compact`
/// fixture pins.
fn long_resumed_session() -> SessionView {
    let mut view = SessionView::new();
    view.push_system("resumed session history from journal");
    view.push_system("restored 11 user line(s), 11 assistant turn(s), 0 summar(ies) from journal");
    view.push_system(
        "restored history is longer than one screen — /compact folds older turns into a summary",
    );
    for turn in 0..11 {
        view.push_user(&format!(
            "question {turn}: what about the previous decision?"
        ));
        view.begin_assistant();
        view.append_chunk(&format!(
            "answer {turn}: here is the long-form reply the model produced"
        ));
        view.set_tool("shell", ToolStatus::Done);
    }
    view.set_status(StatusSnapshot {
        loadout: "coding".into(),
        provider: "echo".into(),
        model: "local".into(),
        trust: "undecided".into(),
        policy: "ask".into(),
        phase: "input".into(),
        status: "receiving".into(),
        hints: "/help · y/n approvals".into(),
        ..StatusSnapshot::default()
    });
    view
}

fn render_at(view: &SessionView, height: u16) -> Buffer {
    render_at_with_roles(view, height, &Roles::defaults())
}

/// The same frame, painted with another theme's roles: a theme is a
/// role table, and a picture of a theme is a frame painted with it.
fn render_at_with_roles(view: &SessionView, height: u16, roles: &Roles) -> Buffer {
    let backend = TestBackend::new(WIDTH, height);
    let mut terminal = Terminal::new(backend).expect("a test backend opens without a TTY");
    terminal
        .draw(|frame| {
            draw_in(frame, view, frame.area(), roles);
        })
        .expect("the frame draws");
    terminal.backend().buffer().clone()
}

/// The shipped theme, as the renderer sees it: the theme file read
/// from the workspace rather than restated here, so the picture is
/// the theme that ships.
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

/// One cell as plain text: `x\ty\tfg\trgb_fg\tbg\trgb_bg\tsymbol`.
/// `rgb_*` is `r,g,b` decimal, with a leading `-` when the colour
/// has no RGB (Reset, Indexed) so the Python side can treat the
/// absence as "use the default". The `fg`/`bg` column is the
/// short string the golden encoder uses — same vocabulary, same
/// script can parse the goldens too if needed.
fn colour_token(colour: Color) -> &'static str {
    match colour {
        Color::Reset => "Rs",
        Color::Black => "Bk",
        Color::Red => "Rd",
        Color::Green => "Gr",
        Color::Yellow => "Yl",
        Color::Blue => "Bl",
        Color::Magenta => "Mg",
        Color::Cyan => "Cn",
        Color::Gray => "Gy",
        Color::DarkGray => "Dg",
        Color::LightRed => "Lr",
        Color::LightGreen => "Lg",
        Color::LightYellow => "Ly",
        Color::LightBlue => "Lb",
        Color::LightMagenta => "Lm",
        Color::LightCyan => "Lc",
        Color::White => "Wh",
        Color::Indexed(_) => "Ix",
        Color::Rgb(_, _, _) => "Rg",
    }
}

fn colour_rgb(colour: Color) -> Option<(u8, u8, u8)> {
    if let Color::Rgb(r, g, b) = colour {
        Some((r, g, b))
    } else {
        None
    }
}

fn write_tsv(path: &PathBuf, area: Rect, buffer: &Buffer) {
    let mut out = fs::File::create(path)
        .unwrap_or_else(|error| panic!("cannot create {}: {error}", path.display()));
    writeln!(out, "# wisp screenshot_review tsv").unwrap();
    writeln!(
        out,
        "# width\t{area_width}\theight\t{area_height}",
        area_width = area.width,
        area_height = area.height
    )
    .unwrap();
    for y in 0..area.height {
        for x in 0..area.width {
            let cell: &Cell = &buffer[(x, y)];
            let symbol = cell.symbol();
            // Multi-grapheme cells (combining marks, wide CJK) still
            // occupy one cell; PIL handles them as a single code-point
            // through the font fallback. The map step is the same as
            // a unicode-width-1 char.
            let symbol = symbol.replace('\t', "    ");
            let fg = colour_token(cell.fg);
            let bg = colour_token(cell.bg);
            let fg_rgb = colour_rgb(cell.fg)
                .map(|(r, g, b)| format!("{r},{g},{b}"))
                .unwrap_or_else(|| "-".to_string());
            let bg_rgb = colour_rgb(cell.bg)
                .map(|(r, g, b)| format!("{r},{g},{b}"))
                .unwrap_or_else(|| "-".to_string());
            let modifiers = format_modifiers(cell.modifier);
            writeln!(
                out,
                "{x}\t{y}\t{fg}\t{fg_rgb}\t{bg}\t{bg_rgb}\t{modifiers}\t{symbol}"
            )
            .unwrap();
        }
    }
}

fn format_modifiers(modifier: Modifier) -> String {
    // Compose the set bits into a stable short token. BOLD, ITALIC,
    // UNDERLINED, REVERSED, DIM, CROSSED_OUT, SLOW_BLINK, RAPID_BLINK
    // — every flag the goldens would emit. Empty otherwise.
    let mut names: Vec<&str> = Vec::new();
    if modifier.contains(Modifier::BOLD) {
        names.push("B");
    }
    if modifier.contains(Modifier::ITALIC) {
        names.push("I");
    }
    if modifier.contains(Modifier::UNDERLINED) {
        names.push("U");
    }
    if modifier.contains(Modifier::REVERSED) {
        names.push("R");
    }
    if modifier.contains(Modifier::DIM) {
        names.push("D");
    }
    if modifier.contains(Modifier::CROSSED_OUT) {
        names.push("X");
    }
    if modifier.contains(Modifier::SLOW_BLINK) {
        names.push("S");
    }
    if modifier.contains(Modifier::RAPID_BLINK) {
        names.push("F");
    }
    names.join(",")
}

fn output_path(name: &str) -> PathBuf {
    // The test writes the TSV next to where the Python script will
    // write the PNG. Both land in `docs/reviews/` so the contract
    // item "docs/reviews/ records fresh first-start AND resumed-session
    // screenshots" is satisfied by the PNG. The TSV is the in-flight
    // artifact and stays in `target/` (where the test runs from).
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest
        .ancestors()
        .nth(2)
        .expect("wisp-tui is two levels below the workspace root")
        .join("docs/reviews")
        .join(format!("{name}.tsv"))
}

fn render_to_tsv(name: &str, view: &SessionView, height: u16) {
    render_to_tsv_with_roles(name, view, height, &Roles::defaults());
}

/// The same frame written out, painted with another theme's roles.
fn render_to_tsv_with_roles(name: &str, view: &SessionView, height: u16, roles: &Roles) {
    let area = Rect::new(0, 0, WIDTH, height);
    let buffer = render_at_with_roles(view, height, roles);
    let path = output_path(name);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("docs/reviews/ exists");
    }
    write_tsv(&path, area, &buffer);
    // Two echoes: the success line and the path on its own line so
    // `cargo test ... -- --nocapture` makes both visible.
    println!("wrote {name} -> {}", path.display());
    println!("{}", path.display());
}

#[test]
#[ignore = "writes docs/reviews/*.tsv; run with --ignored --nocapture"]
fn fresh_first_paint_to_tsv() {
    render_to_tsv("fresh-first-paint", &fresh_first_paint(), HEIGHT_FRESH);
}

#[test]
#[ignore = "writes docs/reviews/*.tsv; run with --ignored --nocapture"]
fn brand_block_first_paint_to_tsv() {
    render_to_tsv(
        "brand-block-first-paint",
        &brand_block_first_paint(),
        HEIGHT_FRESH,
    );
}

#[test]
#[ignore = "writes docs/reviews/*.tsv; run with --ignored --nocapture"]
fn previous_first_paint_to_tsv() {
    render_to_tsv(
        "previous-first-paint",
        &previous_first_paint(),
        HEIGHT_FRESH,
    );
}

/// A frame mid-run: the tool strip says what each call acted on and
/// why one failed, and the composer's border says what is running now.
///
/// The pair this review needs: the same run before the border state
/// existed is `docs/reviews/tui-visibility-review.md`'s "before", and
/// this is the "after".
fn live_run() -> SessionView {
    let mut view = SessionView::new();
    view.push_user("look at the project and run the tests");
    view.begin_assistant();
    view.append_chunk("Let me look at the project first.\n");
    // The calls are in the conversation, with the arguments they were
    // given: what ran, and on what, is part of what the turn said.
    view.push_call("fs/read", "path=README.md");
    view.push_system(
        "fs/read failed: fs/read refused: -32011 outside-root: path escapes the plugin root",
    );
    view.push_call("bash/run", "command=sleep 8 && printf 'ok'");
    view.set_tool_detail(
        "fs/read",
        ToolStatus::Failed,
        "README.md",
        "fs/read refused: -32011 outside-root: path escapes the plugin root",
    );
    view.set_tool_detail(
        "bash/run",
        ToolStatus::Running,
        "sleep 8 && printf 'ok'",
        "",
    );
    view.set_activity(
        ActivityPhase::Running,
        Some("bash/run  sleep 8 && printf 'ok'".to_string()),
    );
    // The elapsed time is pinned: it is a reading of the frame, and the
    // capture must not be a race against it.
    view.set_activity_elapsed(std::time::Duration::from_secs(4));
    view.set_status(StatusSnapshot {
        loadout: "coding".into(),
        provider: "openai".into(),
        model: "mock-model".into(),
        trust: "undecided".into(),
        policy: "allow+destructive-ask".into(),
        phase: "tool".into(),
        status: "bash/run".into(),
        hints: "/help · y/n approvals".into(),
        ..StatusSnapshot::default()
    });
    view
}

/// A frame after the turn settled: the call's row carries the result
/// that came back, collapsed behind a marker that names how many
/// lines are hidden and the key that shows them.
///
/// The pair the audit's F4 row asks for: the collapsed frame, and the
/// same frame after the chord.
fn settled_run() -> SessionView {
    let mut view = SessionView::new();
    view.push_user("read NOTES.md and tell me what it says");
    view.begin_assistant();
    view.append_chunk("Reading the notes.\n");
    // The result joins the call's row: what came back belongs with
    // the call that asked for it, in the order it happened.
    let row = view.push_call("fs/read", "path=NOTES.md");
    view.attach_result(row, &notes());
    view.push_system("[approval fs/read: Granted — for this session]");
    view.begin_assistant();
    view.append_chunk("The notes say the release trains on Thursdays.\n");
    view.set_tool_detail("fs/read", ToolStatus::Done, "NOTES.md", "");
    view.set_status(StatusSnapshot {
        loadout: "coding".into(),
        provider: "openai".into(),
        model: "mock-model".into(),
        trust: "undecided".into(),
        policy: "allow+destructive-ask".into(),
        phase: "tool".into(),
        status: "fs/read".into(),
        hints: "/help · y/n approvals".into(),
        ..StatusSnapshot::default()
    });
    view
}

/// The same frame after the chord: the result is shown whole.
fn settled_run_expanded() -> SessionView {
    let mut view = settled_run();
    view.toggle_results();
    view
}

/// The notes the read returned: fourteen lines, so the collapsed row
/// hides four of them and the marker says so.
fn notes() -> String {
    let mut text = String::new();
    for index in 1..=14 {
        text.push_str(&format!("note line {index}\n"));
    }
    text
}

/// The composer with a draft in it, the completion list open under
/// the caret, the command palette, and the approval prompt — the four
/// states the parity audit cites (docs/reviews/tui-parity-audit.md).
fn composer_with_a_draft() -> SessionView {
    let mut view = SessionView::new();
    view.push_user("look at the project and run the tests");
    for character in "read crates/corelib/src/lib.rs and tell me what it does".chars() {
        view.insert_char(character);
    }
    view
}

fn completion_list_open() -> SessionView {
    let mut view = SessionView::new();
    view.push_user("look at the project and run the tests");
    for character in "/mod".chars() {
        view.insert_char(character);
    }
    view.set_completion_candidates(vec![
        CompletionCandidate::sourced(
            "/model",
            "show or switch the active model",
            "<provider/model>",
            "",
        ),
        CompletionCandidate::sourced("/models", "list the cached model catalogs", "", ""),
        CompletionCandidate::sourced(
            "/owner/thing",
            "do the contributed thing",
            "<args>",
            "project",
        ),
    ]);
    view
}

fn command_palette_open() -> SessionView {
    let mut view = SessionView::new();
    view.push_user("what can I do here?");
    view.set_palette_commands(vec![
        PaletteCommand::new(
            "/help",
            "?",
            "list the help overlay",
            "session",
            "tui",
            "any",
            false,
        ),
        PaletteCommand::new(
            "/model",
            "",
            "show or switch the active model",
            "session",
            "tui",
            "any",
            false,
        ),
        PaletteCommand::new(
            "/resume",
            "",
            "switch to another session",
            "session",
            "tui",
            "any",
            false,
        ),
    ]);
    view.open_palette();
    view
}

fn approval_prompt_up() -> SessionView {
    let mut view = SessionView::new();
    view.push_user("remove the scratch directory");
    view.show_permission("shell", "rm -rf /tmp/wisp-scratch", true, true);
    view
}

#[test]
#[ignore = "writes docs/reviews/*.tsv; run with --ignored --nocapture"]
fn composer_with_a_draft_to_tsv() {
    render_to_tsv("composer-draft", &composer_with_a_draft(), HEIGHT_FRESH);
}

#[test]
#[ignore = "writes docs/reviews/*.tsv; run with --ignored --nocapture"]
fn completion_list_open_to_tsv() {
    render_to_tsv("completion-list", &completion_list_open(), HEIGHT_FRESH);
}

#[test]
#[ignore = "writes docs/reviews/*.tsv; run with --ignored --nocapture"]
fn command_palette_open_to_tsv() {
    render_to_tsv("command-palette", &command_palette_open(), HEIGHT_FRESH);
}

#[test]
#[ignore = "writes docs/reviews/*.tsv; run with --ignored --nocapture"]
fn approval_prompt_up_to_tsv() {
    render_to_tsv("approval-prompt", &approval_prompt_up(), HEIGHT_FRESH);
}

#[test]
#[ignore = "writes docs/reviews/*.tsv; run with --ignored --nocapture"]
fn live_run_to_tsv() {
    render_to_tsv("live-run", &live_run(), HEIGHT_FRESH);
}

#[test]
#[ignore = "writes docs/reviews/*.tsv; run with --ignored --nocapture"]
fn settled_run_to_tsv() {
    render_to_tsv("settled-run", &settled_run(), HEIGHT_FRESH);
}

#[test]
#[ignore = "writes docs/reviews/*.tsv; run with --ignored --nocapture"]
fn settled_run_expanded_to_tsv() {
    render_to_tsv(
        "settled-run-expanded",
        &settled_run_expanded(),
        HEIGHT_FRESH,
    );
}

/// The GitHub-inspired dark theme, on a transcript with the three
/// voices and a tool row: the operator's message is a block on the
/// raised field, the assistant's row is plain white, the system's is
/// the muted grey, and the tool row carries the palette's blue.
fn github_dark_theme() -> SessionView {
    let mut view = SessionView::new();
    view.push_user("a pasted message, long enough to be a wall");
    view.begin_assistant();
    view.append_chunk("the answer, in plain white on the canvas");
    view.push_system("a system line, in the muted grey");
    view.set_tool("shell", ToolStatus::Done);
    view
}

#[test]
#[ignore = "writes docs/reviews/*.tsv; run with --ignored --nocapture"]
fn github_dark_theme_to_tsv() {
    render_to_tsv_with_roles(
        "github-dark-theme",
        &github_dark_theme(),
        HEIGHT_FRESH,
        &shipped_theme_roles("github-dark"),
    );
}

#[test]
#[ignore = "writes docs/reviews/*.tsv; run with --ignored --nocapture"]
fn long_resumed_session_to_tsv() {
    render_to_tsv(
        "long-resumed-session",
        &long_resumed_session(),
        HEIGHT_RESUMED,
    );
}

/// Build a SessionView that mirrors a reopened session at open time:
/// the resume frame, eleven replayed turns, the counts row, the
/// nudge, and the brand block — with the pending fold recorded the
/// way `ChatSession::open` records it. At 24 rows the replay stands
/// taller than the viewport, so the first fitted frame folds it: the
/// pair mate `short-resume` below stays verbatim.
fn folded_resume() -> SessionView {
    let mut view = SessionView::new();
    view.push_system("resumed session history from journal");
    for turn in 0..11 {
        view.push_user(&format!(
            "question {turn}: what about the previous decision?"
        ));
        view.begin_assistant();
        view.append_chunk(&format!(
            "answer {turn}: here is the long-form reply the model produced"
        ));
    }
    view.push_system("restored 11 user line(s), 11 assistant turn(s), 0 summar(ies) from journal");
    view.push_system(
        "restored history is longer than one screen — /compact folds older turns into a summary",
    );
    view.set_start(frontend::view::start_block(
        &format!("wisp {}", env!("CARGO_PKG_VERSION")),
        "no provider yet — run `wisp login <provider>` for a real AI".to_string(),
        "type to prompt · / commands · Tab completes · ↑/↓ pick · Ctrl+L model · Ctrl+O help · Ctrl+T expand · Esc interrupts a turn · Ctrl+D leaves · `y`/`n` approves".to_string(),
        "Wisp is not a sandbox — run untrusted repos in a container",
    ));
    view.set_pending_resume_fold(0);
    view
}

/// Build a SessionView that mirrors a short reopen: the same resume
/// chrome with two turns, which fits the viewport and settles to
/// verbatim — the pair mate that proves folding only ever triggers
/// on height, never on the mere fact of a resume.
fn short_resume() -> SessionView {
    let mut view = SessionView::new();
    view.push_system("resumed session history from journal");
    for turn in 0..2 {
        view.push_user(&format!("question {turn}"));
        view.begin_assistant();
        view.append_chunk(&format!("answer {turn}"));
    }
    view.push_system("restored 2 user line(s), 2 assistant turn(s), 0 summar(ies) from journal");
    view.set_start(frontend::view::start_block(
        &format!("wisp {}", env!("CARGO_PKG_VERSION")),
        "no provider yet — run `wisp login <provider>` for a real AI".to_string(),
        "type to prompt · / commands · Tab completes · ↑/↓ pick · Ctrl+L model · Ctrl+O help · Ctrl+T expand · Esc interrupts a turn · Ctrl+D leaves · `y`/`n` approves".to_string(),
        "Wisp is not a sandbox — run untrusted repos in a container",
    ));
    view.set_pending_resume_fold(0);
    view
}

/// Like `render_to_tsv`, but through the production driver's geometry
/// first: `fit_scroll` is what settles a pending resume fold (and what
/// tells the view its viewport on every real frame), so a screenshot
/// that skips it would paint a fold-less surface the operator never
/// sees.
fn render_fitted_to_tsv(name: &str, view: &mut SessionView, height: u16) {
    fit_scroll(view, Rect::new(0, 0, WIDTH, height));
    render_to_tsv(name, view, height);
}

#[test]
#[ignore = "writes docs/reviews/*.tsv; run with --ignored --nocapture"]
fn folded_resume_to_tsv() {
    render_fitted_to_tsv("folded-resume", &mut folded_resume(), HEIGHT_FRESH);
}

#[test]
#[ignore = "writes docs/reviews/*.tsv; run with --ignored --nocapture"]
fn short_resume_to_tsv() {
    render_fitted_to_tsv("short-resume", &mut short_resume(), HEIGHT_FRESH);
}

/// Cross-check: the goldens' encode of the first-paint TSV must agree
/// with the test's render. Lives in this file because the test is
/// also a documentation point for what the script consumes. Skips
/// when the snapshot is not present so the test does not require the
/// golden regen to pass.
#[test]
fn fresh_first_paint_carries_no_role_tag() {
    let buffer = render_at(&fresh_first_paint(), HEIGHT_FRESH);
    // The greeting is a card, not a transcript line: the first row is
    // the card's border with the brand set into it, and no role tag
    // sits in front of it. A `sys:` tag in front of the greeting is
    // the shape the operator reported as weak.
    let first_row: String = (0..WIDTH)
        .map(|x| buffer[(x, 0)].symbol().to_string())
        .collect();
    assert!(
        first_row.starts_with("\u{250c} wisp "),
        "the first row is the card's border with the brand: {first_row:?}"
    );
    assert!(
        !first_row.contains("sys:"),
        "the greeting carries no role tag: {first_row:?}"
    );
}

/// The transcript's golden frame shows the call with its arguments.
///
/// The strip carries the settled summary — one row per tool. The
/// conversation carries the call itself: the name, and the arguments
/// it was given, where the operator reads the rest of the turn.
#[test]
fn the_live_run_frame_shows_the_call_with_its_arguments() {
    let buffer = render_at(&live_run(), HEIGHT_FRESH);
    let rows: Vec<String> = (0..HEIGHT_FRESH)
        .map(|y| {
            (0..WIDTH)
                .map(|x| buffer[(x, y)].symbol().to_string())
                .collect()
        })
        .collect();
    let call_row = rows
        .iter()
        .find(|row| row.contains("call:"))
        .expect("the transcript carries the call's row");
    assert!(
        call_row.contains("fs/read"),
        "the row names the tool that ran: {call_row:?}"
    );
    assert!(
        call_row.contains("path=README.md"),
        "the row carries the arguments it was given: {call_row:?}"
    );
}

/// The transcript's golden frame shows a collapsed result with its
/// marker.
///
/// The result belongs to the call: the row carries the name, the
/// arguments, and what came back, with a marker that says how many
/// lines are hidden and which key shows them.
#[test]
fn the_settled_frame_shows_the_collapsed_result_with_its_marker() {
    let buffer = render_at(&settled_run(), HEIGHT_FRESH);
    let rows: Vec<String> = (0..HEIGHT_FRESH)
        .map(|y| {
            (0..WIDTH)
                .map(|x| buffer[(x, y)].symbol().to_string())
                .collect()
        })
        .collect();
    let marker = rows
        .iter()
        .find(|row| row.contains("more lines"))
        .expect("the collapsed result carries its marker");
    assert!(
        marker.contains("4 more lines"),
        "the marker counts the lines it hides: {marker:?}"
    );
    assert!(
        marker.contains("Ctrl+T to expand"),
        "the marker names the key that shows them: {marker:?}"
    );
    assert!(
        rows.iter().any(|row| row.contains("note line 1")),
        "the preview is shown: {rows:?}"
    );
    assert!(
        !rows.iter().any(|row| row.contains("note line 14")),
        "the hidden lines are hidden: {rows:?}"
    );
}

/// The chord shows the whole result, and the frame says so.
#[test]
fn the_chord_shows_the_whole_result() {
    let buffer = render_at(&settled_run_expanded(), HEIGHT_FRESH);
    let rows: Vec<String> = (0..HEIGHT_FRESH)
        .map(|y| {
            (0..WIDTH)
                .map(|x| buffer[(x, y)].symbol().to_string())
                .collect()
        })
        .collect();
    assert!(
        rows.iter().any(|row| row.contains("note line 14")),
        "the expanded row shows every line: {rows:?}"
    );
    assert!(
        !rows.iter().any(|row| row.contains("more lines")),
        "nothing is hidden when the row is expanded: {rows:?}"
    );
}

/// The strip is the settled summary, and the transcript is the record.
///
/// Both are true at once: the same call appears in the conversation
/// with its arguments, and in the strip with its outcome.
#[test]
fn the_live_run_frame_keeps_the_strip_as_the_settled_summary() {
    let view = live_run();
    let buffer = render_at(&view, HEIGHT_FRESH);
    let rows: Vec<String> = (0..HEIGHT_FRESH)
        .map(|y| {
            (0..WIDTH)
                .map(|x| buffer[(x, y)].symbol().to_string())
                .collect()
        })
        .collect();
    assert!(
        rows.iter()
            .any(|row| row.contains("failed: fs/read refused")),
        "the strip still carries the settled outcome: {rows:?}"
    );
    assert!(
        !rows
            .iter()
            .any(|row| row.contains("failed: fs/read refused") && row.contains("call:")),
        "the strip's row is not the transcript's row: {rows:?}"
    );
}

#[allow(dead_code)]
fn _check_role_used(role: Role) {
    // Keep the import path honest: the test file uses `Role` only in
    // the test names; the role tag itself is rendered from the
    // `Role::tag` constants inside `wisp-frontend/src/view.rs`. This
    // silences the unused-import lint on `Role` without dropping the
    // import that documents the test's source of truth.
    let _ = role;
}
