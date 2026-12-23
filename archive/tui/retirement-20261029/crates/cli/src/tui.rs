//! The fullscreen terminal surface.
//!
//! The plain line loop is the contract for pipes and scripts: one
//! bounded line in, one settled result out, no escape sequences ever.
//! This is the contract for a person at a terminal — a frame the
//! whole screen belongs to, drawn from the same view model the plain
//! surface prints, with the keyboard driving it.
//!
//! Everything about the terminal lives here: the alternate screen, raw
//! mode, the mouse capture, the event loop. The session knows none of
//! it — it is handed an [`InputKey`] and answers with a view, and the
//! frame is drawn from that view. That split is what keeps the
//! session testable without a terminal, and it is the split the
//! reference implementation uses too.
//!
//! The surface is the reference implementation's shape rather than a
//! text loop with a box around it: a completion list under the caret,
//! a status strip, a transcript that scrolls, and the chords the
//! operator's hands already know.

use std::time::Duration;

use crossterm::event::{
    self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEventKind,
};
use ratatui::backend::{Backend, CrosstermBackend};
use ratatui::layout::Rect;
use ratatui::Terminal;

use crate::session::{ChatSession, Surface, TurnPump};
use frontend::view::{InputKey, SessionView};
use tuilib::render::PromptZone;

/// How long the loop waits for a key before it repaints.
///
/// Short enough that a turn which ends without a key still shows its
/// result, long enough that an idle surface does not spin.
const IDLE_TICK: Duration = Duration::from_millis(120);

/// The roles the frame paints with: the shipped defaults, overlaid
/// with whatever the active theme file says.
///
/// A theme file that does not parse is ignored, never fatal: a
/// hand-edited theme must not keep the surface from opening.
fn load_roles() -> tuilib::styles::Roles {
    let mut roles = tuilib::styles::Roles::defaults();
    if let Some(path) = cli::themes::styles_path() {
        if let Ok(text) = std::fs::read_to_string(&path) {
            let (overlay, errors) = tuilib::styles::parse_overlay_with_errors(&text);
            if errors.is_empty() {
                roles = roles.merged_with_overlay(overlay);
            }
        }
    }
    roles
}

/// One terminal key as the session's key.
///
/// The mapping is the only place the terminal's vocabulary is
/// translated, and it is deliberately total: a key the surface does
/// not name is dropped here rather than reaching the view as a
/// character. A key that is not named is a key the operator pressed
/// that does nothing, which is a different thing from a key that
/// types a character nobody asked for.
fn input_key(key: KeyEvent) -> Option<InputKey> {
    let control = key.modifiers.contains(KeyModifiers::CONTROL);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    match key.code {
        KeyCode::Char('c') if control => Some(InputKey::ControlC),
        KeyCode::Char('d') if control => Some(InputKey::ControlD),
        KeyCode::Char('l') if control => Some(InputKey::ControlL),
        KeyCode::Char('o') if control => Some(InputKey::ControlO),
        KeyCode::Char('t') if control => Some(InputKey::ControlT),
        // The two chords the view already names in another shape.
        KeyCode::Char('a') if control => Some(InputKey::Home),
        KeyCode::Char('e') if control => Some(InputKey::End),
        KeyCode::Char(character) if !control => Some(InputKey::Char(character)),
        // Alt+Up is the recall: the queued messages come back to the
        // composer. The reference implementation spends the same chord
        // on it, and a plain `Up` still moves the caret.
        KeyCode::Up if alt => Some(InputKey::RecallQueue),
        KeyCode::Enter if shift => Some(InputKey::ShiftEnter),
        KeyCode::Enter => Some(InputKey::Enter),
        // Shift+Tab is the same key: the completion list has one
        // accept, and a terminal that reports the tab differently is
        // still the tab.
        KeyCode::Tab | KeyCode::BackTab => Some(InputKey::Tab),
        KeyCode::Esc => Some(InputKey::Esc),
        KeyCode::Up => Some(InputKey::Up),
        KeyCode::Down => Some(InputKey::Down),
        KeyCode::Left => Some(InputKey::Left),
        KeyCode::Right => Some(InputKey::Right),
        KeyCode::Home => Some(InputKey::Home),
        KeyCode::End => Some(InputKey::End),
        KeyCode::PageUp => Some(InputKey::PageUp),
        KeyCode::PageDown => Some(InputKey::PageDown),
        KeyCode::Backspace => Some(InputKey::Backspace),
        _ => None,
    }
}

