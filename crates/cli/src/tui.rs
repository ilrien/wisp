//! The fullscreen terminal surface.
//!
//! The plain line loop is the contract for pipes and scripts: one
//! bounded line in, one settled result out, no escape sequences ever.
//! This is the contract for a person at a terminal — a frame the whole
//! screen belongs to, drawn from the same view model the plain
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
use ratatui::backend::CrosstermBackend;
use ratatui::layout::Rect;
use ratatui::Terminal;

use crate::keybindings::{Key, Keybindings, TuiAction};
use crate::session::{ChatSession, SurfaceAction, TurnPump};
use frontend::view::{InputKey, SessionView};
use tuilib::render::ImagePlacement;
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
///
/// Chords resolve through the session's table: bare characters
/// type, structural keys (submit, exits, cancel) bypass the table,
/// and everything else fires the `tui.*` action the table names —
/// the file's answer under defaults that reproduce exactly the
/// mapping this function used to hardcode.
fn input_key(key: KeyEvent, bindings: &Keybindings) -> Option<InputKey> {
    let control = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    // Bare characters type — shift included, so 'A' is text.
    if let KeyCode::Char(character) = key.code {
        if !control && !alt {
            return Some(InputKey::Char(character));
        }
        if control && alt {
            // No chord spells control+alt+letter.
            return None;
        }
    }
    let named = event_key(key)?;
    if named.fixed() {
        // Structural keys bypass the table: no file may swallow
        // the submit, the exits, or the cancel.
        return match named {
            Key::Ctrl(0x03) => Some(InputKey::ControlC),
            Key::Ctrl(0x04) => Some(InputKey::ControlD),
            Key::Ctrl(0x0d) => Some(InputKey::Enter),
            Key::Esc => Some(InputKey::Esc),
            _ => None,
        };
    }
    Some(action_key(bindings.resolve_tui(&named)?))
}

/// A terminal keypress as a bindable key: what the table resolves.
///
/// Canonicalized so every spelling of one key resolves once —
/// both reports of ctrl+shift+f, either backspace spelling — and
/// `None` for keys no binding names (bare letters, typed above;
/// function keys; control+alt chords): exactly what the mapping
/// dropped before bindings existed.
fn event_key(key: KeyEvent) -> Option<Key> {
    let control = key.modifiers.contains(KeyModifiers::CONTROL);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    match key.code {
        KeyCode::Char(character) if control => ctrl_key(character, shift),
        KeyCode::Char(character) if alt => character.try_into().ok().map(Key::Alt),
        KeyCode::Char(_) => None,
        // `Alt+Enter` is the newline's second spelling, like the
        // line surface: it used to fall through to a submit, an
        // unguarded arm nobody meant.
        KeyCode::Enter if shift => Some(Key::ShiftEnter),
        KeyCode::Enter if alt => Some(Key::Alt(b'\r')),
        // Bare or control: the submit, which the structural arm
        // above answers.
        KeyCode::Enter => Some(Key::Ctrl(0x0d)),
        // Shift+Tab is the same key: the completion list has one
        // accept, and a terminal that reports the tab differently is
        // still the tab.
        KeyCode::Tab | KeyCode::BackTab => Some(Key::Ctrl(0x09)),
        KeyCode::Backspace if alt => Some(Key::Alt(0x7f)),
        KeyCode::Backspace => Some(Key::Backspace),
        KeyCode::Esc => Some(Key::Esc),
        KeyCode::Up if alt => Some(Key::AltUp),
        KeyCode::Down if alt => Some(Key::AltDown),
        KeyCode::Up => Some(Key::Up),
        KeyCode::Down => Some(Key::Down),
        KeyCode::Left if alt => Some(Key::AltLeft),
        KeyCode::Left if control => Some(Key::CtrlLeft),
        KeyCode::Left => Some(Key::Left),
        KeyCode::Right if alt => Some(Key::AltRight),
        KeyCode::Right if control => Some(Key::CtrlRight),
        KeyCode::Right => Some(Key::Right),
        KeyCode::Home => Some(Key::Home),
        KeyCode::End => Some(Key::End),
        KeyCode::PageUp => Some(Key::PageUp),
        KeyCode::PageDown => Some(Key::PageDown),
        KeyCode::Delete => Some(Key::Delete),
        _ => None,
    }
}

/// A control letter as a bindable key: the shifted spelling is its
/// own key, so plain `ctrl+f` stays dropped while `ctrl+shift+f`
/// searches. An uppercase letter with control implies shift — a
/// capital cannot arrive with control held unless shift shaped
/// it — and an explicit shift flag says the same.
fn ctrl_key(character: char, shift: bool) -> Option<Key> {
    // These spellings encode the same byte. Crossterm decodes raw
    // 0x1f as Ctrl+7 when the terminal sends no extended key report.
    if matches!(character, '-' | '/' | '_' | '7') {
        return Some(Key::Ctrl(0x1f));
    }
    let lower = character.to_ascii_lowercase();
    if !lower.is_ascii_lowercase() {
        return None;
    }
    let byte = lower as u8 - b'a' + 1;
    if shift || character.is_ascii_uppercase() {
        Some(Key::CtrlShift(byte))
    } else {
        Some(Key::Ctrl(byte))
    }
}