/// The terminal's own input, read while a turn is running.
///
/// A turn holds the driver, so the keys that arrive during it are read
/// here: `Esc` aborts the turn, and every other key is stashed and
/// replayed after the turn settles. The read never blocks — a turn
/// that is waiting on a provider must not wait on the keyboard.
struct CrosstermPump;

impl TurnPump for CrosstermPump {
    fn poll_turn_key(&mut self) -> Option<InputKey> {
        if !event::poll(Duration::from_millis(0)).unwrap_or(false) {
            return None;
        }
        match event::read() {
            Ok(Event::Key(key)) if key.kind == KeyEventKind::Press => input_key(key),
            Ok(_) => None,
            Err(_) => None,
        }
    }
}

/// Run the fullscreen surface over `chat` until the operator leaves.
/// Wrap the transcript's prompt zones in OSC 133, on the fullscreen
/// surface only.
///
/// The zones come from the renderer, which knows which rows are the
/// operator's and the assistant's text; the bytes go here, beside
/// the line surface's contract, which no escape may reach
/// (`docs/design/plain-cli-v0.md`). The reference implementation
/// wraps both messages the same way: `ESC ] 133 ; A` opens the zone
/// and `ESC ] 133 ; B` plus `ESC ] 133 ; C` closes it. The sequences
/// are zero-width directives — the cursor is saved and restored
/// around the one positioning write, so the caret never moves.
///
/// The regular surface does not emit them: per-frame markers on the
/// main screen corrupted the grid of the tmux this was measured
/// against, while the fullscreen surface stayed clean across every
/// capture. Scrollback readability there comes from the exit print
/// instead.
fn emit_prompt_zones(zones: &[PromptZone]) -> Result<(), String> {
    use std::io::Write;
    // One write for all zones: the bytes are well-formed either way,
    // but a burst of tiny writes multiplies the scheduler interleavings
    // the terminal has to survive, and a zone marker split across a
    // flush boundary is exactly the kind of thing a grid gets wrong.
    let mut out = String::new();
    for zone in zones {
        out.push_str("\x1b7");
        out.push_str(&format!("\x1b[{};1H", zone.top.saturating_add(1)));
        out.push_str("\x1b]133;A\x07");
        out.push_str(&format!("\x1b[{};1H", zone.bottom.saturating_add(1)));
        out.push_str("\x1b]133;B\x07\x1b]133;C\x07");
        out.push_str("\x1b8");
    }
    let mut stdout = std::io::stdout();
    stdout
        .write_all(out.as_bytes())
        .map_err(|error| format!("the prompt zones could not be written: {error}"))?;
    stdout
        .flush()
        .map_err(|error| format!("the prompt zones could not be flushed: {error}"))
}

///
/// Returns whether every turn that ran succeeded, the same answer the
/// plain loop gives, so the two surfaces report the same run.
/// Prepares the surface for its first frame.
///
/// The regular surface draws on the main screen, where the cells
/// behind the frame are the shell's, not blank. Ratatui writes only
/// what differs from the previous buffer, and a space in the default
/// style differs from *nothing*, so on the first frame every gap in a
/// row keeps whatever the shell left there -- the start board's prose
/// came out interleaved with the prompt line it was drawn over
/// ("ask how to useporjextend Wisp"). Clearing once at startup resets
/// the back buffer, which makes the first draw write every cell; the
/// buffers then describe the real screen and later frames can skip
/// what genuinely did not change.
///
/// The alternate screen does not need this: entering it is already a
/// blank screen, and clearing it would flash the operator's previous
/// content away for nothing.
fn prepare_surface<B: Backend>(terminal: &mut Terminal<B>, fullscreen: bool) -> Result<(), String> {
    if fullscreen {
        return Ok(());
    }
    terminal
        .clear()
        .map_err(|error| format!("the surface could not be cleared: {error}"))
}