/// A resolved fullscreen action as the session's key.
fn action_key(action: TuiAction) -> InputKey {
    match action {
        TuiAction::Help => InputKey::ControlO,
        TuiAction::ModelPicker => InputKey::ControlL,
        TuiAction::ResultsToggle => InputKey::ControlT,
        TuiAction::CommandPalette => InputKey::ControlP,
        TuiAction::TranscriptSearch => InputKey::Search,
        TuiAction::ScrollTop => InputKey::Home,
        TuiAction::ScrollBottom => InputKey::End,
        TuiAction::ScrollPageUp => InputKey::PageUp,
        TuiAction::ScrollPageDown => InputKey::PageDown,
        TuiAction::RecallQueue => InputKey::RecallQueue,
        TuiAction::Newline => InputKey::ShiftEnter,
        TuiAction::Complete => InputKey::Tab,
        TuiAction::HistoryPrev => InputKey::Up,
        TuiAction::HistoryNext => InputKey::Down,
        TuiAction::CaretLeft => InputKey::Left,
        TuiAction::CaretRight => InputKey::Right,
        TuiAction::WordLeft => InputKey::WordLeft,
        TuiAction::WordRight => InputKey::WordRight,
        TuiAction::KillWordBack => InputKey::KillWordBack,
        TuiAction::KillWordForward => InputKey::KillWordForward,
        TuiAction::KillToEnd => InputKey::KillToEnd,
        TuiAction::KillDraft => InputKey::KillDraft,
        TuiAction::Yank => InputKey::Yank,
        TuiAction::YankPop => InputKey::YankPop,
        TuiAction::Undo => InputKey::Undo,
        TuiAction::DeleteBack => InputKey::Backspace,
        TuiAction::AttachImage => InputKey::AttachImage,
        TuiAction::PasteImage => InputKey::PasteImage,
        TuiAction::ExternalEdit => InputKey::ExternalEdit,
    }
}

/// The terminal's own input, read while a turn is running.
///
/// A turn holds the driver, so the keys that arrive during it are read
/// here: `Esc` aborts the turn, and every other key is stashed and
/// replayed after the turn settles. The read never blocks — a turn
/// that is waiting on a provider must not wait on the keyboard.
struct CrosstermPump {
    bindings: Keybindings,
}

impl TurnPump for CrosstermPump {
    fn poll_turn_key(&mut self) -> Option<InputKey> {
        while event::poll(Duration::ZERO).unwrap_or(false) {
            match event::read() {
                Ok(Event::Key(key)) if key.kind == KeyEventKind::Press => {
                    match input_key(key, &self.bindings) {
                        Some(InputKey::ExternalEdit | InputKey::PasteImage) => continue,
                        input => return input,
                    }
                }
                _ => return None,
            }
        }
        None
    }
}

/// Wrap the transcript's prompt zones in OSC 133.
///
/// The zones come from the renderer, which knows which rows are the
/// operator's and the assistant's text; the bytes go here, beside
/// the line surface's contract, which no escape may reach
/// (`docs/design/plain-cli-v0.md`). The reference implementation
/// wraps both messages the same way: `ESC ] 133 ; A` opens the zone
/// and `ESC ] 133 ; B` plus `ESC ] 133 ; C` closes it. The sequences
/// are zero-width directives — the cursor is saved and restored
/// around the one positioning write, so the caret never moves.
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

fn clipboard_png() -> Result<Vec<u8>, String> {
    #[cfg(target_os = "linux")]
    {
        let has_display = |name| std::env::var_os(name).is_some_and(|value| !value.is_empty());
        if has_display("WAYLAND_DISPLAY") || has_display("WAYLAND_SOCKET") {
            return read_clipboard_helper("wl-paste", &["--type", "image/png", "--no-newline"]);
        }
        if has_display("DISPLAY") {
            return read_clipboard_helper(
                "xclip",
                &["-selection", "clipboard", "-target", "image/png", "-out"],
            );
        }
    }
    Err("clipboard images require a local Linux Wayland or X11 display".to_string())
}