pub(crate) fn run(chat: &mut ChatSession) -> Result<bool, String> {
    // The guard restores the terminal on every exit path — clean
    // return, error, or panic — so an operator is never left in raw
    // mode on a machine they do not own.
    let mut guard = if chat.surface() == Surface::Regular {
        // No alternate screen, no mouse capture: the terminal's own
        // scrollback holds the transcript, and selection and the
        // wheel stay the terminal's.
        tuilib::term::guard_stdout_regular()
    } else {
        tuilib::term::guard_stdout()
    }
    .map_err(|error| format!("the terminal surface needs a terminal: {error}"))?;
    let backend = CrosstermBackend::new(std::io::stdout());
    let mut terminal = match Terminal::new(backend) {
        Ok(terminal) => terminal,
        Err(error) => {
            guard.restore();
            return Err(format!("the terminal surface could not start: {error}"));
        }
    };
    let roles = load_roles();
    // Prompt zones go out on the fullscreen surface only: the regular
    // surface keeps the main screen's bytes to what the frame draws,
    // and scrollback readability there comes from the exit print
    // instead.
    let fullscreen = chat.surface() == Surface::Fullscreen;
    if let Err(error) = prepare_surface(&mut terminal, fullscreen) {
        guard.restore();
        return Err(error);
    }
    // The completion list is this surface's shape: a `/` is typed and
    // the list under the caret completes it, rather than a modal that
    // swallows the keystroke. The plain line surface leaves the
    // palette on, because it draws no palette at all.
    chat.set_palette_on_slash(false);
    loop {
        // Geometry first: the view has to know how tall the
        // transcript is before the frame is drawn, and a scroll bound
        // measured against the last size is a bound that lies.
        let size = terminal
            .size()
            .map_err(|error| format!("the terminal size is unavailable: {error}"))?;
        {
            let view = &mut chat.view;
            let _ = tuilib::layout::fit_scroll(view, Rect::new(0, 0, size.width, size.height));
        }
        {
            let view = &chat.view;
            // The zones ride the frame: the renderer knows which rows
            // are conversation, and these bytes are best-effort
            // annotations — a terminal that cannot take them must
            // never cost the operator the frame itself.
            let mut zones = Vec::new();
            let _ = terminal.draw(|frame| {
                zones = tuilib::render::draw_in(frame, view, frame.area(), &roles);
            });
            if fullscreen {
                let _ = emit_prompt_zones(&zones);
            }
        }
        let event = match event::poll(IDLE_TICK) {
            Ok(true) => {
                event::read().map_err(|error| format!("the terminal read failed: {error}"))?
            }
            Ok(false) => {
                // A supervisor's command may have arrived while the
                // surface was idle. The tick is the only thing that
                // wakes an idle session, so this is where a command
                // lands: the surface is between turns, which is where
                // control belongs.
                let mut pump = CrosstermPump;
                {
                    let mut draw = |view: &SessionView| {
                        let mut zones = Vec::new();
                        let _ = terminal.draw(|frame| {
                            zones = tuilib::render::draw_in(frame, view, frame.area(), &roles);
                        });
                        if fullscreen {
                            let _ = emit_prompt_zones(&zones);
                        }
                    };
                    chat.poll_commands(&mut draw, &mut pump);
                }
                continue;
            }
            Err(error) => return Err(format!("the terminal read failed: {error}")),
        };
        let input = match event {
            Event::Key(key) if key.kind == KeyEventKind::Press => input_key(key),
            Event::Mouse(mouse) => match mouse.kind {
                MouseEventKind::ScrollUp => Some(InputKey::WheelUp),
                MouseEventKind::ScrollDown => Some(InputKey::WheelDown),
                _ => None,
            },
            _ => None,
        };
        let Some(input) = input else {
            continue;
        };
        let mut pump = CrosstermPump;
        let result = {
            // The draw callback is scoped to this key: it borrows the
            // terminal for as long as the session is answering, and
            // the frame it draws is the frame the operator is looking
            // at while a turn streams.
            let mut draw = |view: &SessionView| {
                let mut zones = Vec::new();
                let _ = terminal.draw(|frame| {
                    zones = tuilib::render::draw_in(frame, view, frame.area(), &roles);
                });
                if fullscreen {
                    let _ = emit_prompt_zones(&zones);
                }
            };
            chat.handle_input_with_pump(input, &mut draw, &mut pump)
        };
        if result.quit {
            break;
        }
    }
    guard.restore();
    if chat.surface() == Surface::Regular {
        // The run lived on the main screen, so park the cursor on the
        // last row first: the caret is wherever the composer left it,
        // and printing from there would overwrite the frame. Each
        // line printed from the last row scrolls instead, so the
        // transcript lands in the scrollback and the shell prompt
        // comes back on a clean line.
        use std::io::Write;
        let size = terminal
            .size()
            .map_err(|error| format!("the terminal size is unavailable: {error}"))?;
        let mut stdout = std::io::stdout();
        let _ = crossterm::execute!(
            stdout,
            crossterm::cursor::MoveTo(0, size.height.saturating_sub(1))
        );
        let _ = stdout.flush();
        print!("{}", transcript_text(&chat.view));
    }
    Ok(!chat.run_failed())
}

/// The transcript as plain tagged lines, for the regular surface's
/// exit print: one `you:` / `wisp:` / `sys:` line per entry, wrapped
/// continuation rows bare at column 0 — the transcript as the
/// transcript reads it, with no escape sequences, so scrollback stays
/// text.
fn transcript_text(view: &SessionView) -> String {
    let mut out = String::new();
    for line in view.lines() {
        out.push_str(line.role.tag());
        out.push_str(&line.text);
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The chords the surface names, so a terminal that reports them
    /// differently still means the same thing.
    ///
    /// The recall is the one that has to be pinned: `Up` alone moves
    /// the caret in the composer, and `Alt+Up` hands the queued
    /// messages back. A mapping that lost the modifier would turn a
    /// recall into a cursor key, and the operator's queue would be
    /// unreachable.
    #[test]
    fn the_recall_chord_is_alt_up_and_a_bare_up_still_moves_the_caret() {
        assert_eq!(
            input_key(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT)),
            Some(InputKey::RecallQueue),
            "alt+up is the recall"
        );
        assert_eq!(
            input_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE)),
            Some(InputKey::Up),
            "a bare up is still the caret"
        );
        assert_eq!(
            input_key(KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT)),
            Some(InputKey::Up),
            "a shifted up is still the caret"
        );
    }

    /// The regular surface's first frame writes every cell.
    ///
    /// This is the invariant the start board broke on the main screen:
    /// the surface draws over the shell's cells, and ratatui emits only
    /// what differs from the previous buffer -- a space in the default
    /// style equals a fresh buffer's cell, so the gaps inside a row
    /// were never written and the prompt text behind them showed
    /// through ("ask how to useporjextend Wisp"). The fix is the
    /// one-time clear in `prepare_surface`, the same function `run`
    /// calls, so removing the clear from the production path fails
    /// this test.
    #[test]
    fn the_first_regular_frame_repaints_the_cells_behind_it() {
        use ratatui::backend::TestBackend;

        // A screen the shell already wrote to: the start board's prose
        // gaps are exactly these cells.
        let mut terminal = Terminal::new(TestBackend::with_lines([
            "stale shell line",
            "stale shell line",
        ]))
        .expect("an in-memory terminal");
        // The production path, not a copy of it.
        prepare_surface(&mut terminal, false).expect("the surface is prepared");
        terminal
            .draw(|frame| {
                let area = frame.area();
                frame.render_widget(ratatui::widgets::Paragraph::new("ok"), area);
            })
            .expect("the frame draws");
        let backend = terminal.backend();
        let buffer = backend.buffer();
        assert_eq!(buffer[(0, 0)].symbol(), "o", "the drawn text is there");
        assert_eq!(
            buffer[(2, 0)].symbol(),
            " ",
            "the cell beside it is written, not left showing the shell's text"
        );
    }

    /// The fullscreen surface never clears: entering the alternate
    /// screen is already a blank screen, and clearing would flash the
    /// operator's previous content away for nothing.
    #[test]
    fn the_fullscreen_surface_does_not_clear_the_screen() {
        use ratatui::backend::TestBackend;

        let mut terminal = Terminal::new(TestBackend::with_lines([
            "previous content",
            "previous content",
        ]))
        .expect("an in-memory terminal");
        prepare_surface(&mut terminal, true).expect("the surface is prepared");
        let backend = terminal.backend();
        let buffer = backend.buffer();
        assert_eq!(
            buffer[(0, 0)].symbol(),
            "p",
            "the alternate screen keeps what was there; entering it is the blank"
        );
    }

    /// The regular surface's exit print is the transcript as plain
    /// tagged lines: one tagged row per entry, no escape sequences.
    /// Scrollback keeps what the session said, and a pipe stays a
    /// pipe because no escape is ever written.
    #[test]
    fn the_exit_print_is_the_transcript_as_tagged_lines() {
        let mut view = SessionView::new();
        view.push_user("run the tests");
        view.begin_assistant();
        view.append_chunk("done");
        assert_eq!(
            transcript_text(&view),
            "you: run the tests\neve: done\n",
            "role tags, plain text, one line per entry"
        );
    }
}