#[cfg(target_os = "linux")]
fn read_clipboard_helper(program: &str, args: &[&str]) -> Result<Vec<u8>, String> {
    use std::io::Read as _;
    use std::process::{Command, Stdio};
    use std::time::Instant;

    const DEADLINE: Duration = Duration::from_secs(2);
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("clipboard: cannot run {program}: {error}"))?;
    let start = Instant::now();
    let stdout = child
        .stdout
        .take()
        .expect("clipboard helper stdout was piped");
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    let read = std::thread::Builder::new().spawn(move || {
        let mut bytes = Vec::new();
        let result = stdout
            .take(crate::session::MAX_IMAGE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map(|_| bytes);
        let _ = send.send(result);
    });
    let result = (|| {
        read.map_err(|error| format!("clipboard: cannot start the reader: {error}"))?;
        let bytes = receive
            .recv_timeout(DEADLINE.saturating_sub(start.elapsed()))
            .map_err(|_| "clipboard PNG read timed out".to_string())?
            .map_err(|error| format!("clipboard: cannot read PNG: {error}"))?;
        if bytes.len() > crate::session::MAX_IMAGE_BYTES {
            return Err("clipboard PNG exceeds the image byte limit".to_string());
        }
        loop {
            if let Some(status) = child
                .try_wait()
                .map_err(|error| format!("clipboard: {error}"))?
            {
                return if status.success() && !bytes.is_empty() {
                    Ok(bytes)
                } else {
                    Err("clipboard has no readable PNG image".to_string())
                };
            }
            if start.elapsed() >= DEADLINE {
                return Err("clipboard PNG read timed out".to_string());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

/// Whether this terminal draws images inline: the Kitty graphics
/// protocol, detected from the environment once, with an explicit
/// override. Off unless proven — an escape a terminal does not
/// speak is garbage on its screen, and tmux hides the outer
/// terminal, so its users opt in with `WISP_INLINE_IMAGES=1` once
/// they have enabled passthrough. `WISP_INLINE_IMAGES=0` forces
/// the text rows anywhere.
fn detect_inline_images(get: &dyn Fn(&str) -> Option<String>) -> bool {
    if let Some(forced) = get("WISP_INLINE_IMAGES") {
        match forced.trim() {
            "1" | "true" | "yes" | "on" => return true,
            "0" | "false" | "no" | "off" => return false,
            _ => {}
        }
    }
    for present in ["KITTY_WINDOW_ID", "WEZTERM_PANE", "GHOSTTY_RESOURCES_DIR"] {
        if get(present).is_some_and(|value| !value.is_empty()) {
            return true;
        }
    }
    if get("TERM").is_some_and(|term| term.starts_with("xterm-kitty")) {
        return true;
    }
    matches!(
        get("TERM_PROGRAM").as_deref(),
        Some("WezTerm" | "ghostty" | "kitty")
    )
}

/// Transmitted image ids this run: what the terminal holds that
/// each frame reconciles against what it drew.
#[derive(Default)]
struct KittyImages {
    transmitted: std::collections::BTreeSet<u32>,
    viewport: Option<Rect>,
}

/// One image's transmit escapes: chunked base64, quiet. The first
/// chunk carries the transmission (`a=t`: store, don't display;
/// `f=100`: PNG bytes untouched, no decode, no resize); `m=1`
/// continues and `m=0` ends. The terminal scales at placement.
fn kitty_transmit(id: u32, bytes: &[u8]) -> Vec<String> {
    let payload = corelib::copy_seam::encode_base64(bytes);
    let raw = payload.as_bytes();
    let chunks = raw.chunks(4096).count().max(1);
    raw.chunks(4096)
        .enumerate()
        .map(|(index, chunk)| {
            let text = std::str::from_utf8(chunk).expect("base64 payload is ASCII");
            let more = if index + 1 < chunks { 1 } else { 0 };
            if index == 0 {
                format!("\x1b_Ga=t,i={id},f=100,q=2,m={more};{text}\x1b\\")
            } else {
                format!("\x1b_Gm={more},q=2;{text}\x1b\\")
            }
        })
        .collect()
}

/// One placement escape: draw image `id` at the cursor, scaled
/// into `cols` by `rows` cells. The caller positions the cursor
/// first and restores it after, like the zones.
fn kitty_place(placement: &ImagePlacement) -> String {
    format!(
        "\x1b_Ga=p,i={},p=1,q=2,C=1,r={},c={}\x1b\\",
        placement.id, placement.rows, placement.cols
    )
}

/// One deletion escape: forget image `id`, data and placements.
/// Scrolling a picture off deletes it; scrolling back
/// re-transmits — a re-read, not a leak.
fn kitty_delete(id: u32) -> String {
    format!("\x1b_Ga=d,d=I,i={id},q=2\x1b\\")
}

/// Reads an asset for transmit, bounded by the per-image cap the
/// resolver admitted it under. A missing file, an unreadable one,
/// or one that grew past the cap reads as absent — the text row
/// names the path, which is the evidence, and no error line
/// fires per frame on a surface the failure is about.
fn read_asset_bounded(path: &std::path::Path) -> Option<Vec<u8>> {
    use std::io::Read as _;
    let file = std::fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(crate::session::MAX_IMAGE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= crate::session::MAX_IMAGE_BYTES as u64).then_some(bytes)
}

/// Reconciles the terminal's pictures with the frame's.
fn kitty_image_commands(
    state: &mut KittyImages,
    viewport: Rect,
    placements: &[ImagePlacement],
) -> String {
    let mut out = String::new();
    // An emulator can discard its stored graphics on resize. Delete
    // any surviving copies and repopulate the visible placements.
    if state.viewport.replace(viewport) != Some(viewport) {
        for id in std::mem::take(&mut state.transmitted) {
            out.push_str(&kitty_delete(id));
        }
    }
    let visible: std::collections::BTreeSet<u32> =
        placements.iter().map(|placement| placement.id).collect();
    for gone in state.transmitted.difference(&visible) {
        out.push_str(&kitty_delete(*gone));
    }
    state.transmitted.retain(|id| visible.contains(id));
    for placement in placements {
        if !state.transmitted.contains(&placement.id) {
            let Some(bytes) = read_asset_bounded(&placement.stored) else {
                continue;
            };
            for chunk in kitty_transmit(placement.id, &bytes) {
                out.push_str(&chunk);
            }
            state.transmitted.insert(placement.id);
        }
        out.push_str("\x1b7");
        out.push_str(&format!(
            "\x1b[{};{}H",
            placement.row.saturating_add(1),
            placement.col.saturating_add(1)
        ));
        out.push_str(&kitty_place(placement));
        out.push_str("\x1b8");
    }
    out
}

fn sync_kitty_images(
    state: &mut KittyImages,
    viewport: Rect,
    placements: &[ImagePlacement],
) -> Result<(), String> {
    use std::io::Write as _;
    let out = kitty_image_commands(state, viewport, placements);
    if out.is_empty() {
        return Ok(());
    }
    let mut stdout = std::io::stdout();
    stdout
        .write_all(out.as_bytes())
        .map_err(|error| format!("the pictures could not be written: {error}"))?;
    stdout
        .flush()
        .map_err(|error| format!("the pictures could not be flushed: {error}"))
}

/// Forgets every picture this run transmitted: the exit path, so
/// no image outlives the surface. Best-effort — a write that
/// fails on the way out has no surface left to report on.
fn clear_kitty_images(state: &mut KittyImages) {
    if state.transmitted.is_empty() {
        return;
    }
    use std::io::Write as _;
    let mut out = String::new();
    for id in state.transmitted.iter() {
        out.push_str(&kitty_delete(*id));
    }
    state.transmitted.clear();
    let mut stdout = std::io::stdout();
    let _ = stdout.write_all(out.as_bytes());
    let _ = stdout.flush();
}

/// Run the fullscreen surface over `chat` until the operator leaves.
///
/// Returns whether every turn that ran succeeded, the same answer the
/// plain loop gives, so the two surfaces report the same run.
pub(crate) fn run(chat: &mut ChatSession) -> Result<bool, String> {
    // The guard restores the terminal on every exit path — clean
    // return, error, or panic — so an operator is never left in raw
    // mode on a machine they do not own.
    let mut guard = tuilib::term::guard_stdout()
        .map_err(|error| format!("the terminal surface needs a terminal: {error}"))?;
    let backend = CrosstermBackend::new(std::io::stdout());
    let mut terminal = match Terminal::new(backend) {
        Ok(terminal) => terminal,
        Err(error) => {
            guard.restore();
            return Err(format!("the terminal surface could not start: {error}"));
        }
    };
    let mut roles = load_roles();
    chat.set_palette_on_slash(true);
    // Inline images are detected once, before the first frame: the
    // renderer sizes every image block from this flag, so flipping
    // it mid-run would desync the scroll math from the paint.
    chat.view
        .set_inline_images(detect_inline_images(&|name| std::env::var(name).ok()));
    let mut kitty = KittyImages::default();
    loop {
        if std::mem::take(&mut chat.theme_changed) {
            roles = load_roles();
        }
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
            let mut placements = Vec::new();
            let mut viewport = Rect::default();
            let _ = terminal.draw(|frame| {
                viewport = frame.area();
                (zones, placements) = tuilib::render::draw_in(frame, view, viewport, &roles);
            });
            let _ = emit_prompt_zones(&zones);
            let _ = sync_kitty_images(&mut kitty, viewport, &placements);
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
                // The pump carries the session's table, cloned per
                // keypress: mid-turn keys resolve exactly like idle
                // ones, and a table `/reload` swaps mid-turn lands
                // on the next press.
                let mut pump = CrosstermPump {
                    bindings: chat.keybindings().clone(),
                };
                {
                    let mut draw = |view: &SessionView| {
                        let mut zones = Vec::new();
                        let mut placements = Vec::new();
                        let mut viewport = Rect::default();
                        let _ = terminal.draw(|frame| {
                            viewport = frame.area();
                            (zones, placements) =
                                tuilib::render::draw_in(frame, view, viewport, &roles);
                        });
                        let _ = emit_prompt_zones(&zones);
                        let _ = sync_kitty_images(&mut kitty, viewport, &placements);
                    };
                    chat.poll_commands(&mut draw, &mut pump);
                }
                continue;
            }
            Err(error) => return Err(format!("the terminal read failed: {error}")),
        };
        let input = match event {
            Event::Key(key) if key.kind == KeyEventKind::Press => {
                input_key(key, chat.keybindings())
            }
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
        let mut pump = CrosstermPump {
            bindings: chat.keybindings().clone(),
        };
        let result = {
            // The draw callback is scoped to this key: it borrows the
            // terminal for as long as the session is answering, and
            // the frame it draws is the frame the operator is looking
            // at while a turn streams.
            let mut draw = |view: &SessionView| {
                let mut zones = Vec::new();
                let mut placements = Vec::new();
                let mut viewport = Rect::default();
                let _ = terminal.draw(|frame| {
                    viewport = frame.area();
                    (zones, placements) = tuilib::render::draw_in(frame, view, viewport, &roles);
                });
                let _ = emit_prompt_zones(&zones);
                let _ = sync_kitty_images(&mut kitty, viewport, &placements);
            };
            chat.handle_input_with_pump(input, &mut draw, &mut pump)
        };
        if result.quit {
            break;
        }
        if result.surface_action == Some(SurfaceAction::ExternalEdit) {
            let outcome = crate::external_editor::edit(chat.view.input(), |command| {
                clear_kitty_images(&mut kitty);
                guard.restore();
                command.status()
            });
            if guard.is_restored() {
                guard = tuilib::term::guard_stdout().map_err(|error| {
                    format!("cannot resume the terminal after editing: {error}")
                })?;
                terminal.clear().map_err(|error| {
                    format!("cannot redraw the terminal after editing: {error}")
                })?;
            }
            match outcome {
                crate::external_editor::EditOutcome::Rewrote(text) => {
                    chat.apply_external_edit(Some(text), None)
                }
                crate::external_editor::EditOutcome::Kept(notice) => {
                    chat.apply_external_edit(None, Some(notice))
                }
            }
        }
        if result.surface_action == Some(SurfaceAction::PasteImage) {
            chat.stage_clipboard_image(clipboard_png());
        }
    }
    clear_kitty_images(&mut kitty);
    guard.restore();
    Ok(!chat.run_failed())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One keypress through the shipped table: what the surface did
    /// before any file shaped it. Rebind fixtures build their own
    /// table instead.
    fn press(code: KeyCode, modifiers: KeyModifiers) -> Option<InputKey> {
        input_key(KeyEvent::new(code, modifiers), &Keybindings::defaults())
    }

    #[test]
    fn clipboard_image_uses_the_configurable_ctrl_v_action() {
        assert_eq!(
            press(KeyCode::Char('v'), KeyModifiers::CONTROL),
            Some(InputKey::PasteImage)
        );
        assert_eq!(
            press(KeyCode::Char('v'), KeyModifiers::NONE),
            Some(InputKey::Char('v'))
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn clipboard_helper_bounds_output_and_discards_failed_reads() {
        assert_eq!(
            read_clipboard_helper("sh", &["-c", "printf abc"]).unwrap(),
            b"abc"
        );
        assert!(read_clipboard_helper("sh", &["-c", "printf abc; exit 1"]).is_err());
        let oversized = format!("head -c {} /dev/zero", crate::session::MAX_IMAGE_BYTES + 1);
        assert!(read_clipboard_helper("sh", &["-c", &oversized])
            .unwrap_err()
            .contains("exceeds"));
        assert!(read_clipboard_helper("sh", &["-c", "exec sleep 30"])
            .unwrap_err()
            .contains("timed out"));
    }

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
            press(KeyCode::Up, KeyModifiers::ALT),
            Some(InputKey::RecallQueue),
            "alt+up is the recall"
        );
        assert_eq!(
            press(KeyCode::Up, KeyModifiers::NONE),
            Some(InputKey::Up),
            "a bare up is still the caret"
        );
        assert_eq!(
            press(KeyCode::Up, KeyModifiers::SHIFT),
            Some(InputKey::Up),
            "a shifted up is still the caret"
        );
    }

    /// The search chord is Ctrl+Shift+F, however the terminal reports
    /// it: a shifted 'f' with CONTROL, or an uppercase 'F' with
    /// CONTROL. A bare 'f' stays a letter that belongs in a draft.
    #[test]
    fn the_search_chord_is_ctrl_shift_f_and_a_bare_f_still_types() {
        assert_eq!(
            press(
                KeyCode::Char('f'),
                KeyModifiers::CONTROL | KeyModifiers::SHIFT
            ),
            Some(InputKey::Search),
            "ctrl+shift+f is the search"
        );
        assert_eq!(
            press(KeyCode::Char('F'), KeyModifiers::CONTROL),
            Some(InputKey::Search),
            "a terminal that reports an uppercase F still means the search"
        );
        assert_eq!(
            press(KeyCode::Char('f'), KeyModifiers::NONE),
            Some(InputKey::Char('f')),
            "a bare f is still a letter"
        );
    }

    /// The palette chord is Ctrl+P; a bare 'p' stays a letter that
    /// belongs in a draft. Ctrl+P is unbound elsewhere on this surface,
    /// so the chord opens the command palette without stealing a key.
    #[test]
    fn the_palette_chord_is_ctrl_p_and_a_bare_p_still_types() {
        assert_eq!(
            press(KeyCode::Char('p'), KeyModifiers::CONTROL),
            Some(InputKey::ControlP),
            "ctrl+p is the command palette"
        );
        assert_eq!(
            press(KeyCode::Char('p'), KeyModifiers::NONE),
            Some(InputKey::Char('p')),
            "a bare p is still a letter"
        );
    }

    /// Word motions answer every terminal's spelling, and Alt+letter
    /// is never text.
    ///
    /// `Alt+Left` used to arrive as one step left and `Alt+B` as the
    /// letter `b` — the arms ignored the modifiers. Now all three
    /// spellings of each direction move by words, a bare letter still
    /// types, and any other `Alt+letter` is dropped rather than
    /// inserted: a chord that is not named is a key that does
    /// nothing, not a character nobody asked for.
    #[test]
    fn word_motions_answer_every_spelling_and_alt_letter_is_never_text() {
        for (code, modifiers, direction) in [
            (KeyCode::Left, KeyModifiers::ALT, "alt+left"),
            (KeyCode::Left, KeyModifiers::CONTROL, "ctrl+left"),
            (KeyCode::Right, KeyModifiers::ALT, "alt+right"),
            (KeyCode::Right, KeyModifiers::CONTROL, "ctrl+right"),
        ] {
            let expected = if code == KeyCode::Left {
                InputKey::WordLeft
            } else {
                InputKey::WordRight
            };
            assert_eq!(
                press(code, modifiers),
                Some(expected),
                "{direction} moves by words"
            );
        }
        assert_eq!(
            press(KeyCode::Char('b'), KeyModifiers::ALT),
            Some(InputKey::WordLeft),
            "alt+b moves a word back"
        );
        assert_eq!(
            press(KeyCode::Char('f'), KeyModifiers::ALT),
            Some(InputKey::WordRight),
            "alt+f moves a word forward"
        );
        assert_eq!(
            press(KeyCode::Char('b'), KeyModifiers::NONE),
            Some(InputKey::Char('b')),
            "a bare b is still a letter"
        );
        assert_eq!(
            press(KeyCode::Left, KeyModifiers::NONE),
            Some(InputKey::Left),
            "a bare left is still one step"
        );
        assert_eq!(
            press(KeyCode::Char('x'), KeyModifiers::ALT),
            None,
            "an unnamed alt+letter is dropped, not inserted"
        );
    }

    /// The kill, yank and undo chords, each the line surface's
    /// spelling — and none of them steals a neighbor.
    ///
    /// `Ctrl+W` and `Alt+Backspace` kill the word back, `Alt+D`
    /// the word forward, `Ctrl+K` to the row end, `Ctrl+U` the
    /// whole draft, `Ctrl+Y` yanks, `Alt+Y` pops the ring, and
    /// `Ctrl+-` undoes. Every one of these was dropped before,
    /// so each assertion below failed with `None`.
    #[test]
    fn kill_yank_and_undo_chords_match_the_line_surface() {
        for (code, modifiers, key, what) in [
            (
                KeyCode::Char('w'),
                KeyModifiers::CONTROL,
                InputKey::KillWordBack,
                "ctrl+w kills the word back",
            ),
            (
                KeyCode::Backspace,
                KeyModifiers::ALT,
                InputKey::KillWordBack,
                "alt+backspace kills the word back",
            ),
            (
                KeyCode::Char('d'),
                KeyModifiers::ALT,
                InputKey::KillWordForward,
                "alt+d kills the word forward",
            ),
            (
                KeyCode::Char('k'),
                KeyModifiers::CONTROL,
                InputKey::KillToEnd,
                "ctrl+k kills to the row end",
            ),
            (
                KeyCode::Char('u'),
                KeyModifiers::CONTROL,
                InputKey::KillDraft,
                "ctrl+u kills the whole draft",
            ),
            (
                KeyCode::Char('y'),
                KeyModifiers::CONTROL,
                InputKey::Yank,
                "ctrl+y yanks",
            ),
            (
                KeyCode::Char('y'),
                KeyModifiers::ALT,
                InputKey::YankPop,
                "alt+y pops the ring",
            ),
            (
                KeyCode::Char('-'),
                KeyModifiers::CONTROL,
                InputKey::Undo,
                "ctrl+- undoes",
            ),
        ] {
            assert_eq!(press(code, modifiers), Some(key), "{what}");
        }
        // The neighbors keep their keys: quit, palette, typing, and
        // plain backspace are untouched by the new arms.
        assert_eq!(
            press(KeyCode::Char('d'), KeyModifiers::CONTROL),
            Some(InputKey::ControlD),
            "ctrl+d still leaves"
        );
        assert_eq!(
            press(KeyCode::Char('d'), KeyModifiers::NONE),
            Some(InputKey::Char('d')),
            "a bare d still types"
        );
        assert_eq!(
            press(KeyCode::Backspace, KeyModifiers::NONE),
            Some(InputKey::Backspace),
            "a bare backspace still deletes"
        );
    }

    /// A file rebinds a fullscreen chord and disables another.
    ///
    /// The fixture moves the command palette to `ctrl+g` and
    /// unbinds the transcript search: the new chord opens the
    /// palette, the old chord does nothing, and the search chord
    /// goes quiet. The implicit editor binding yields to this
    /// existing configuration.
    #[test]
    fn a_file_rebinds_one_fullscreen_chord_and_disables_another() {
        use crate::session::tests::scratch;
        let dir = scratch();
        let path = dir.join("keybindings.json");
        std::fs::write(
            &path,
            r#"{"tui.command-palette": "ctrl+g", "tui.transcript-search": []}"#,
        )
        .expect("rebind fixture writes");
        let bindings = Keybindings::load(&path).expect("rebind fixture loads");
        let press_as = |code: KeyCode, modifiers: KeyModifiers| {
            input_key(KeyEvent::new(code, modifiers), &bindings)
        };
        assert_eq!(
            press(KeyCode::Char('g'), KeyModifiers::CONTROL),
            Some(InputKey::ExternalEdit),
            "ctrl+g opens the editor under defaults"
        );
        assert_eq!(
            press_as(KeyCode::Char('g'), KeyModifiers::CONTROL),
            Some(InputKey::ControlP),
            "the rebound chord opens the palette"
        );
        assert_eq!(
            press_as(KeyCode::Char('p'), KeyModifiers::CONTROL),
            None,
            "the replaced default no longer fires"
        );
        assert_eq!(
            press_as(
                KeyCode::Char('f'),
                KeyModifiers::CONTROL | KeyModifiers::SHIFT
            ),
            None,
            "the disabled search stays quiet"
        );
        // Untouched chords answer exactly as before.
        assert_eq!(
            press_as(KeyCode::Char('y'), KeyModifiers::CONTROL),
            Some(InputKey::Yank),
            "an untouched chord keeps its default"
        );
    }

    /// Inline images are off unless proven: a Kitty marker in the
    /// environment, or the explicit override. tmux hides the outer
    /// terminal, so it proves nothing — its users opt in once
    /// passthrough is on — and `WISP_INLINE_IMAGES=0` forces the
    /// text rows anywhere.
    #[test]
    fn inline_images_need_proof_or_the_override() {
        use std::collections::HashMap;
        let detect = |vars: &[(&str, &str)]| {
            let map: HashMap<String, String> = vars
                .iter()
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect();
            detect_inline_images(&|name| map.get(name).cloned())
        };
        assert!(!detect(&[]), "nothing proven, text rows");
        assert!(
            !detect(&[("TERM", "tmux-256color")]),
            "tmux alone proves nothing"
        );
        assert!(detect(&[("KITTY_WINDOW_ID", "1")]), "kitty is proven");
        assert!(detect(&[("WEZTERM_PANE", "0")]), "wezterm is proven");
        assert!(
            detect(&[("TERM", "xterm-kitty")]),
            "the kitty terminfo name is proven"
        );
        assert!(
            detect(&[("TERM", "tmux-256color"), ("WISP_INLINE_IMAGES", "1")]),
            "the override opts tmux in"
        );
        assert!(
            !detect(&[("KITTY_WINDOW_ID", "1"), ("WISP_INLINE_IMAGES", "0")]),
            "the override opts out anywhere"
        );
        assert!(
            !detect(&[("TERM_PROGRAM", "iTerm.app")]),
            "other terminals are not kitty"
        );
    }

    /// The Kitty escapes are shaped right: transmit stores quiet in
    /// 4096-char chunks (`m=1` continues, `m=0` ends), place draws
    /// at the sited rows and columns, delete forgets by id.
    #[test]
    fn kitty_escapes_transmit_place_and_delete() {
        let chunks = kitty_transmit(7, b"abcd");
        assert_eq!(chunks.len(), 1, "short payloads send once");
        assert!(
            chunks[0].starts_with("\x1b_Ga=t,i=7,f=100,q=2,m=0;") && chunks[0].ends_with("\x1b\\"),
            "transmit stores quiet and last: {:?}",
            chunks[0]
        );
        let big = vec![b'x'; 8000];
        let chunks = kitty_transmit(7, &big);
        assert_eq!(chunks.len(), 3);
        assert!(chunks[0].starts_with("\x1b_Ga=t,i=7,f=100,q=2,m=1;"));
        assert!(chunks[1].starts_with("\x1b_Gm=1,q=2;"));
        assert!(chunks[2].starts_with("\x1b_Gm=0,q=2;"));
        let placement = ImagePlacement {
            id: 7,
            col: 0,
            row: 12,
            cols: 72,
            rows: 10,
            stored: std::path::PathBuf::from("/tmp/x/assets/pic.png"),
        };
        assert_eq!(
            kitty_place(&placement),
            "\x1b_Ga=p,i=7,p=1,q=2,C=1,r=10,c=72\x1b\\",
            "place draws the id at its rows and columns"
        );
        assert_eq!(
            kitty_delete(7),
            "\x1b_Ga=d,d=I,i=7,q=2\x1b\\",
            "delete forgets by id"
        );
    }

    #[test]
    fn kitty_reuploads_visible_images_after_resize_or_scroll_back() {
        let scratch = testsupport::scratch::scratch("wisp-kitty-viewport");
        let stored = scratch.as_path().join("image.png");
        std::fs::write(&stored, b"fixture bytes").unwrap();
        let image = [ImagePlacement {
            id: 7,
            col: 5,
            row: 4,
            rows: 6,
            cols: 18,
            stored,
        }];
        let mut state = KittyImages::default();
        let initial = Rect::new(0, 0, 90, 30);
        let resized = Rect::new(0, 0, 80, 25);
        let has_upload = |commands: &str| commands.contains("\x1b_Ga=t,i=7,");
        assert!(has_upload(&kitty_image_commands(
            &mut state, initial, &image
        )));
        assert!(!has_upload(&kitty_image_commands(
            &mut state, initial, &image
        )));
        let commands = kitty_image_commands(&mut state, resized, &image);
        assert!(commands.starts_with(&kitty_delete(7)));
        assert!(commands.contains("\x1b[5;6H"));
        assert!(has_upload(&commands));
        assert_eq!(
            kitty_image_commands(&mut state, resized, &[]),
            kitty_delete(7)
        );
        assert!(has_upload(&kitty_image_commands(
            &mut state, resized, &image
        )));
    }

    /// The attach chord summons the file picker for an image.
    ///
    /// `Alt+A` resolves to the attach action through the table —
    /// the first chord the table names that the hardcoded driver
    /// never had, so it proves the file reaches the keyboard. A
    /// bare `a` still types.
    #[test]
    fn the_attach_chord_summons_the_picker_for_an_image() {
        assert_eq!(
            press(KeyCode::Char('a'), KeyModifiers::ALT),
            Some(InputKey::AttachImage),
            "alt+a attaches"
        );
        assert_eq!(
            press(KeyCode::Char('a'), KeyModifiers::NONE),
            Some(InputKey::Char('a')),
            "a bare a still types"
        );
    }

    /// Navigation scrolls the transcript to the match: with real frame
    /// geometry (the driver's to measure), stepping the search caret
    /// moves the window to the hit's row. This is the driver-level half
    /// of the search contract — the session answers the keys, the
    /// driver owns the rows they scroll to.
    #[test]
    fn search_navigation_scrolls_the_transcript_to_the_match() {
        use crate::session::tests::{scratch, session};
        use crate::session::NullPump;
        let dir = scratch();
        let mut chat = session(&dir, None);
        let mut draw = |_: &SessionView| {};
        for i in 0..5 {
            chat.view.push_user(&format!("filler head {i}"));
        }
        chat.view.push_user("the zebra-marker appears here first");
        for i in 0..49 {
            chat.view.push_user(&format!("filler mid {i}"));
        }
        chat.view.push_user("the zebra-marker appears here second");
        for i in 0..5 {
            chat.view.push_user(&format!("filler tail {i}"));
        }
        // The driver measures the frame before it reads a key.
        let _ = tuilib::layout::fit_scroll(&mut chat.view, Rect::new(0, 0, 80, 24));
        assert!(chat.view.max_scroll() > 0, "the transcript scrolls");
        assert_eq!(chat.view.scroll_offset(), 0, "stuck to the newest output");

        chat.handle_key_with_pump(InputKey::Search, &mut draw, &mut NullPump);
        for character in "zebra-marker".chars() {
            chat.handle_key_with_pump(InputKey::Char(character), &mut draw, &mut NullPump);
        }
        chat.handle_key_with_pump(InputKey::Enter, &mut draw, &mut NullPump);
        assert_eq!(chat.view.search().hits().len(), 2, "two matches");
        let at_first = chat.view.scroll_offset();
        assert!(
            at_first > 0,
            "the first match scrolled the transcript up: {at_first}"
        );

        chat.handle_key_with_pump(InputKey::Down, &mut draw, &mut NullPump);
        let at_second = chat.view.scroll_offset();
        assert!(
            at_second < at_first,
            "the second match moved the window: {at_first} -> {at_second}"
        );
    }

    /// The completion generator is reachable from the fullscreen
    /// surface without leaving it: typing `/completion zsh` opens the
    /// palette on the slash, filters it to the registry's completion
    /// row, and Enter dispatches the command — the generated script
    /// lands in the transcript and is drawn in a real frame, from the
    /// same renderers the argv surface uses.
    #[test]
    fn completion_zsh_dispatches_from_the_palette_and_draws_the_script() {
        use crate::session::tests::{scratch, session};
        use crate::session::NullPump;
        use ratatui::{backend::TestBackend, Terminal};
        let dir = scratch();
        let mut chat = session(&dir, None);
        let mut draw = |_: &SessionView| {};
        for character in "/completion zsh".chars() {
            chat.handle_key_with_pump(InputKey::Char(character), &mut draw, &mut NullPump);
        }
        assert!(chat.view.palette_is_open(), "the slash opened the palette");
        assert_eq!(
            chat.view
                .palette_selected()
                .map(|command| command.name.as_str()),
            Some("completion"),
            "the palette filtered to the registry's completion row"
        );
        chat.handle_key_with_pump(InputKey::Enter, &mut draw, &mut NullPump);
        assert!(!chat.view.palette_is_open(), "selecting closed the palette");

        // The script is drawn in a real frame: the transcript is
        // bottom-stuck, so the script's install tail is on screen.
        let backend = TestBackend::new(100, 24);
        let mut terminal = Terminal::new(backend).expect("test terminal opens");
        terminal
            .draw(|frame| {
                tuilib::render::draw_in(
                    frame,
                    &chat.view,
                    frame.area(),
                    &tuilib::styles::Roles::defaults(),
                );
            })
            .expect("frame draws");
        let buffer = terminal.backend().buffer();
        let text: String = (0..24)
            .map(|y| {
                (0..100)
                    .map(|x| buffer[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text.contains("compdef _wisp wisp"),
            "the zsh script is drawn in the surface: {text}"
        );
    }
    /// The fullscreen surface draws a replayed call as a record of what
    /// ran, not as wire prose: no `call:` tag on the tool row, no `sys:`
    /// tag on the approval fact, and the rows still name the tool, its
    /// subject and the gate's verdict.
    #[test]
    fn replayed_tool_rows_render_without_wire_tags() {
        use ratatui::{backend::TestBackend, layout::Rect, Terminal};
        let dir = std::env::temp_dir().join(format!(
            "wisp-replay-render-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("scratch dir");
        let session_id = crate::session::replay_parity_fixture(&dir);
        let mut view = frontend::view::ChatView::new();
        crate::session::rebuild_view_from_journal(&mut view, &dir, &session_id).expect("rebuilds");
        let backend = TestBackend::new(100, 24);
        let mut terminal = Terminal::new(backend).expect("test terminal opens");
        terminal
            .draw(|frame| {
                tuilib::render::draw_in(
                    frame,
                    &view,
                    Rect {
                        x: 0,
                        y: 0,
                        width: 100,
                        height: 24,
                    },
                    &tuilib::styles::Roles::defaults(),
                );
            })
            .expect("frame draws");
        let buffer = terminal.backend().buffer();
        let text: String = (0..24)
            .map(|y| {
                (0..100)
                    .map(|x| buffer[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !text.contains("call:"),
            "a replayed tool row is a record, not wire prose: {text}"
        );
        assert!(
            !text.contains("sys: [approval"),
            "a replayed approval is a fact, not machinery prose: {text}"
        );
        assert!(text.contains("fs/read"), "the row names the tool: {text}");
        assert!(
            text.contains("path=docs/roadmap.md"),
            "the row names what the call acted on: {text}"
        );
        assert!(
            text.contains("AllowedByAsk"),
            "the approval names the gate's verdict: {text}"
        );
    }
}
