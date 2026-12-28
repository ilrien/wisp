//! Line-oriented prompt/result adapter.
//!
//! Pipes and scripts keep plain line discipline: one bounded line
//! in, one settled result out, no escape sequences ever. A real
//! terminal gets a byte-wise line editor (completion, history)
//! that exists only while a line is being read; the terminal is
//! restored to its saved state before a turn runs, so approvals,
//! cancellation, and output keep the plain contract. The editor
//! enters its mode through the `stty` subprocess and std reads —
//! this crate carries no terminal library.

use crate::complete::{candidates, common_prefix, CompletionContext, History};
use crate::keybindings::{Action, Key, Keybindings};
use crate::paint::{board, render_reply, Palette};
use crate::session::{ChatSession, TurnPump};
use frontend::view::display_width;
use std::io::{BufRead, Write};

const MAX_LINE_BYTES: usize = 64 * 1024;

/// Read a bounded input line without allocating for an unbounded pipe.
fn line(input: &mut dyn BufRead) -> Result<Option<String>, String> {
    let mut bytes = Vec::new();
    loop {
        let available = input.fill_buf().map_err(|e| format!("read input: {e}"))?;
        if available.is_empty() {
            if bytes.is_empty() {
                return Ok(None);
            }
            break;
        }
        let count = available
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(available.len(), |at| at + 1);
        if bytes.len() + count > MAX_LINE_BYTES {
            return Err(format!("input line exceeds {MAX_LINE_BYTES} bytes"));
        }
        let ended = available[count - 1] == b'\n';
        bytes.extend_from_slice(&available[..count]);
        input.consume(count);
        if ended {
            break;
        }
    }
    let text = String::from_utf8(bytes).map_err(|_| "input must be UTF-8".to_string())?;
    Ok(Some(text.trim_end_matches(['\r', '\n']).to_string()))
}

/// Keep untrusted result/question text from controlling the terminal.
/// Newlines and tabs are ordinary plain-text formatting; other control
/// characters (including ESC and C1 terminal controls) are discarded.
pub(crate) fn printable(text: &str) -> String {
    text.chars()
        .filter(|ch| !ch.is_control() || matches!(ch, '\n' | '\t'))
        .collect()
}

/// How long a supervised session waits on the supervisor's answer
/// when stdin holds nothing: `WISP_UI_ANSWER_WAIT_SECS`, in seconds.
/// Absent, unparsable, or zero refuses fast — exactly the old EOF
/// behavior — so headless runs never hang on a wait nobody asked for.
fn ui_answer_wait_secs() -> Option<u64> {
    std::env::var("WISP_UI_ANSWER_WAIT_SECS")
        .ok()
        .and_then(|raw| raw.parse::<u64>().ok())
        .filter(|secs| *secs > 0)
}

/// Whether stdin's answer words say yes, no, or neither. Shared by
/// the terminal prompt and the supervisor's answer line so the two
/// can never disagree on what counts as consent.
pub(crate) fn answer_words(word: &str) -> Option<bool> {
    match word {
        "y" | "Y" | "yes" | "YES" => Some(true),
        "n" | "N" | "no" | "NO" => Some(false),
        _ => None,
    }
}

fn question(
    input: &mut dyn BufRead,
    diagnostics: &mut dyn Write,
    id: &str,
    detail: &str,
    root: &std::path::Path,
    session: &str,
) -> Result<bool, String> {
    match answer_prompt(
        input,
        diagnostics,
        id,
        crate::session::PromptKind::Approval,
        detail,
        root,
        session,
    )? {
        crate::session::PromptAnswer::Approved { allowed, .. } => Ok(allowed),
        crate::session::PromptAnswer::Answer(_) => {
            Err("approval prompt returned an answer".to_string())
        }
    }
}

/// One prompt on the line surface: an approval question expects
/// y/n, and an `ask_question` prompt takes any non-empty answer.
/// A held stdin answers directly; closed stdin waits on the
/// supervisor's UI answer file when the wait is scoped.
fn answer_prompt(
    input: &mut dyn BufRead,
    diagnostics: &mut dyn Write,
    id: &str,
    kind: crate::session::PromptKind,
    detail: &str,
    root: &std::path::Path,
    session: &str,
) -> Result<crate::session::PromptAnswer, String> {
    loop {
        match kind {
            crate::session::PromptKind::Approval => {
                writeln!(diagnostics, "{} [y/n]", printable(detail))
                    .and_then(|_| diagnostics.flush())
                    .map_err(|e| format!("write question: {e}"))?;
                match line(input)?.as_deref().map(str::trim) {
                    Some(word) => match answer_words(word) {
                        Some(allowed) => {
                            return Ok(crate::session::PromptAnswer::Approved {
                                allowed,
                                caller: true,
                            })
                        }
                        None => {
                            writeln!(diagnostics, "answer y or n; no permission has been granted")
                                .map_err(|e| format!("write question: {e}"))?;
                        }
                    },
                    None => match ui_answer_wait_secs() {
                        Some(secs) if !id.is_empty() => {
                            let text = wait_ui_answer(root, session, id, secs, diagnostics, true)?;
                            let allowed = answer_words(text.trim())
                                .ok_or_else(|| "supervisor answer was not yes or no".to_string())?;
                            return Ok(crate::session::PromptAnswer::Approved {
                                allowed,
                                caller: false,
                            });
                        }
                        _ => {
                            return Err(
                                "input ended while approval was required; not approved".to_string()
                            )
                        }
                    },
                }
            }
            crate::session::PromptKind::Question => {
                writeln!(diagnostics, "{}", printable(detail))
                    .and_then(|_| diagnostics.flush())
                    .map_err(|e| format!("write question: {e}"))?;
                match line(input)?.as_deref().map(str::trim) {
                    Some(text) if !text.is_empty() => {
                        return Ok(crate::session::PromptAnswer::Answer(text.to_string()))
                    }
                    Some(_) => {}
                    None => match ui_answer_wait_secs() {
                        Some(secs) if !id.is_empty() => {
                            let text = wait_ui_answer(root, session, id, secs, diagnostics, false)?;
                            return Ok(crate::session::PromptAnswer::Answer(
                                text.trim().to_string(),
                            ));
                        }
                        _ => {
                            return Err("input ended while an answer was required".to_string());
                        }
                    },
                }
            }
        }
    }
}

/// Waits up to `secs` for the supervisor's answer to `id` in the
/// UI answer file. The first well-formed answer wins; a malformed
/// one is stepped over like a mistyped terminal line, so a
/// supervisor that fat-fingered an answer can append a corrected
/// one. The deadline refuses: a wait that never ends would wedge
/// the session it was meant to unblock.
fn wait_ui_answer(
    root: &std::path::Path,
    session: &str,
    id: &str,
    secs: u64,
    diagnostics: &mut dyn Write,
    consent_only: bool,
) -> Result<String, String> {
    writeln!(
        diagnostics,
        "stdin is closed; waiting up to {secs}s for the supervisor's answer to {id}"
    )
    .map_err(|e| format!("write question: {e}"))?;
    let path = root.join(corelib::inbox::UI_ANSWER_FILE);
    let deadline = std::time::Instant::now()
        .checked_add(std::time::Duration::from_secs(secs))
        .ok_or_else(|| format!("WISP_UI_ANSWER_WAIT_SECS: cannot represent a {secs}s deadline"))?;
    let mut offset = 0u64;
    loop {
        let (answers, next) = corelib::inbox::read_ui_answers_from(&path, offset)
            .map_err(|e| format!("read ui answers: {e}"))?;
        offset = next;
        for answer in answers {
            if answer.session == session && answer.token == id {
                let text = answer.text.trim();
                if consent_only {
                    if answer_words(text).is_some() {
                        return Ok(text.to_string());
                    }
                } else if !text.is_empty() {
                    return Ok(text.to_string());
                }
            }
        }
        if std::time::Instant::now() >= deadline {
            return Err(if consent_only {
                format!("no supervisor answer within {secs}s; not approved")
            } else {
                format!("no supervisor answer within {secs}s")
            });
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// Returns whether every submitted turn succeeded. Questions use the same
/// line input as prompts, but are consumed only while a question is pending.
pub(crate) fn run(
    chat: &mut ChatSession,
    input: &mut dyn BufRead,
    output: &mut dyn Write,
    diagnostics: &mut dyn Write,
    interactive: bool,
    pump: &mut dyn TurnPump,
) -> Result<bool, String> {
    loop {
        if interactive {
            write!(diagnostics, "wisp> ")
                .and_then(|_| diagnostics.flush())
                .map_err(|e| format!("write prompt: {e}"))?;
        }
        let Some(text) = line(input)? else {
            return Ok(!chat.run_failed());
        };
        if text.trim().is_empty() {
            continue;
        }
        // A pipe is a prompt stream, not a key stream: `/login` is
        // a terminal affordance (the key is read at a masked
        // prompt), so a piped line is never a credential and the
        // next line is never consumed as one. The line falls
        // through to the session, which names the working path.
        if !settle(chat, &text, input, output, diagnostics, pump, None)? {
            return Ok(!chat.run_failed());
        }
    }
}

/// Submit one line and print its settled outcome. Returns `false`
/// when the line ended the session. Shared by the plain loop and
/// the interactive editor so a submitted line settles identically
/// however it was typed.
#[allow(clippy::too_many_arguments)]
fn settle(
    chat: &mut ChatSession,
    text: &str,
    input: &mut dyn BufRead,
    output: &mut dyn Write,
    diagnostics: &mut dyn Write,
    pump: &mut dyn TurnPump,
    paint: Option<&Palette>,
) -> Result<bool, String> {
    let ui_root = chat.root().to_path_buf();
    let ui_session = chat.session_id().as_str().to_string();
    let result = chat.prompt_turn(text, pump, &mut |id, kind, detail| {
        answer_prompt(input, diagnostics, id, kind, detail, &ui_root, &ui_session)
    });
    match result {
        Ok(None) => Ok(false),
        Ok(Some(reply)) => {
            // Painting is a terminal-only layer over the settled
            // text: with no palette (pipes, scripts) the bytes are
            // exactly what the plain loop has always printed.
            let clean = printable(&reply);
            let rendered = match paint {
                Some(palette) => render_reply(palette, text.trim_start().starts_with('/'), &clean),
                None => clean,
            };
            writeln!(output, "{rendered}")
                .and_then(|_| output.flush())
                .map_err(|e| format!("write result: {e}"))?;
            Ok(true)
        }
        Err(error) => {
            let rendered = match paint {
                Some(palette) => palette.error.wrap(&format!("wisp: {}", printable(&error))),
                None => format!("wisp: {}", printable(&error)),
            };
            writeln!(diagnostics, "{rendered}").map_err(|e| format!("write error: {e}"))?;
            Ok(true)
        }
    }
}

// -------------------------------------------------------------------
// Interactive terminal editor (stdin/stderr are terminals only)
// -------------------------------------------------------------------

/// What one edited line came to. `Cancelled` is Ctrl-C on the
/// editing line itself: nothing was submitted, so nothing settles.
/// `Chord` is a single-keystroke summon (Ctrl-O help, Ctrl-T thinking,
/// Ctrl-P picker): the line settles the chord's slash and the draft
/// survives it.
#[derive(Debug, PartialEq, Eq)]
enum EditedLine {
    Line(String),
    Eof,
    Cancelled,
    Chord(ChordAction),
}

/// The composer's single-keystroke summons. Each chord settles the
/// same slash typing would have produced — the slash command is the
/// chord's fallback when a terminal swallows the keystroke — so a
/// chord and its slash can never drift into two behaviors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChordAction {
    Help,
    Thinking,
    Picker,
}

impl ChordAction {
    fn slash(self) -> &'static str {
        match self {
            ChordAction::Help => "/hotkeys",
            ChordAction::Thinking => "/thinking",
            ChordAction::Picker => "/model",
        }
    }
}

/// Saved terminal state (`stty -g`) restored when the guard drops.
/// The guard exists only while a line is being edited; a running
/// turn always sees the operator's original terminal settings.
#[derive(Debug)]
struct TermGuard {
    saved: String,
}

/// Terminal width (`stty size` prints "rows cols"), for fitting
/// the suggestion line on one physical row.
fn terminal_width() -> Option<usize> {
    let output = std::process::Command::new("stty")
        .arg("size")
        .stdin(std::process::Stdio::inherit())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    let cols: usize = text.split_whitespace().nth(1)?.parse().ok()?;
    (cols >= 20).then_some(cols)
}

fn saved_term_state() -> Option<String> {
    // `stty` describes its stdin, and `output()` would give it a
    // null stdin by default — inherit so it sees the terminal.
    let output = std::process::Command::new("stty")
        .arg("-g")
        .stdin(std::process::Stdio::inherit())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let saved = String::from_utf8(output.stdout).ok()?;
    let saved = saved.trim().to_string();
    (!saved.is_empty()).then_some(saved)
}

impl TermGuard {
    fn enter(saved: &str) -> Option<Self> {
        let status = std::process::Command::new("stty")
            .args(["raw", "-echo"])
            .status()
            .ok()?;
        if !status.success() {
            return None;
        }
        Some(Self {
            saved: saved.to_string(),
        })
    }
}

impl Drop for TermGuard {
    fn drop(&mut self) {
        let _ = std::process::Command::new("stty").arg(&self.saved).status();
    }
}

/// Restores the line terminal for the editor and resumes raw input afterward.
fn external_edit(current: &str, term_saved: &str) -> crate::external_editor::EditOutcome {
    crate::external_editor::edit(current, |command| {
        let _ = std::process::Command::new("stty").arg(term_saved).status();
        let status = command.status();
        let _ = std::process::Command::new("stty")
            .args(["raw", "-echo"])
            .status();
        status
    })
}

/// Saved terminal state with echo turned off, restored when the guard
/// drops.
///
/// This is the *other* terminal mode from [`TermGuard`]: canonical line
/// discipline stays on, so the operator still gets line editing and
/// Ctrl-D still means "no line", but the tty does not echo what they
/// type. It is what a credential prompt needs — a key that reaches the
/// screen is a key in the scrollback, in the screen share, and in the
/// `script` transcript.
#[derive(Debug)]
struct EchoGuard {
    saved: String,
}

impl EchoGuard {
    fn enter() -> Option<Self> {
        let saved = saved_term_state()?;
        let status = std::process::Command::new("stty")
            .arg("-echo")
            .stdin(std::process::Stdio::inherit())
            .status()
            .ok()?;
        if !status.success() {
            return None;
        }
        Some(Self { saved })
    }
}

impl Drop for EchoGuard {
    fn drop(&mut self) {
        let _ = std::process::Command::new("stty")
            .arg(&self.saved)
            .stdin(std::process::Stdio::inherit())
            .status();
    }
}

/// Reads one line from the terminal with echo off.
///
/// Returns the line without its terminator (`Ok(Some(""))` for an empty
/// line), or `Ok(None)` when the operator sent EOF without a line — the
/// abort. A terminal that cannot turn echo off is an error, never a
/// fallback to an echoing read: a key that is printed is a key that
/// leaked, so the caller must refuse rather than degrade.
/// Read one secret line, printing `prompt` only once the terminal
/// will not echo it.
///
/// The order matters: the echo guard is entered *before* the prompt
/// goes out, so there is no window in which a key typed in answer to
/// the prompt is echoed onto the screen and into the scrollback. A
/// prompt printed first invites exactly that race, and a loaded
/// machine wins it.
pub(crate) fn read_secret_line_with_prompt(prompt: Option<&str>) -> Result<Option<String>, String> {
    let Some(guard) = EchoGuard::enter() else {
        return Err("cannot turn terminal echo off for the key prompt".to_string());
    };
    if let Some(prompt) = prompt {
        eprintln!("{prompt}");
    }
    let stdin = std::io::stdin();
    let mut handle = stdin.lock();
    let read = line(&mut handle);
    drop(guard);
    Ok(read?.map(|text| text.trim().to_string()))
}

/// Byte-wise line editor state. The buffer is `Vec<char>` so the
/// cursor is a character index and redraw never splits UTF-8.
/// What the last editing action was. Consecutive kills
/// accumulate into one ring entry; yank-pop only follows a yank;
/// typing runs share one undo snapshot; everything else breaks
/// all three chains.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LastAction {
    Other,
    Type,
    Kill,
    Yank,
}

/// Undo snapshots and kill-ring entries kept per editor. Pi
/// leaves both unbounded; Wisp bounds everything a session holds,
/// and thirty-two deep is deeper than any draft's archaeology.
const UNDO_CAP: usize = 32;
const KILL_RING_CAP: usize = 32;

#[derive(Debug)]
struct Editor {
    history: History,
    buffer: Vec<char>,
    cursor: usize,
    /// Index into history while navigating, `None` on the draft.
    nav: Option<usize>,
    draft: Vec<char>,
    /// How many menu rows the auto-suggestion list currently
    /// occupies below the prompt (0 = none) and must clear.
    list_rows: usize,
    /// The index of the candidate the menu's pick is on, and the
    /// candidates that pick indexes into.
    ///
    /// The menu is not decoration: a list of names under the prompt
    /// that no key can choose from made the operator read a
    /// suggestion and then type it out anyway, and Enter on the
    /// half-typed word submitted text no command answers to. The
    /// pick is what the down/up arrows move while the menu is open,
    /// and what Enter accepts instead of submitting the fragment.
    menu: Vec<String>,
    /// One line about each menu entry, in the same order as `menu`.
    ///
    /// Kept beside the names because the footer shows the *picked*
    /// entry's line: the completer already computes a provider's login
    /// state and a command's argument hint, and a menu that threw them
    /// away was a column of names the operator had to decode.
    menu_details: Vec<String>,
    pick: usize,
    /// The byte offset in the line where the menu's candidates begin.
    ///
    /// The menu replaces the token it completes, not the whole line:
    /// the command menu replaces the command word at the start of the
    /// line, and the provider menu replaces the provider *argument*
    /// after `/login`. One offset serves both, and it is the
    /// completion's own — the same number the completer computed the
    /// candidates for.
    menu_start: usize,
    /// What the menu is listing, for its title: `commands` for the
    /// command names, `providers` for the provider names a `/login`
    /// argument completes.
    label: &'static str,
    /// Terminal width in columns; the suggestion line is truncated
    /// to fit one physical row so the cursor-up that follows it
    /// always lands back on the prompt line.
    width: usize,
    /// The buffer's length in bytes. The line cap is a byte cap, like
    /// the piped path's: the journal stores bytes, and a line of
    /// four-byte characters is four times the bytes of the same
    /// number of ASCII ones. Kept alongside the buffer so the cap
    /// check stays O(1) per keystroke.
    bytes: usize,
    /// The stashed draft's length in bytes, kept in step with
    /// [`Editor::draft`].
    draft_bytes: usize,
    /// Theme painting for the prompt and suggestion menu.
    paint: Palette,
    /// Secret entry (login keys): the buffer renders as bullets,
    /// no suggestions are computed, and the caller never records
    /// the line in history.
    mask: bool,
    /// Emacs-style kill ring: killed text, newest last, capped.
    /// Consecutive kills accumulate into one entry (backward
    /// kills prepend, forward kills append); anything else starts
    /// a new entry.
    kill_ring: Vec<String>,
    /// What the last editing action was: consecutive kills
    /// accumulate, and yank-pop only follows a yank.
    last_action: LastAction,
    /// Characters inserted by the last yank or yank-pop, so a
    /// yank-pop knows what to replace.
    yanked: usize,
    /// Snapshot undo: buffer plus caret before each mutation run,
    /// capped. Typing runs share one snapshot; every structural
    /// edit takes its own.
    undo: Vec<(Vec<char>, usize)>,
    /// Physical rows the draft occupied at the last repaint, and
    /// the caret's row then. Single-line drafts never consult it;
    /// multiline repaints navigate from it back to the top row.
    drawn: Option<(usize, usize)>,
    /// Prompt label override for secret entry.
    prompt_override: Option<String>,
    /// A draft a chord interrupted, restored when the next line
    /// opens: buffer plus caret. A chord summons its slash over the
    /// composer, so the prompt it was summoned over must survive it.
    chord_draft: Option<(Vec<char>, usize)>,
    /// The resolved chord map this line reads with. Defaults until
    /// the session hands over its loaded table; `/reload` replaces
    /// the session's, and the next line picks it up.
    bindings: Keybindings,
}

/// What an escape sequence parsed to: a bindable key, a
/// bracketed paste, or nothing the editor names (ignored, as
/// unrecognized keys always were).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EscapeKey {
    Key(Key),
    Paste,
    Ignore,
}

/// Names a modified arrow: Ctrl/Alt-Left/Right move by word, every
/// other modified key is unbound. The terminals disagree on the
/// spelling, so the modifier that means "by word" is what matches.
fn modified_arrow(params: &str, final_byte: u8) -> Option<Key> {
    let ctrl = matches!(params, "1;5" | "5");
    let alt = matches!(params, "1;3" | "3");
    match (ctrl, alt, final_byte) {
        (true, _, b'C') => Some(Key::CtrlRight),
        (true, _, b'D') => Some(Key::CtrlLeft),
        (_, true, b'C') => Some(Key::AltRight),
        (_, true, b'D') => Some(Key::AltLeft),
        _ => None,
    }
}

impl Editor {
    fn new(history: History) -> Self {
        Self {
            history,
            buffer: Vec::new(),
            cursor: 0,
            nav: None,
            draft: Vec::new(),
            list_rows: 0,
            menu: Vec::new(),
            menu_details: Vec::new(),
            pick: 0,
            menu_start: 0,
            label: "commands",
            width: 80,
            bytes: 0,
            draft_bytes: 0,
            paint: Palette::default(),
            mask: false,
            prompt_override: None,
            kill_ring: Vec::new(),
            last_action: LastAction::Other,
            yanked: 0,
            undo: Vec::new(),
            drawn: None,
            chord_draft: None,
            bindings: Keybindings::defaults(),
        }
    }

    /// Reads the next line with `bindings`: the session's loaded
    /// table, or defaults when no file shaped it.
    fn set_bindings(&mut self, bindings: Keybindings) {
        self.bindings = bindings;
    }

    fn text(&self) -> String {
        self.buffer.iter().collect()
    }

    fn reset(&mut self) {
        self.buffer.clear();
        self.bytes = 0;
        self.cursor = 0;
        self.nav = None;
        self.draft.clear();
        self.draft_bytes = 0;
        self.menu.clear();
        self.menu_details.clear();
        self.pick = 0;
        self.menu_start = 0;
        // The kill ring survives across lines within one session
        // (like the history it sits beside), but undo does not: a
        // stack that outlived the submit would resurrect the old
        // line under the new one. The yank and repaint state resets
        // with the draft for the same reason.
        self.last_action = LastAction::Other;
        self.yanked = 0;
        self.undo.clear();
        self.drawn = None;
    }

    /// Replaces the whole buffer, keeping the byte count in step.
    fn set_buffer(&mut self, chars: Vec<char>) {
        self.bytes = chars.iter().map(|ch| ch.len_utf8()).sum();
        self.buffer = chars;
    }

    /// Removes the character at the cursor, keeping the byte count in
    /// step.
    fn remove_at_cursor(&mut self) {
        if let Some(removed) = self.buffer.get(self.cursor).copied() {
            self.buffer.remove(self.cursor);
            self.bytes = self.bytes.saturating_sub(removed.len_utf8());
        }
    }

    /// Removes the characters in `[start, end)`, keeping the byte
    /// count in step.
    ///
    /// The byte count is what the line cap checks, so a removal that
    /// forgets it leaves the editor believing the line is longer than
    /// it is — and the cap then refuses a keystroke the operator made
    /// room for.
    fn remove_range(&mut self, start: usize, end: usize) {
        let end = end.min(self.buffer.len());
        let start = start.min(end);
        let removed: usize = self.buffer[start..end].iter().map(|ch| ch.len_utf8()).sum();
        self.buffer.drain(start..end);
        self.bytes = self.bytes.saturating_sub(removed);
    }

    /// The start of the word before `at`.
    ///
    /// Whitespace first, then the word: readline's rule, and the one
    /// an operator's fingers already know. "kill the word" means the
    /// word, not the space in front of it — so `Ctrl-W` on
    /// "foo bar" leaves "foo " and the caret after the space.
    fn word_start(&self, at: usize) -> usize {
        let mut index = at.min(self.buffer.len());
        while index > 0 && self.buffer[index - 1].is_whitespace() {
            index -= 1;
        }
        while index > 0 && !self.buffer[index - 1].is_whitespace() {
            index -= 1;
        }
        index
    }

    /// The start of the next word after `at`.
    ///
    /// The word first, then the whitespace in front of it, so the
    /// caret lands *on* the next word rather than on the space before
    /// it. Two presses therefore cross two words, not one word and a
    /// gap.
    fn word_end(&self, at: usize) -> usize {
        let mut index = at.min(self.buffer.len());
        while index < self.buffer.len() && !self.buffer[index].is_whitespace() {
            index += 1;
        }
        while index < self.buffer.len() && self.buffer[index].is_whitespace() {
            index += 1;
        }
        index
    }

    /// Move the caret to the start of the previous word.
    fn move_word_back(&mut self) {
        self.cursor = self.word_start(self.cursor);
        self.last_action = LastAction::Other;
    }

    /// Move the caret to the start of the next word.
    fn move_word_forward(&mut self) {
        self.cursor = self.word_end(self.cursor);
        self.last_action = LastAction::Other;
    }

    /// Remove the word before the caret.
    fn kill_word_back(&mut self) {
        let start = self.word_start(self.cursor);
        self.kill_range(start, self.cursor, true);
    }

    /// The caret row's first index: after the previous newline, or
    /// the buffer start.
    fn row_start(&self) -> usize {
        self.buffer[..self.cursor]
            .iter()
            .rposition(|ch| *ch == '\n')
            .map(|at| at + 1)
            .unwrap_or(0)
    }

    /// The caret row's end index: the next newline, or the buffer
    /// end.
    fn row_end(&self) -> usize {
        self.buffer[self.cursor..]
            .iter()
            .position(|ch| *ch == '\n')
            .map(|at| self.cursor + at)
            .unwrap_or(self.buffer.len())
    }

    /// Remove the word after the caret.
    fn kill_word_forward(&mut self) {
        let end = self.word_end(self.cursor);
        self.kill_range(self.cursor, end, false);
    }

    /// Records the draft for undo, dropping the oldest past the
    /// cap. Typing calls this once per run; every structural edit
    /// calls it before acting.
    fn snapshot(&mut self) {
        if self.undo.len() >= UNDO_CAP {
            self.undo.remove(0);
        }
        self.undo.push((self.buffer.clone(), self.cursor));
    }

    /// Feeds killed text to the ring: consecutive kills accumulate
    /// into the newest entry (backward kills prepend, forward
    /// kills append), anything else starts a new one. Empty kills
    /// feed nothing. Only call after an actual deletion — an empty
    /// kill must not extend the chain.
    fn ring_push(&mut self, text: &str, backward: bool) {
        if text.is_empty() {
            return;
        }
        if self.last_action == LastAction::Kill {
            if let Some(newest) = self.kill_ring.last_mut() {
                if backward {
                    newest.insert_str(0, text);
                } else {
                    newest.push_str(text);
                }
                return;
            }
        }
        if self.kill_ring.len() >= KILL_RING_CAP {
            self.kill_ring.remove(0);
        }
        self.kill_ring.push(text.to_string());
        self.last_action = LastAction::Kill;
    }

    /// Removes `start..end` as a kill: snapshot, ring, caret to
    /// `start`, chain continues. Empty ranges do nothing at all —
    /// no snapshot, no ring, no chain.
    fn kill_range(&mut self, start: usize, end: usize, backward: bool) {
        if start >= end {
            return;
        }
        let killed: String = self.buffer[start..end].iter().collect();
        self.snapshot();
        self.remove_range(start, end);
        self.cursor = start;
        self.ring_push(&killed, backward);
    }

    /// Yank the ring's newest entry at the caret. An empty ring is
    /// a no-op, never an error.
    fn yank(&mut self) {
        let Some(entry) = self.kill_ring.last().cloned() else {
            return;
        };
        self.snapshot();
        // Measured, not assumed: the byte cap can truncate the
        // insert, and yank-pop must delete exactly what landed.
        let from = self.cursor;
        self.insert_str(&entry);
        self.yanked = self.cursor - from;
        self.last_action = LastAction::Yank;
    }

    /// Replace the last yank with the ring's previous entry. Only
    /// follows a yank or yank-pop with more than one entry; Pi's
    /// rule, which keeps a stray Alt-Y from eating the draft.
    fn yank_pop(&mut self) {
        if self.last_action != LastAction::Yank || self.kill_ring.len() < 2 {
            return;
        }
        self.snapshot();
        let from = self.cursor.saturating_sub(self.yanked);
        self.remove_range(from, self.cursor);
        self.cursor = from;
        if let Some(previous) = self.kill_ring.pop() {
            self.kill_ring.insert(0, previous);
        }
        if let Some(entry) = self.kill_ring.last().cloned() {
            let from = self.cursor;
            self.insert_str(&entry);
            self.yanked = self.cursor - from;
        }
        self.last_action = LastAction::Yank;
    }

    /// Restore the last undo snapshot. An empty stack is a no-op,
    /// and undoing breaks every chain.
    fn undo(&mut self) {
        let Some((buffer, cursor)) = self.undo.pop() else {
            return;
        };
        self.cursor = cursor.min(buffer.len());
        self.set_buffer(buffer);
        self.yanked = 0;
        self.last_action = LastAction::Other;
    }

    /// Insert a newline at the caret: the draft goes multiline.
    /// Typing-shaped (shares the run's snapshot) but never masked —
    /// callers refuse secrets before reaching here.
    fn insert_newline(&mut self) {
        self.insert('\n');
    }

    /// Move the caret one row up (`up`) or down, holding the
    /// column where the row allows. Clamps at the first and last
    /// rows; a motion, so it breaks every chain.
    fn move_row(&mut self, up: bool) {
        let row_start = self.row_start();
        let col = self.cursor - row_start;
        if up {
            if row_start == 0 {
                self.last_action = LastAction::Other;
                return;
            }
            let prev_end = row_start - 1;
            let prev_start = self.buffer[..prev_end]
                .iter()
                .rposition(|ch| *ch == '\n')
                .map(|at| at + 1)
                .unwrap_or(0);
            self.cursor = (prev_start + col).min(prev_end);
        } else {
            let row_end = self.row_end();
            if row_end >= self.buffer.len() {
                self.last_action = LastAction::Other;
                return;
            }
            let next_start = row_end + 1;
            let next_end = self.buffer[next_start..]
                .iter()
                .position(|ch| *ch == '\n')
                .map(|at| next_start + at)
                .unwrap_or(self.buffer.len());
            self.cursor = (next_start + col).min(next_end);
        }
        self.last_action = LastAction::Other;
    }

    /// The suggestion menu for the current buffer, as a titled,
    /// bordered block of aligned columns.
    ///
    /// Typing `/mo` must *show* the options, not wait for Tab: this
    /// renders under the prompt on every redraw. Only slash lines
    /// auto-show; ordinary prompts stay clean (Tab still completes
    /// paths and arguments anywhere).
    ///
    /// The block is framed and titled because a bare list of names
    /// reads as part of whatever frame is above it — on screen it was
    /// a column of names with no hint that it was a menu, no title,
    /// and no count. This line editor uses the same title, framing,
    /// and count in plain text so the layout is unit-testable; styling
    /// remains a separate layer in `redraw`.
    ///
    /// Recomputing the menu also refreshes the pick: the candidate
    /// list is what the down/up arrows walk and what Enter accepts,
    /// so it has to be the list that is on screen.
    fn suggestion_rows(&mut self, context: &CompletionContext) -> Vec<String> {
        if self.mask {
            return Vec::new();
        }
        let line = self.text();
        let cursor_byte: usize = self.buffer[..self.cursor]
            .iter()
            .map(|ch| ch.len_utf8())
            .sum();
        let Some(completion) = candidates(context, &line, cursor_byte) else {
            self.menu.clear();
            self.menu_details.clear();
            self.pick = 0;
            self.menu_start = 0;
            return Vec::new();
        };
        // Only the choices belong in the menu. A path or a model id is
        // an argument: a prompt that happens to contain a path-shaped
        // word is an ordinary prompt, and Tab still completes it.
        if !completion.in_menu {
            self.menu.clear();
            self.menu_details.clear();
            self.pick = 0;
            self.menu_start = 0;
            return Vec::new();
        }
        let all: Vec<String> = completion
            .candidates
            .iter()
            .map(|candidate| candidate.text.clone())
            .collect();
        if all.is_empty() {
            self.menu.clear();
            self.menu_details.clear();
            self.pick = 0;
            self.menu_start = 0;
            return Vec::new();
        }
        self.label = completion.label;
        self.menu_start = completion.start;
        // What each candidate is, in the same order as the names, so
        // the footer can say one line about the pick. The completer
        // already pays for these strings — a provider's login state, a
        // command's argument hint — and dropping them here left the
        // list a column of names the operator had to decode.
        self.menu_details = completion
            .candidates
            .iter()
            .map(
                |candidate| match (candidate.detail.as_str(), candidate.argument_hint.as_str()) {
                    // A command with a summary and an argument hint gives
                    // both: the summary says what it does, the hint says
                    // what it takes, and a footer that showed only one of
                    // them made the operator press Enter to learn the rest.
                    ("", "") => String::new(),
                    ("", hint) => format!("takes {hint}"),
                    (detail, "") => detail.to_string(),
                    (detail, hint) => format!("takes {hint} — {detail}"),
                },
            )
            .collect();
        // The pick is clamped rather than reset: typing narrows the
        // list under it, and a pick that survived as far as it could
        // is less surprising than one that jumped back to the top on
        // every keystroke. A cleared list resets it to the first row.
        if self.menu != all {
            self.pick = self.pick.min(all.len().saturating_sub(1));
        }
        self.menu = all.clone();
        const MAX_ROWS: usize = 4;
        // Columns, not characters: a candidate holding a wide glyph
        // occupies two cells, so a char count would leave the
        // columns after it misaligned.
        let widest = all
            .iter()
            .map(|candidate| display_width(candidate))
            .max()
            .unwrap_or(0);
        // The block's frame costs three columns of the width — the
        // left border, its space and the right border — so the
        // candidates get the rest, and a column never exceeds that
        // budget. Without the cap a single long candidate (a path, a
        // model id) made `column` wider than the terminal and every
        // row of the block hard-wrapped into a staircase; the fitting
        // rule this comment describes was never implemented.
        const FRAME: usize = 3;
        let budget = self.width.saturating_sub(FRAME).max(1);
        // Each cell spends two columns on its marker and gap, so the
        // candidate column is wide enough for the longest name plus
        // that prefix — otherwise the marker would eat the name.
        let column = (widest + 2 + 2).min(budget);
        let columns = (budget / column.max(1)).max(1);
        let shown = (columns * MAX_ROWS).min(all.len());
        // The window follows the pick. A list longer than the block
        // used to show only its first `shown` candidates, so walking
        // the pick with the arrows moved a highlight nobody could
        // see — the operator was choosing blind between rows that
        // were not on screen. The window is one page and it scrolls
        // by pages, so the pick is always the visible one.
        let first = if self.pick >= shown {
            // The last page ends at the pick, so a pick on the final
            // candidate still has a full window above it when there
            // is one.
            (self.pick + 1).saturating_sub(shown).min(all.len() - shown)
        } else {
            0
        };
        let window = &all[first..first + shown];
        let mut content: Vec<String> = window
            .chunks(columns)
            .enumerate()
            .map(|(row_index, chunk)| {
                let mut row = String::new();
                for (cell_index, candidate) in chunk.iter().enumerate() {
                    // The pick is drawn as a marker column rather than
                    // a colour, so it survives a monochrome theme, a
                    // pipe capture, and a screenshot: the operator has
                    // to be able to see which row Enter would take.
                    // Marker and its gap are two columns of the cell
                    // budget, so the columns stay aligned whatever is
                    // picked.
                    let candidate_index = first + row_index * columns + cell_index;
                    row.push(if candidate_index == self.pick {
                        '▸'
                    } else {
                        ' '
                    });
                    row.push(' ');
                    // A candidate wider than its column is clipped to
                    // it rather than allowed to widen the block; the
                    // menu is a chooser, and the operator can read the
                    // rest in the composer once it is inserted.
                    let room = column.saturating_sub(2);
                    let mut used = 0;
                    for ch in candidate.chars() {
                        let width = display_width(&ch.to_string());
                        if used + width > room {
                            break;
                        }
                        used += width;
                        row.push(ch);
                    }
                    for _ in used..room {
                        row.push(' ');
                    }
                }
                row.trim_end().to_string()
            })
            .collect();
        // The pick's own line, under the grid: what the candidate is,
        // not just what it is called. A list of provider names is a
        // list the operator has to decode; "minimax needs login" makes
        // the same list a decision. It is clipped to the same budget as
        // every other row so it can never widen the block, and it names
        // the pick by position so the line always describes the row the
        // marker is on rather than the first one.
        if let Some(detail) = self
            .menu_details
            .get(self.pick)
            .map(String::as_str)
            .filter(|detail| !detail.is_empty())
        {
            let room = budget.saturating_sub(1);
            let mut row = String::new();
            let mut used = 0;
            for ch in detail.chars() {
                let width = display_width(&ch.to_string());
                if used + width > room {
                    break;
                }
                used += width;
                row.push(ch);
            }
            content.push(row.trim_end().to_string());
        }
        // The footer says how much is out of view, and on which side,
        // so a scrolled window is never mistaken for the whole list.
        let below = all.len() - (first + shown);
        if first > 0 && below > 0 {
            content.push(format!("… {first} above · +{below} below"));
        } else if below > 0 {
            content.push(format!("… +{below} more"));
        } else if first > 0 {
            content.push(format!("… {first} above"));
        }
        // The title names the menu and says how many candidates there
        // are; the border says the block is a block. The label says
        // what is being listed: the menu is the provider list for a
        // `/login` argument and the command list everywhere else.
        let title = format!("{} · {shown} of {}", self.label, all.len());
        // The title always has a rule between it and the corner: a
        // title that touches the frame reads as a border that ran out.
        // The title names the count and can outrun every candidate
        // once the column is capped, so it is clipped to the budget
        // rather than allowed to widen the block: `┌ ` + title +
        // ` ` + `┐` has to fit the terminal too. Clipping here rather
        // than subtracting from `text_area` is what keeps the
        // `text_area - title - 1` rule-fill arithmetic from going
        // negative on a narrow terminal — that subtraction panicked
        // with an overflow before this.
        let title: String = {
            let room = budget.saturating_sub(2).max(1);
            let mut out = String::new();
            let mut used = 0;
            for ch in title.chars() {
                let width = display_width(&ch.to_string());
                if used + width > room {
                    break;
                }
                used += width;
                out.push(ch);
            }
            out
        };
        let text_area = content
            .iter()
            .map(|row| display_width(row))
            .max()
            .unwrap_or(0)
            .max(display_width(&title) + 1)
            .min(budget.saturating_sub(1));
        let mut rows = Vec::with_capacity(content.len() + 2);
        rows.push(format!(
            "┌ {title} {}┐",
            "─".repeat(text_area.saturating_sub(display_width(&title) + 1))
        ));
        for row in &content {
            rows.push(format!(
                "│ {row}{}│",
                " ".repeat(text_area.saturating_sub(display_width(row)))
            ));
        }
        rows.push(format!("└{}┘", "─".repeat(text_area + 1)));
        rows
    }

    /// Erase the suggestion menu below the prompt, leaving the
    /// cursor back on the prompt line.
    fn clear_list(&mut self, diagnostics: &mut dyn Write) -> Result<(), String> {
        if self.list_rows > 0 {
            for _ in 0..self.list_rows {
                write!(diagnostics, "\r\n\u{1b}[K")
                    .map_err(|e| format!("write candidates: {e}"))?;
            }
            write!(diagnostics, "\u{1b}[{}A", self.list_rows)
                .map_err(|e| format!("write candidates: {e}"))?;
            self.list_rows = 0;
        }
        Ok(())
    }

    fn redraw(
        &mut self,
        diagnostics: &mut dyn Write,
        context: &CompletionContext,
    ) -> Result<(), String> {
        let text = self.text();
        let rows = self.suggestion_rows(context);
        let label = self
            .prompt_override
            .clone()
            .unwrap_or_else(|| "wisp> ".to_string());
        let prompt = self.paint.user.wrap(&label);
        // One physical row per draft row; the mask never holds a
        // newline, so its bullets stay one row.
        let shown: Vec<String> = if self.mask {
            vec!["•".repeat(self.buffer.len())]
        } else {
            text.split('\n').map(str::to_string).collect()
        };
        let caret_row = self.buffer[..self.cursor]
            .iter()
            .filter(|ch| **ch == '\n')
            .count();
        // Every repaint leaves the cursor on the caret row, so the
        // last repaint's navigation state walks back to the first
        // draft row. A fresh line (no state yet) is already there.
        let old_total = self.drawn.map(|(total, _)| total).unwrap_or(0);
        self.to_first_row(diagnostics)?;
        for (index, row) in shown.iter().enumerate() {
            if index == 0 {
                write!(diagnostics, "\r\u{1b}[K{prompt}{row}")
                    .map_err(|e| format!("write prompt: {e}"))?;
            } else {
                write!(diagnostics, "\r\n\u{1b}[K{row}")
                    .map_err(|e| format!("write prompt: {e}"))?;
            }
        }
        // A shrunk draft leaves stale rows below the last new one;
        // clear them (and the old menu further down) before the new
        // menu paints, then climb back to the last draft row.
        let stale = old_total.saturating_sub(shown.len());
        let below = stale + self.list_rows;
        for _ in 0..below {
            write!(diagnostics, "\r\n\u{1b}[K").map_err(|e| format!("write candidates: {e}"))?;
        }
        if below > 0 {
            write!(diagnostics, "\u{1b}[{below}A").map_err(|e| format!("write candidates: {e}"))?;
        }
        self.list_rows = 0;
        for (index, row) in rows.iter().enumerate() {
            // The block is drawn in the card's chrome roles, the way
            // the start card is: the title leads, the frame recedes,
            // and the candidates read at full value. The system's
            // italic gray is unreadable on most dark grounds, and a
            // menu is picked by reading — so the candidates are not
            // the operator's words, but they are painted to be read,
            // not to recede.
            //
            // The frame is identified by *position*, not by prefix:
            // candidate rows also begin with `│`, so a prefix test
            // paints them in the frame's role and `card_value` never
            // reaches a candidate. Index 0 is the top rule (a title
            // plus the border glyphs); the last row is the bottom
            // rule; everything between is content, and its leading
            // and trailing `│` are repainted as frame.
            let is_top = index == 0;
            let is_bottom = index + 1 == rows.len();
            let styled = if is_top {
                self.paint.card_title.wrap(row)
            } else if is_bottom {
                self.paint.card_border.wrap(row)
            } else {
                frame_content(row, &self.paint)
            };
            write!(diagnostics, "\r\n\u{1b}[K{styled}")
                .map_err(|e| format!("write candidates: {e}"))?;
        }
        if !rows.is_empty() {
            write!(diagnostics, "\u{1b}[{}A", rows.len())
                .map_err(|e| format!("write candidates: {e}"))?;
            self.list_rows = rows.len();
        }
        // The caret is placed by terminal columns, over the text that
        // is actually on screen. A character count puts it in the
        // wrong cell as soon as the line holds a wide glyph, and the
        // masked prompt draws bullets rather than the buffer, so the
        // prefix that is measured has to be the drawn one. Only the
        // first row carries the prompt; deeper rows start at column
        // zero.
        let row_prefix: String = self.buffer[self.row_start()..self.cursor].iter().collect();
        let drawn_prefix = if self.mask {
            "•".repeat(row_prefix.chars().count())
        } else {
            row_prefix
        };
        let column = if caret_row == 0 {
            display_width(&label) + display_width(&drawn_prefix)
        } else {
            display_width(&drawn_prefix)
        };
        let rows_after = shown.len().saturating_sub(1).saturating_sub(caret_row);
        if rows_after > 0 {
            write!(diagnostics, "\u{1b}[{rows_after}A")
                .map_err(|e| format!("write prompt: {e}"))?;
        }
        write!(diagnostics, "\r\u{1b}[{column}C")
            .and_then(|_| diagnostics.flush())
            .map_err(|e| format!("write prompt: {e}"))?;
        self.drawn = Some((shown.len(), caret_row));
        Ok(())
    }

    /// Moves the cursor from the caret row (where every repaint
    /// leaves it) to the first draft row. A fresh line or a
    /// single-row draft is already there.
    fn to_first_row(&self, diagnostics: &mut dyn Write) -> Result<(), String> {
        let Some((total, caret_row)) = self.drawn else {
            return Ok(());
        };
        // Down past the rows below the caret, then up the whole
        // draft: the cursor lands on the first row whatever row it
        // started on.
        let down = total.saturating_sub(1).saturating_sub(caret_row);
        if down > 0 {
            write!(diagnostics, "\r\u{1b}[{down}B").map_err(|e| format!("write prompt: {e}"))?;
        }
        let up = total.saturating_sub(1);
        if up > 0 {
            write!(diagnostics, "\u{1b}[{up}A").map_err(|e| format!("write prompt: {e}"))?;
        }
        Ok(())
    }

    /// Moves the cursor from the caret row to the last draft row.
    fn to_last_row(&self, diagnostics: &mut dyn Write) -> Result<(), String> {
        let Some((total, caret_row)) = self.drawn else {
            return Ok(());
        };
        let down = total.saturating_sub(1).saturating_sub(caret_row);
        if down > 0 {
            write!(diagnostics, "\r\u{1b}[{down}B").map_err(|e| format!("write prompt: {e}"))?;
        }
        Ok(())
    }

    /// Prints a one-line notice above a fresh draft: the notice
    /// scrolls the stale paint into history, everything below is
    /// cleared, and the next repaint starts from a known cursor.
    /// Notices that painted mid-draft and repainted in place left
    /// duplicate drafts; this is the shape that does not.
    fn note(&mut self, diagnostics: &mut dyn Write, message: &str) -> Result<(), String> {
        write!(diagnostics, "\r\n{message}\r\n\u{1b}[J")
            .map_err(|e| format!("write notice: {e}"))?;
        self.list_rows = 0;
        self.drawn = None;
        Ok(())
    }

    /// Move past (and clear) a shown suggestion menu before the
    /// edited line is submitted or cancelled, so settled output
    /// never prints over stale candidates.
    fn park_list(&mut self, diagnostics: &mut dyn Write) -> Result<(), String> {
        self.to_last_row(diagnostics)?;
        self.clear_list(diagnostics)
    }

    fn insert(&mut self, ch: char) {
        // The cap is a byte cap, like the piped path's: the journal
        // stores bytes, and a line of four-byte characters is four
        // times the bytes of the same number of ASCII ones.
        if self.bytes + ch.len_utf8() > MAX_LINE_BYTES {
            return;
        }
        // One snapshot per typing run: the first keystroke of the
        // run records the draft, the rest extend it.
        if self.last_action != LastAction::Type {
            self.snapshot();
        }
        self.buffer.insert(self.cursor, ch);
        self.bytes += ch.len_utf8();
        self.cursor += 1;
        self.last_action = LastAction::Type;
    }

    /// Inserts a whole string without run tracking: the caller
    /// owns the snapshot and the action. Yank, yank-pop, and paste
    /// insert here; the byte cap still holds per character.
    fn insert_str(&mut self, text: &str) {
        for ch in text.chars() {
            if self.bytes + ch.len_utf8() > MAX_LINE_BYTES {
                return;
            }
            self.buffer.insert(self.cursor, ch);
            self.bytes += ch.len_utf8();
            self.cursor += 1;
        }
    }

    fn recall(&mut self, entries_index: usize) {
        if let Some(entry) = self.history.entries().get(entries_index) {
            self.set_buffer(entry.chars().collect());
            self.cursor = self.buffer.len();
        }
    }

    fn history_up(&mut self) {
        let count = self.history.entries().len();
        if count == 0 {
            return;
        }
        // A recall breaks the chains but takes no undo snapshot:
        // the stashed draft is the recall's own undo.
        self.last_action = LastAction::Other;
        match self.nav {
            None => {
                self.draft = self.buffer.clone();
                self.draft_bytes = self.bytes;
                self.nav = Some(count - 1);
            }
            Some(0) => return,
            Some(at) => self.nav = Some(at - 1),
        }
        if let Some(at) = self.nav {
            self.recall(at);
        }
    }

    fn history_down(&mut self) {
        let Some(at) = self.nav else {
            return;
        };
        self.last_action = LastAction::Other;
        if at + 1 >= self.history.entries().len() {
            self.nav = None;
            self.buffer = std::mem::take(&mut self.draft);
            self.bytes = self.draft_bytes;
            self.draft_bytes = 0;
            self.cursor = self.buffer.len();
        } else {
            self.nav = Some(at + 1);
            self.recall(at + 1);
        }
    }

    fn complete(
        &mut self,
        diagnostics: &mut dyn Write,
        context: &CompletionContext,
    ) -> Result<(), String> {
        // A masked buffer holds a key, not a word: completing it
        // would rewrite part of a pasted key with a filesystem
        // path and store the corrupted value.
        if self.mask {
            return Ok(());
        }
        let line = self.text();
        let cursor_byte: usize = self.buffer[..self.cursor]
            .iter()
            .map(|ch| ch.len_utf8())
            .sum();
        let Some(completion) = candidates(context, &line, cursor_byte) else {
            return Ok(());
        };
        if completion.candidates.is_empty() {
            return Ok(());
        }
        let token = &line[completion.start..cursor_byte];
        let replacement: Option<String> = if completion.candidates.len() == 1 {
            let mut only = completion
                .candidates
                .first()
                .expect("one candidate checked")
                .text
                .clone();
            if !only.ends_with('/') {
                only.push(' ');
            }
            Some(only)
        } else {
            let shared = common_prefix(&completion.candidates);
            if shared.len() > token.len() {
                Some(shared)
            } else {
                None
            }
        };
        match replacement {
            Some(replacement) => {
                let mut next = String::with_capacity(line.len() + replacement.len());
                next.push_str(&line[..completion.start]);
                next.push_str(&replacement);
                next.push_str(&line[cursor_byte..]);
                let new_cursor = next[..completion.start + replacement.len()].chars().count();
                self.snapshot();
                self.set_buffer(next.chars().collect());
                self.cursor = new_cursor;
                self.last_action = LastAction::Other;
                self.redraw(diagnostics, context)
            }
            None => self.redraw(diagnostics, context),
        }
    }

    /// Read one edited line. Assumes the terminal is already in
    /// the editor's mode (or the input is a test cursor); always
    /// leaves the prompt line terminated before returning a line.
    /// `term_saved` is the stty state to restore across an external
    /// editor handover; `None` disables Ctrl-G (a secret prompt
    /// must never write its buffer to a file, however briefly).
    fn read_line(
        &mut self,
        input: &mut dyn BufRead,
        diagnostics: &mut dyn Write,
        context: &CompletionContext,
        term_saved: Option<&str>,
    ) -> Result<EditedLine, String> {
        self.reset();
        // A chord interrupted the previous line: its draft reopens
        // here, caret and all, so the summon cost no typing.
        if let Some((buffer, cursor)) = self.chord_draft.take() {
            self.bytes = buffer.iter().map(|c| c.len_utf8()).sum();
            self.cursor = cursor.min(buffer.len());
            self.buffer = buffer;
        }
        self.redraw(diagnostics, context)?;
        loop {
            let Some(byte) = next_byte(input)? else {
                if self.buffer.is_empty() {
                    return Ok(EditedLine::Eof);
                }
                return Ok(EditedLine::Line(self.text()));
            };
            match byte {
                b'\r' => {
                    // Enter accepts the menu's pick when the line is a
                    // bare name the menu is still offering. Typing
                    // `/mo`, reading `/model` in the list, and pressing
                    // Enter used to submit the fragment `/mo` — a name
                    // no command answers to — and the surface then
                    // suggested three unrelated commands. The menu was
                    // on screen, so its pick is the operator's answer.
                    //
                    // Only a *whole-line* pick is taken: once the line
                    // has arguments (`/mo openai`) or stops being a
                    // bare name, Enter submits what was typed.
                    // A pick that walks into a directory is a move,
                    // not an answer: the operator chose `@src/` to see
                    // what is inside it, and submitting that would be
                    // the resolver's "is a directory" refusal for a
                    // name the surface just recommended. So the pick
                    // lands in the line and the line stays open.
                    if self.accept_menu_pick() {
                        write!(diagnostics, "\r\u{1b}[K")
                            .and_then(|_| diagnostics.flush())
                            .map_err(|e| format!("write prompt: {e}"))?;
                        self.redraw(diagnostics, context)?;
                        continue;
                    }
                    self.park_list(diagnostics)?;
                    write!(diagnostics, "\r\n")
                        .and_then(|_| diagnostics.flush())
                        .map_err(|e| format!("write prompt: {e}"))?;
                    return Ok(EditedLine::Line(self.text()));
                }
                0x03 => {
                    // Cancel clears the whole draft: one row erases
                    // its line, more rows clear down from the first.
                    // The caret mark lands where the draft was.
                    if self.drawn.map(|(total, _)| total).unwrap_or(1) > 1 {
                        self.to_first_row(diagnostics)?;
                        write!(diagnostics, "\r\u{1b}[J^C\r\n")
                            .and_then(|_| diagnostics.flush())
                            .map_err(|e| format!("write prompt: {e}"))?;
                    } else {
                        self.park_list(diagnostics)?;
                        write!(diagnostics, "\r\u{1b}[2K^C\r\n")
                            .and_then(|_| diagnostics.flush())
                            .map_err(|e| format!("write prompt: {e}"))?;
                    }
                    self.list_rows = 0;
                    self.reset();
                    return Ok(EditedLine::Cancelled);
                }
                0x04 => {
                    if self.buffer.is_empty() {
                        return Ok(EditedLine::Eof);
                    }
                }
                // Every other key resolves through the bindings: a
                // bound key fires its action, an unbound one does
                // nothing — exactly what unrecognized keys did
                // before bindings existed. Submit, cancel, and EOF
                // above stay structural and unbindable.
                0x1b => match self.read_escape_key(input)? {
                    EscapeKey::Key(key) => {
                        if let Some(line) = self.apply_key(key, diagnostics, context, term_saved)? {
                            return Ok(line);
                        }
                    }
                    EscapeKey::Paste => {
                        self.paste_bracketed(input, diagnostics, context)?;
                    }
                    EscapeKey::Ignore => {}
                },
                0x7f | 0x08 => {
                    if let Some(line) =
                        self.apply_key(Key::Backspace, diagnostics, context, term_saved)?
                    {
                        return Ok(line);
                    }
                }
                0x00..=0x1f => {
                    if let Some(line) =
                        self.apply_key(Key::Ctrl(byte), diagnostics, context, term_saved)?
                    {
                        return Ok(line);
                    }
                }
                _ => {
                    if let Some(ch) = read_char(input, byte)? {
                        self.insert(ch);
                        self.redraw(diagnostics, context)?;
                    }
                }
            }
        }
    }

    /// Read one secret line (a login key): bullets instead of the
    /// text, no suggestions, and the buffer is wiped on every exit
    /// path. `None` is an abort (Ctrl-C / Ctrl-D), never a key.
    fn read_secret(
        &mut self,
        input: &mut dyn BufRead,
        diagnostics: &mut dyn Write,
        provider: &str,
    ) -> Result<Option<String>, String> {
        self.mask = true;
        self.prompt_override = Some(format!("{provider} key: "));
        // A key is not a word: the secret prompt offers no
        // completion, so it needs no completion snapshot.
        let context = CompletionContext::default();
        let read = self.read_line(input, diagnostics, &context, None);
        self.mask = false;
        self.prompt_override = None;
        self.reset();
        match read? {
            EditedLine::Line(text) => Ok(Some(text)),
            // Unreachable: the chords stay dead on masked lines. If
            // one ever fired here, aborting the key read is the
            // fail-closed answer — never a partial credential.
            EditedLine::Eof | EditedLine::Cancelled | EditedLine::Chord(_) => Ok(None),
        }
    }

    /// Accept the menu's pick when the whole line is one bare command
    /// word.
    ///
    /// The menu is the answer to "which command did you mean": the
    /// operator typed a fragment, the surface offered names, and Enter
    /// on that fragment used to submit text no command answers to and
    /// then suggest three unrelated ones. Once there is whitespace the
    /// line is a *sentence* — `/model gpt`, a path — and the pick is
    /// only a completion of its first word, so what was typed stands.
    /// Returns whether the pick was a *move* rather than an answer: a
    /// directory is walked into and the line stays open, so Enter on
    /// `@src/` does not submit a name the resolver refuses.
    fn accept_menu_pick(&mut self) -> bool {
        let Some(picked) = self.menu.get(self.pick).cloned() else {
            return false;
        };
        if picked.contains(' ') {
            return false;
        }
        let typed = self.text();
        // The caret has to be at the end of the line: a caret inside a
        // word means the operator is editing rather than choosing.
        if self.cursor != self.buffer.len() {
            return false;
        }
        // The pick replaces the token the menu completes, which is the
        // whole line for a command word and the argument after
        // `/login` for a provider. The offset is the completer's own,
        // so the two cannot drift apart.
        let start = self.menu_start.min(typed.len());
        let head = &typed[..start];
        let tail = &typed[start..];
        // A command name is a whole word: the menu's candidates carry
        // their slash, so a pick that does not is not a command. A
        // mention pick carries its `@` for the same reason — it is
        // the marker that says what the word is.
        if head.is_empty() && !picked.starts_with('/') && !picked.starts_with('@') {
            return false;
        }
        // An exact name is already the answer; taking the pick would
        // only rewrite it into itself.
        if tail == picked {
            return false;
        }
        // A directory pick is a *move*: it lands in the line, with no
        // trailing space, so the operator keeps walking into it. Every
        // other pick is an answer, and Enter submits it.
        let walk_into = picked.ends_with('/');
        let mut next = String::with_capacity(head.len() + picked.len());
        next.push_str(head);
        next.push_str(&picked);
        // A completion rewrites the draft: undoable, and outside
        // every chain.
        self.snapshot();
        self.set_buffer(next.chars().collect());
        self.last_action = LastAction::Other;
        self.cursor = self.buffer.len();
        self.menu.clear();
        self.menu_details.clear();
        self.pick = 0;
        self.menu_start = 0;
        walk_into
    }

    /// Move the menu's pick, wrapping at both ends.
    ///
    /// Down past the last row is the first row and up past the first
    /// is the last, the way the completion popup already behaves: a
    /// list is short, and a pick that stops at an end is one the
    /// operator has to hunt for.
    fn move_pick(&mut self, down: bool) {
        if self.menu.is_empty() {
            return;
        }
        let count = self.menu.len();
        self.pick = if down {
            (self.pick + 1) % count
        } else {
            (self.pick + count - 1) % count
        };
    }

    /// Parses one escape sequence (`ESC` already consumed) into
    /// the key it names. CSI (`ESC [`) and SS3 (`ESC O`) both carry
    /// cursor keys; a bare `ESC <letter>` is the Meta form. Numbered
    /// `~` sequences name Home/End/Delete — bracketed paste opens
    /// structurally, never as a key — and modified arrows name their
    /// word motions. Anything else is `Ignore`: a key the surface
    /// does not name does nothing, never types a character nobody
    /// asked for.
    fn read_escape_key(&self, input: &mut dyn BufRead) -> Result<EscapeKey, String> {
        match next_byte(input)? {
            Some(b'b') => return Ok(EscapeKey::Key(Key::Alt(b'b'))),
            Some(b'f') => return Ok(EscapeKey::Key(Key::Alt(b'f'))),
            Some(b'd') => return Ok(EscapeKey::Key(Key::Alt(b'd'))),
            Some(b'y') => return Ok(EscapeKey::Key(Key::Alt(b'y'))),
            Some(b'\r') => return Ok(EscapeKey::Key(Key::Alt(b'\r'))),
            Some(0x7f | 0x08) => return Ok(EscapeKey::Key(Key::Alt(0x7f))),
            Some(b'[' | b'O') => {}
            _ => return Ok(EscapeKey::Ignore),
        }
        match next_byte(input)? {
            Some(b'A') => Ok(EscapeKey::Key(Key::Up)),
            Some(b'B') => Ok(EscapeKey::Key(Key::Down)),
            Some(b'C') => Ok(EscapeKey::Key(Key::Right)),
            Some(b'D') => Ok(EscapeKey::Key(Key::Left)),
            Some(b'H') => Ok(EscapeKey::Key(Key::Home)),
            Some(b'F') => Ok(EscapeKey::Key(Key::End)),
            None => Ok(EscapeKey::Ignore),
            Some(lead) => {
                // A CSI sequence whose byte after `ESC [` is not a
                // plain letter. Two shapes matter:
                //
                //   `ESC [ <n> ~`          — Home, Insert, End, PgUp,
                //                            PgDn, F5..F8, Delete
                //   `ESC [ <n> ; <m> <f>`  — a modified letter key
                //
                // Both end at a byte in 0x40..=0x7E, and everything
                // before it is a parameter. The whole sequence is
                // consumed either way, so the rest is never typed as
                // text (`ESC [ 1 ~` once inserted a literal `~`).
                let mut params = String::new();
                let mut current = Some(lead);
                loop {
                    let Some(byte) = current else {
                        // EOF mid-sequence: the terminal went away
                        // rather than sending a key.
                        return Ok(EscapeKey::Ignore);
                    };
                    if (0x40..=0x7e).contains(&byte) {
                        if byte != b'~' {
                            return Ok(modified_arrow(&params, byte)
                                .map(EscapeKey::Key)
                                .unwrap_or(EscapeKey::Ignore));
                        }
                        // Bracketed paste opens here: `ESC [ 200 ~`
                        // starts it and the terminator ends it, with
                        // the pasted bytes read raw between.
                        if params == "200" {
                            return Ok(EscapeKey::Paste);
                        }
                        return Ok(match params.as_str() {
                            "1" | "7" => EscapeKey::Key(Key::Home),
                            "4" | "8" => EscapeKey::Key(Key::End),
                            "3" => EscapeKey::Key(Key::Delete),
                            // Insert, PgUp, PgDn, F5..F8: no binding.
                            _ => EscapeKey::Ignore,
                        });
                    }
                    params.push(byte as char);
                    current = next_byte(input)?;
                }
            }
        }
    }

    /// Fires the action `key` resolves to, if any. `Some(line)` ends
    /// the read (a chord summon); `None` reads on. The bodies are the
    /// editor's old arms, unchanged — only the dispatch moved, from
    /// hardcoded bytes to the resolved table.
    fn apply_key(
        &mut self,
        key: Key,
        diagnostics: &mut dyn Write,
        context: &CompletionContext,
        term_saved: Option<&str>,
    ) -> Result<Option<EditedLine>, String> {
        let Some(action) = self.bindings.resolve(&key) else {
            return Ok(None);
        };
        match action {
            Action::Newline => {
                // The draft goes multiline and Enter still submits
                // the whole. Secrets refuse it — a key never holds
                // one.
                if !self.mask {
                    self.insert_newline();
                    self.redraw(diagnostics, context)?;
                }
                Ok(None)
            }
            Action::Help | Action::Thinking | Action::Picker => {
                // The summon chords: the draft is stashed and
                // reopened on the next line, so the summon costs no
                // typing. Secret prompts are modal: a masked line
                // ignores them, so no chord can summon output beside
                // a credential.
                if self.mask {
                    return Ok(None);
                }
                let chord = match action {
                    Action::Help => ChordAction::Help,
                    Action::Thinking => ChordAction::Thinking,
                    _ => ChordAction::Picker,
                };
                self.chord_draft = Some((std::mem::take(&mut self.buffer), self.cursor));
                self.cursor = 0;
                self.bytes = 0;
                self.park_list(diagnostics)?;
                write!(diagnostics, "\r\n")
                    .and_then(|_| diagnostics.flush())
                    .map_err(|e| format!("write prompt: {e}"))?;
                Ok(Some(EditedLine::Chord(chord)))
            }
            Action::Complete => {
                self.complete(diagnostics, context)?;
                Ok(None)
            }
            Action::DeleteBack => {
                if self.cursor > 0 {
                    self.snapshot();
                    self.cursor -= 1;
                    self.remove_at_cursor();
                    self.last_action = LastAction::Other;
                    self.redraw(diagnostics, context)?;
                }
                Ok(None)
            }
            Action::DeleteForward => {
                // A plain deletion takes an undo snapshot but rings
                // nothing — it is not a kill.
                if self.cursor < self.buffer.len() {
                    self.snapshot();
                    self.remove_at_cursor();
                    self.last_action = LastAction::Other;
                }
                self.redraw(diagnostics, context)?;
                Ok(None)
            }
            Action::BeginningOfRow => {
                self.cursor = self.row_start();
                self.last_action = LastAction::Other;
                self.redraw(diagnostics, context)?;
                Ok(None)
            }
            Action::EndOfRow => {
                self.cursor = self.row_end();
                self.last_action = LastAction::Other;
                self.redraw(diagnostics, context)?;
                Ok(None)
            }
            Action::KillToEnd => {
                // Kills to the row end, and eats the newline when
                // the caret sits on it — the join-lines half of the
                // gesture. On one row it truncates.
                let end = self.row_end();
                if self.cursor < end {
                    self.kill_range(self.cursor, end, false);
                } else if self.buffer.get(self.cursor) == Some(&'\n') {
                    self.kill_range(self.cursor, self.cursor + 1, false);
                }
                self.redraw(diagnostics, context)?;
                Ok(None)
            }
            Action::KillDraft => {
                // Clears the whole draft (Wisp's documented gesture,
                // not row-start) and rings it as one kill.
                if !self.buffer.is_empty() {
                    self.kill_range(0, self.buffer.len(), true);
                }
                self.redraw(diagnostics, context)?;
                Ok(None)
            }
            Action::KillWordBack => {
                self.kill_word_back();
                self.redraw(diagnostics, context)?;
                Ok(None)
            }
            Action::KillWordForward => {
                self.kill_word_forward();
                self.redraw(diagnostics, context)?;
                Ok(None)
            }
            Action::ExternalEdit => {
                // A rewrite returns to the buffer; anything else —
                // no editor, a failed spawn, a nonzero exit, an
                // unreadable file — leaves the draft exactly as it
                // was, with one notice line saying what happened.
                if let Some(saved) = term_saved {
                    use crate::external_editor::EditOutcome;
                    match external_edit(&self.text(), saved) {
                        EditOutcome::Rewrote(text) => {
                            // The rewrite replaces the draft
                            // wholesale: undoable, like a paste.
                            self.snapshot();
                            self.set_buffer(text.chars().collect());
                            self.cursor = self.buffer.len();
                            self.last_action = LastAction::Other;
                        }
                        EditOutcome::Kept(notice) => {
                            self.note(diagnostics, &notice)?;
                        }
                    }
                    self.redraw(diagnostics, context)?;
                }
                Ok(None)
            }
            Action::Yank => {
                self.yank();
                self.redraw(diagnostics, context)?;
                Ok(None)
            }
            Action::YankPop => {
                // Yank-pop, cycling the ring after a yank.
                self.yank_pop();
                self.redraw(diagnostics, context)?;
                Ok(None)
            }
            Action::Undo => {
                self.undo();
                self.redraw(diagnostics, context)?;
                Ok(None)
            }
            Action::WordBack => {
                self.move_word_back();
                self.redraw(diagnostics, context)?;
                Ok(None)
            }
            Action::WordForward => {
                self.move_word_forward();
                self.redraw(diagnostics, context)?;
                Ok(None)
            }
            Action::CursorUp => {
                // Up moves the menu's pick while the menu is open,
                // the caret row when the draft is multiline, and
                // recalls history otherwise.
                if !self.menu.is_empty() {
                    self.move_pick(false);
                } else if self.buffer.contains(&'\n') {
                    self.move_row(true);
                } else {
                    self.history_up();
                }
                self.redraw(diagnostics, context)?;
                Ok(None)
            }
            Action::CursorDown => {
                if !self.menu.is_empty() {
                    self.move_pick(true);
                } else if self.buffer.contains(&'\n') {
                    self.move_row(false);
                } else {
                    self.history_down();
                }
                self.redraw(diagnostics, context)?;
                Ok(None)
            }
            Action::CursorLeft => {
                self.cursor = self.cursor.saturating_sub(1);
                self.last_action = LastAction::Other;
                self.redraw(diagnostics, context)?;
                Ok(None)
            }
            Action::CursorRight => {
                if self.cursor < self.buffer.len() {
                    self.cursor += 1;
                }
                self.last_action = LastAction::Other;
                self.redraw(diagnostics, context)?;
                Ok(None)
            }
        }
    }

    /// Reads a bracketed paste (`ESC [ 200 ~` already consumed)
    /// through its `ESC [ 201 ~` terminator and inserts it as one
    /// undo unit. Pastes are capped at the line byte cap; an
    /// unterminated paste (EOF first) inserts what arrived, and
    /// non-UTF-8 refuses rather than corrupting the draft.
    fn paste_bracketed(
        &mut self,
        input: &mut dyn BufRead,
        diagnostics: &mut dyn Write,
        context: &CompletionContext,
    ) -> Result<(), String> {
        let mut pasted: Vec<u8> = Vec::new();
        while let Some(byte) = next_byte(input)? {
            pasted.push(byte);
            if pasted.len() >= 6 && pasted[pasted.len() - 6..] == *b"\x1b[201~" {
                pasted.truncate(pasted.len() - 6);
                break;
            }
            if pasted.len() > MAX_LINE_BYTES + 6 {
                break;
            }
        }
        let Ok(text) = String::from_utf8(pasted) else {
            // A paste the draft cannot hold is refused loudly,
            // not half-inserted.
            self.note(diagnostics, "paste is not valid UTF-8: dropped")?;
            return self.redraw(diagnostics, context);
        };
        if text.is_empty() {
            return self.redraw(diagnostics, context);
        }
        // Secrets hold no newlines: a pasted key takes its first
        // row (copies trail a newline almost always), and the rest
        // is not a key.
        let text = if self.mask {
            text.lines().next().unwrap_or_default().to_string()
        } else {
            text
        };
        self.snapshot();
        self.insert_str(&text);
        self.last_action = LastAction::Other;
        self.redraw(diagnostics, context)
    }
}

/// Paint one menu content row: the candidate text in the value role,
/// and the frame's own two glyphs in the border role.
///
/// The row is `│ candidates… │`, and the interesting part is the
/// middle. Painting the whole row in one role is what made the menu
/// a dim box with a bright title: a candidate is read, so it wears
/// the value role, and only the two `│` that hold the box together
/// wear the frame's.
///
/// A row with no leading `│` (the menu's `… +N more` footer, when it
/// has one) is content all the way through, so it takes the value
/// role whole.
fn frame_content(row: &str, palette: &Palette) -> String {
    let Some(rest) = row.strip_prefix('│') else {
        return palette.card_value.wrap(row);
    };
    match rest.strip_suffix('│') {
        Some(middle) => format!(
            "{}{}{}",
            palette.card_border.wrap("│"),
            palette.card_value.wrap(middle),
            palette.card_border.wrap("│")
        ),
        None => format!(
            "{}{}",
            palette.card_border.wrap("│"),
            palette.card_value.wrap(rest)
        ),
    }
}

fn next_byte(input: &mut dyn BufRead) -> Result<Option<u8>, String> {
    let available = input.fill_buf().map_err(|e| format!("read input: {e}"))?;
    let Some(byte) = available.first().copied() else {
        return Ok(None);
    };
    input.consume(1);
    Ok(Some(byte))
}

/// Decode one UTF-8 character whose lead byte was already read.
/// Invalid sequences are dropped, matching the plain path's
/// refusal to act on non-UTF-8 input without killing the editor.
fn read_char(input: &mut dyn BufRead, lead: u8) -> Result<Option<char>, String> {
    if lead.is_ascii() {
        return Ok(Some(lead as char));
    }
    let width = if lead >= 0xf0 {
        4
    } else if lead >= 0xe0 {
        3
    } else if lead >= 0xc0 {
        2
    } else {
        return Ok(None);
    };
    let mut bytes = vec![lead];
    for _ in 1..width {
        match next_byte(input)? {
            Some(byte) => bytes.push(byte),
            None => return Ok(None),
        }
    }
    Ok(std::str::from_utf8(&bytes)
        .ok()
        .and_then(|text| text.chars().next()))
}

/// A submitted `/login` line, parsed by the driver: the key is
/// never a command argument, so a login line carries no secret
/// into the journal, the history, or the view.
enum LoginArgs {
    NotLogin,
    /// The provider list, for a bare `/login`: the operator asked to
    /// log in and did not say to whom, which is a request for the
    /// choices, not a usage error.
    List,
    Bad(String),
    Ready(String, Option<String>),
}

fn parse_login(text: &str) -> LoginArgs {
    let mut words = text.split_whitespace();
    if words.next() != Some("/login") {
        return LoginArgs::NotLogin;
    }
    let args: Vec<&str> = words.collect();
    match args.as_slice() {
        [] => LoginArgs::List,
        [provider] => LoginArgs::Ready(provider.to_string(), None),
        [provider, base_url] => LoginArgs::Ready(provider.to_string(), Some(base_url.to_string())),
        _ => LoginArgs::Bad("usage: /login <provider> [base-url]".to_string()),
    }
}

/// The providers a bare `/login` offers, with their login state.
///
/// A provider the store already holds is marked, so the list answers
/// "what can I log in to" and "what is already set up" in one line
/// each rather than sending the operator to `wisp models` to find out.
fn login_choices() -> Vec<String> {
    let stored = config::credentials::default_path()
        .and_then(|path| config::credentials::load_file(&path))
        .map(|entries| {
            entries
                .names()
                .cloned()
                .collect::<std::collections::BTreeSet<String>>()
        })
        .unwrap_or_default();
    provider::known_providers()
        .into_iter()
        .map(|(name, _)| {
            if stored.contains(name) {
                format!("/login {name}   (stored)")
            } else {
                format!("/login {name}")
            }
        })
        .collect()
}

/// Store the key (0600 credential store, as shell login does) and
/// attach the provider to the running session. Key-optional local
/// providers connect with an empty key and store nothing.
fn do_login(
    chat: &mut ChatSession,
    provider: &str,
    base_url: Option<&str>,
    key: &str,
) -> Result<String, String> {
    let key = key.trim();
    if key.is_empty() && !provider::key_optional(provider) {
        return Err("empty key: nothing stored".to_string());
    }
    if !key.is_empty() {
        let path = config::credentials::default_path()
            .map_err(|error| format!("credentials path: {error}"))?;
        config::credentials::store(&path, provider, key, base_url.unwrap_or(""))
            .map_err(|error| format!("login failed: {error}"))?;
    }
    chat.attach_provider(provider)
}

/// The interactive loop: editor for input, plain contract for
/// everything after a line is submitted. Falls back to [`run`]
/// when the terminal cannot be put in the editor's mode, so a
/// missing `stty` degrades to today's behavior instead of wedging.
pub(crate) fn run_interactive(
    chat: &mut ChatSession,
    input: &mut dyn BufRead,
    output: &mut dyn Write,
    diagnostics: &mut dyn Write,
    pump: &mut dyn TurnPump,
) -> Result<bool, String> {
    let Some(saved) = saved_term_state() else {
        return run(chat, input, output, diagnostics, true, pump);
    };
    let mut editor = Editor::new(History::load(History::default_path()));
    if let Some(width) = terminal_width() {
        editor.width = width;
    }
    editor.paint = Palette::load();
    let mut boarded = false;
    loop {
        // The raw-mode guard is entered before the line read and
        // held until the surface knows what to do with the line.
        //
        // It has to outlast the line read. A `/login` line is
        // followed by a *second* read — the masked key prompt — and
        // dropping the guard between the two put the terminal back
        // in the operator's own settings for the width of two `stty`
        // calls. In that window a Ctrl-C was not a cancel: the
        // terminal was in canonical mode again, so the tty turned
        // the byte into a SIGINT for the whole foreground process
        // group. The session went down with it, and so did the shell
        // behind it. The guard now covers both reads, so the key is
        // read with echo off and a Ctrl-C aborts the login the way
        // the prompt promises.
        let Some(guard) = TermGuard::enter(&saved) else {
            // The line editor is unavailable, so the loop falls back
            // to plain line discipline. Say so: the operator has
            // already seen the startup board and would otherwise
            // watch Tab completion and history stop working with no
            // explanation.
            let _ = writeln!(
                diagnostics,
                "wisp: the terminal editor is unavailable here; continuing with plain line input (no completion, no history)"
            );
            let _ = diagnostics.flush();
            return run(chat, input, output, diagnostics, true, pump);
        };
        let edited = {
            if !boarded {
                // First paint: the start card (the brand, the facts,
                // the standing notice) boxed in theme colors. Only
                // after the editor's mode actually engaged, so the
                // plain fallback never claims it.
                editor.paint = Palette::load();
                // The line surface's card: the shared facts plus this
                // session's own inventory, because this surface has
                // no strip and no palette to carry them.
                let block = chat.line_start_block();
                // The editor's raw mode has no output post-processing:
                // a bare \n would staircase, so the board's line
                // endings become \r\n for this write.
                let board_text = board(&block, editor.width, &editor.paint).replace('\n', "\r\n");
                write!(diagnostics, "{board_text}")
                    .and_then(|_| diagnostics.flush())
                    .map_err(|e| format!("write board: {e}"))?;
                boarded = true;
            }
            // One completion snapshot per edited line: the redraw
            // menu and the Tab completion both read it, and
            // rebuilding it per keystroke re-read every provider
            // catalog twice for every character typed. A switch on
            // the previous line is still what this line sees.
            //
            // The chord table is likewise per line: `/reload` may
            // have replaced it, and the next line reads with the
            // new map.
            let context = chat.completion_context();
            editor.set_bindings(chat.keybindings().clone());
            editor.read_line(input, diagnostics, &context, Some(&saved))
        };
        match edited? {
            EditedLine::Eof => {
                drop(guard);
                return Ok(!chat.run_failed());
            }
            EditedLine::Cancelled => {
                drop(guard);
                continue;
            }
            EditedLine::Chord(action) => {
                // The guard goes first: the answer is written with a
                // bare newline, which only lands right in the
                // operator's own terminal mode. The draft needs no
                // restore here — the next line's read reopens it.
                drop(guard);
                // No history push: history is typed lines, and a chord
                // is a keystroke. Typing the slash — the chord's
                // fallback — enters history the normal way.
                editor.paint = Palette::load();
                if !settle(
                    chat,
                    action.slash(),
                    input,
                    output,
                    diagnostics,
                    pump,
                    Some(&editor.paint),
                )? {
                    return Ok(!chat.run_failed());
                }
                continue;
            }
            EditedLine::Line(text) => {
                if text.trim().is_empty() {
                    drop(guard);
                    continue;
                }
                match parse_login(&text) {
                    LoginArgs::List => {
                        drop(guard);
                        for line in login_choices() {
                            writeln!(diagnostics, "{}", editor.paint.system.wrap(&line))
                                .map_err(|e| format!("write error: {e}"))?;
                        }
                        continue;
                    }
                    LoginArgs::Bad(usage) => {
                        // The guard goes first: the answer is written
                        // with a bare newline, which only lands
                        // right in the operator's own terminal mode.
                        drop(guard);
                        writeln!(
                            diagnostics,
                            "{}",
                            editor.paint.error.wrap(&format!("wisp: {usage}"))
                        )
                        .map_err(|e| format!("write error: {e}"))?;
                        continue;
                    }
                    LoginArgs::Ready(provider, base_url) => {
                        // The masked read is the same interaction,
                        // not a new one, so the guard is still held:
                        // the key is read with echo off, and a Ctrl-C
                        // aborts the login instead of signalling the
                        // process group. The /login line itself is
                        // never pushed to history and never reaches
                        // the session.
                        let key = editor.read_secret(input, diagnostics, &provider)?;
                        drop(guard);
                        match key {
                            Some(key) => match do_login(chat, &provider, base_url.as_deref(), &key)
                            {
                                Ok(line) => {
                                    writeln!(
                                        output,
                                        "{}",
                                        render_reply(&editor.paint, true, &line)
                                    )
                                    .and_then(|_| output.flush())
                                    .map_err(|e| format!("write result: {e}"))?;
                                }
                                Err(error) => {
                                    // The key was refused or could not be
                                    // stored, so the credential operation
                                    // failed: the run says so, the way
                                    // `wisp login` says it with a non-zero
                                    // exit.
                                    chat.note_run_failure();
                                    writeln!(
                                        diagnostics,
                                        "{}",
                                        editor.paint.error.wrap(&format!("wisp: {error}"))
                                    )
                                    .map_err(|e| format!("write error: {e}"))?;
                                }
                            },
                            None => {
                                // An aborted key prompt stored nothing,
                                // and `wisp login` reports an abort the
                                // same way: a non-zero exit.
                                chat.note_run_failure();
                                writeln!(
                                    diagnostics,
                                    "{}",
                                    editor.paint.system.wrap("login aborted: nothing stored")
                                )
                                .map_err(|e| format!("write error: {e}"))?;
                            }
                        }
                        continue;
                    }
                    LoginArgs::NotLogin => {
                        // A turn runs in the operator's own terminal
                        // settings, so the guard goes back first.
                        drop(guard);
                    }
                }
                editor.history.push(&text);
                // Re-read the theme each line: a /styles switch or
                // a hand edit repaints the next line, not the next
                // process.
                editor.paint = Palette::load();
                if !settle(
                    chat,
                    &text,
                    input,
                    output,
                    diagnostics,
                    pump,
                    Some(&editor.paint),
                )? {
                    return Ok(!chat.run_failed());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// Editor tests mutate `VISUAL`/`EDITOR`, which is
    /// process-global: serialize them so a parallel test never
    /// reads another test's editor.
    static EDITOR_SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn editor_serial() -> std::sync::MutexGuard<'static, ()> {
        EDITOR_SERIAL
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Writes an executable script-editor into a fresh temp dir;
    /// returns the dir (removed by the caller) and the script.
    fn script_editor(body: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "wisp-edit-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("editor dir");
        let script = dir.join("editor.sh");
        std::fs::write(&script, body).expect("editor script");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700))
                .expect("editor runs");
        }
        (dir, script)
    }

    /// Runs one line with Ctrl-G pressed after the typed text,
    /// under the given editor environment.
    fn drive_external_edit(
        typed: &[u8],
        visual: Option<&str>,
        editor: Option<&str>,
    ) -> (EditedLine, Vec<u8>) {
        let _guard = editor_serial();
        let previous_visual = std::env::var_os("VISUAL");
        let previous_editor = std::env::var_os("EDITOR");
        match visual {
            Some(value) => std::env::set_var("VISUAL", value),
            None => std::env::remove_var("VISUAL"),
        }
        match editor {
            Some(value) => std::env::set_var("EDITOR", value),
            None => std::env::remove_var("EDITOR"),
        }
        let mut sequence = typed.to_vec();
        sequence.push(0x07);
        sequence.push(b'\r');
        let mut editor = Editor::new(History::load(None));
        let mut diagnostics = Vec::new();
        let line = editor
            .read_line(
                &mut Cursor::new(sequence),
                &mut diagnostics,
                &editor_ctx(),
                Some("sane"),
            )
            .expect("edited line reads");
        match previous_visual {
            Some(value) => std::env::set_var("VISUAL", value),
            None => std::env::remove_var("VISUAL"),
        }
        match previous_editor {
            Some(value) => std::env::set_var("EDITOR", value),
            None => std::env::remove_var("EDITOR"),
        }
        (line, diagnostics)
    }

    #[test]
    fn input_is_bounded_and_eof_is_not_a_prompt() {
        assert_eq!(
            line(&mut Cursor::new(b"one\ntwo\n")).unwrap(),
            Some("one".into())
        );
        assert_eq!(line(&mut Cursor::new(b"")).unwrap(), None);
        assert!(line(&mut Cursor::new(vec![b'x'; MAX_LINE_BYTES + 1])).is_err());
        assert!(line(&mut Cursor::new(vec![0xff])).is_err());
    }

    /// Serializes the tests that scope `WISP_UI_ANSWER_WAIT_SECS`:
    /// the process environment is global, so two of them running
    /// together would each restore the other's value.
    static UI_WAIT_SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct ScopedUiWait {
        previous: Option<String>,
        _serial: std::sync::MutexGuard<'static, ()>,
    }

    impl ScopedUiWait {
        fn set(secs: &str) -> Self {
            let serial = UI_WAIT_SERIAL
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let previous = std::env::var("WISP_UI_ANSWER_WAIT_SECS").ok();
            std::env::set_var("WISP_UI_ANSWER_WAIT_SECS", secs);
            Self {
                previous,
                _serial: serial,
            }
        }

        /// Points both config layers at an empty scratch file: a
        /// supervised loop opens a real session, and the operator's
        /// own config (hard-denies included) must not leak in.
        fn with_clean_config(self, home: &std::path::Path) -> ScopedSupervised {
            use std::os::unix::fs::PermissionsExt as _;
            let config = home.join("config");
            std::fs::write(&config, "").expect("empty config stages");
            std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o600))
                .expect("config is owner-only");
            let previous_user = std::env::var(config::CONFIG_FILE_ENV).ok();
            let previous_project = std::env::var(config::PROJECT_CONFIG_ENV).ok();
            std::env::set_var(config::CONFIG_FILE_ENV, &config);
            std::env::set_var(config::PROJECT_CONFIG_ENV, &config);
            ScopedSupervised {
                _wait: self,
                previous_user,
                previous_project,
            }
        }
    }

    impl Drop for ScopedUiWait {
        fn drop(&mut self) {
            match self.previous.take() {
                Some(value) => std::env::set_var("WISP_UI_ANSWER_WAIT_SECS", value),
                None => std::env::remove_var("WISP_UI_ANSWER_WAIT_SECS"),
            }
        }
    }

    struct ScopedSupervised {
        _wait: ScopedUiWait,
        previous_user: Option<String>,
        previous_project: Option<String>,
    }

    impl Drop for ScopedSupervised {
        fn drop(&mut self) {
            match self.previous_user.take() {
                Some(value) => std::env::set_var(config::CONFIG_FILE_ENV, value),
                None => std::env::remove_var(config::CONFIG_FILE_ENV),
            }
            match self.previous_project.take() {
                Some(value) => std::env::set_var(config::PROJECT_CONFIG_ENV, value),
                None => std::env::remove_var(config::PROJECT_CONFIG_ENV),
            }
        }
    }

    #[test]
    fn questions_need_explicit_consent_and_eof_refuses() {
        // No wait scoped: EOF refuses fast, exactly as before. The
        // var is cleared under the serial lock so an ambient
        // setting cannot turn this fast refusal into a wait.
        let _serial = UI_WAIT_SERIAL
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let previous = std::env::var("WISP_UI_ANSWER_WAIT_SECS").ok();
        std::env::remove_var("WISP_UI_ANSWER_WAIT_SECS");
        let root = testsupport::scratch::scratch("wisp-plain-q");
        let mut diagnostics = Vec::new();
        assert!(question(
            &mut Cursor::new(b"maybe\ny\n"),
            &mut diagnostics,
            "q-0",
            "allow?",
            &root,
            "s-1",
        )
        .unwrap());
        assert!(String::from_utf8(diagnostics)
            .unwrap()
            .contains("no permission has been granted"));
        assert!(!question(
            &mut Cursor::new(b"no\n"),
            &mut Vec::new(),
            "q-0",
            "allow?",
            &root,
            "s-1",
        )
        .unwrap());
        assert!(question(
            &mut Cursor::new(b""),
            &mut Vec::new(),
            "q-0",
            "allow?",
            &root,
            "s-1",
        )
        .is_err());
        match previous {
            Some(value) => std::env::set_var("WISP_UI_ANSWER_WAIT_SECS", value),
            None => std::env::remove_var("WISP_UI_ANSWER_WAIT_SECS"),
        }
    }

    /// Closed stdin plus a scoped wait reads the supervisor's
    /// answer for the question's id: a pre-seeded `y` grants, and
    /// an answer to another question is not this one.
    #[test]
    fn closed_stdin_with_a_wait_reads_the_supervisors_answer() {
        let _wait = ScopedUiWait::set("10");
        let root = testsupport::scratch::scratch("wisp-plain-ui");
        let answers = root.join(corelib::inbox::UI_ANSWER_FILE);
        corelib::inbox::append_ui_answer(
            &answers,
            &corelib::inbox::InboxMessage {
                token: "q-other".to_string(),
                session: "s-1".to_string(),
                text: "n".to_string(),
            },
        )
        .expect("the other answer appends");
        corelib::inbox::append_ui_answer(
            &answers,
            &corelib::inbox::InboxMessage {
                token: "q-1".to_string(),
                session: "s-1".to_string(),
                text: "y".to_string(),
            },
        )
        .expect("the answer appends");
        assert!(
            question(
                &mut Cursor::new(b""),
                &mut Vec::new(),
                "q-1",
                "allow?",
                &root,
                "s-1",
            )
            .expect("the supervisor answered"),
            "the pre-seeded yes grants"
        );
    }

    /// The wait is reactive: an answer that lands mid-wait is
    /// picked up, and a wait nobody answers refuses at the
    /// deadline instead of hanging.
    #[test]
    fn the_wait_picks_up_a_late_answer_and_refuses_at_the_deadline() {
        let _wait = ScopedUiWait::set("10");
        let root = testsupport::scratch::scratch("wisp-plain-ui-late");
        let writer = root.join(corelib::inbox::UI_ANSWER_FILE);
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(200));
            corelib::inbox::append_ui_answer(
                &writer,
                &corelib::inbox::InboxMessage {
                    token: "q-9".to_string(),
                    session: "s-1".to_string(),
                    text: "n".to_string(),
                },
            )
            .expect("the late answer appends");
        });
        assert!(
            !question(
                &mut Cursor::new(b""),
                &mut Vec::new(),
                "q-9",
                "allow?",
                &root,
                "s-1",
            )
            .expect("the late answer lands"),
            "the late no refuses"
        );
        drop(_wait);

        let _wait = ScopedUiWait::set("1");
        let error = question(
            &mut Cursor::new(b""),
            &mut Vec::new(),
            "q-0",
            "allow?",
            &root,
            "s-1",
        )
        .expect_err("nobody answers");
        assert!(
            error.contains("no supervisor answer within 1s"),
            "the deadline refuses out loud: {error}"
        );
    }

    /// The supervised loop end to end: stdin holds the prompts and
    /// then ends, the edit parks under Ask, the park publishes its
    /// question, the supervisor answers from the outbox, and the
    /// grant applies the edit. The stand-in supervisor is a thread
    /// — it watches the outbox file and answers the first confirm
    /// it sees — because what is under test is the loop, not the
    /// shell. The edit target lives outside the session root: the
    /// quota guard would refuse a staged file inside it.
    #[test]
    fn a_supervised_park_is_answered_from_the_outbox_and_resumes() {
        let home = testsupport::scratch::scratch("wisp-plain-supervised-home");
        let _supervised = ScopedUiWait::set("30").with_clean_config(&home);
        let root = testsupport::scratch::scratch("wisp-plain-supervised");
        let target = home.join("notes.txt");
        std::fs::write(&target, "before\n").expect("edit target stages");
        let watch = root.clone();
        let supervisor = std::thread::spawn(move || {
            let outbox = watch.join(corelib::inbox::UI_FILE);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(25);
            loop {
                let (requests, _) =
                    corelib::inbox::read_ui_from(&outbox, 0).expect("the outbox reads");
                if let Some(ask) = requests
                    .iter()
                    .find(|ask| ask.text.starts_with("confirm\n"))
                {
                    corelib::inbox::append_ui_answer(
                        &watch.join(corelib::inbox::UI_ANSWER_FILE),
                        &corelib::inbox::InboxMessage {
                            token: ask.token.clone(),
                            session: ask.session.clone(),
                            text: "y".to_string(),
                        },
                    )
                    .expect("the answer appends");
                    return;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "no parked question appeared"
                );
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        });
        let mut chat = ChatSession::open(&root, None).expect("open session");
        let mut output = Vec::new();
        let mut diagnostics = Vec::new();
        let input = format!(
            "/policy ask\n/edit {} :: before :: after\n",
            target.display()
        );
        let settled = run(
            &mut chat,
            &mut Cursor::new(input.into_bytes()),
            &mut output,
            &mut diagnostics,
            false,
            &mut crate::session::NullPump,
        )
        .expect("the supervised loop runs");
        assert!(
            settled,
            "the loop settles clean: {:?}",
            String::from_utf8_lossy(&diagnostics)
        );
        supervisor.join().expect("the supervisor answered");
        let landed = std::fs::read_to_string(&target).expect("target reads");
        assert!(
            landed.contains("after"),
            "the granted edit applied: {landed:?}"
        );
    }

    #[test]
    fn successive_prompts_print_one_settled_result_each() {
        let root = testsupport::scratch::scratch("wisp-plain-loop");
        let mut chat = ChatSession::open(&root, None).expect("open session");
        chat.configure_plain_provider();
        let mut output = Vec::new();
        let mut diagnostics = Vec::new();
        assert!(run(
            &mut chat,
            &mut Cursor::new(b"!printf first\n!printf second\n/quit\nnot executed\n"),
            &mut output,
            &mut diagnostics,
            false,
            &mut crate::session::NullPump,
        )
        .expect("plain loop"));
        let result = String::from_utf8(output).unwrap();
        assert_eq!(
            result.matches("[exit 0]").count(),
            2,
            "one result per turn: {result}"
        );
        assert!(result.contains("first"));
        assert!(result.contains("second"));
        assert!(!result.contains("not executed"));
        assert!(diagnostics.is_empty());
    }

    #[test]
    fn approval_answers_dispatch_only_after_explicit_yes() {
        for answer in ["y\n", "n\n", ""] {
            let root = testsupport::scratch::scratch("wisp-plain-approval");
            let target = root.join("edit.txt");
            std::fs::write(&target, "before\n").unwrap();
            std::fs::create_dir(root.join("session")).unwrap();
            let mut chat = ChatSession::open(&root.join("session"), None).expect("open session");
            let commands = format!(
                "/policy ask\n/edit {} :: before :: after\n{answer}",
                target.display()
            );
            let mut output = Vec::new();
            let mut diagnostics = Vec::new();
            let _ = run(
                &mut chat,
                &mut Cursor::new(commands.as_bytes()),
                &mut output,
                &mut diagnostics,
                false,
                &mut crate::session::NullPump,
            )
            .expect("plain loop settles");
            let changed = std::fs::read_to_string(&target).unwrap();
            assert_eq!(
                changed,
                if answer == "y\n" {
                    "after\n"
                } else {
                    "before\n"
                }
            );
            let questions = String::from_utf8(diagnostics).unwrap();
            assert!(
                questions.contains("[y/n]"),
                "question must be visible: {questions}"
            );
            if answer.is_empty() {
                assert!(
                    questions.contains("not approved"),
                    "EOF refuses visibly: {questions}"
                );
            }
        }
    }

    #[test]
    fn a_failed_turn_does_not_poison_the_next() {
        let root = testsupport::scratch::scratch("wisp-plain-banner-take");
        let mut chat = ChatSession::open(&root, None).expect("open session");
        chat.configure_plain_provider();
        let mut output = Vec::new();
        let mut diagnostics = Vec::new();
        assert!(!run(
            &mut chat,
            &mut Cursor::new(b"!printf first\n/no-such-command\n!printf second\n"),
            &mut output,
            &mut diagnostics,
            false,
            &mut crate::session::NullPump,
        )
        .expect("plain loop settles"));
        let result = String::from_utf8(output).unwrap();
        // The banner is taken when reported: the failure prints once
        // and the turn after it still settles.
        assert_eq!(
            result.matches("[exit 0]").count(),
            2,
            "the turns around the failure still settle: {result}"
        );
        let errors = String::from_utf8(diagnostics).unwrap();
        assert_eq!(
            errors.matches("unknown session command").count(),
            1,
            "the failure is reported once, not replayed: {errors}"
        );
    }

    /// A masked buffer holds a key, not a word. Completing it would
    /// rewrite part of a pasted key with a filesystem path, and the
    /// corrupted value is what the credential store would keep.
    #[test]
    fn a_masked_prompt_never_completes() {
        let dir = testsupport::scratch::scratch("wisp-plain-mask");
        std::fs::write(dir.join("hello.py"), "x").expect("file writes");
        let mut ctx = editor_ctx();
        ctx.cwd = dir.clone();

        // The fixture completes: the same buffer is completed when
        // the prompt is not masked, so the assertion below is about
        // the mask and not about a path that never matched.
        let mut plain = Editor::new(History::load(None));
        for character in "./he".chars() {
            plain.insert(character);
        }
        let mut diagnostics = Vec::new();
        plain
            .complete(&mut diagnostics, &ctx)
            .expect("completion runs");
        assert!(
            plain.text().contains("hello.py"),
            "the unmasked prompt completes a path: {:?}",
            plain.text()
        );

        let mut masked = Editor::new(History::load(None));
        masked.mask = true;
        for character in "./he".chars() {
            masked.insert(character);
        }
        let mut diagnostics = Vec::new();
        masked
            .complete(&mut diagnostics, &ctx)
            .expect("completion runs");
        assert_eq!(masked.text(), "./he", "a masked buffer is never completed");
    }

    /// A command the operator indented by accident is still a
    /// command. Before the fix the leading blank made the line a
    /// prompt, so the model answered it instead of the session
    /// running it.
    #[test]
    fn an_indented_slash_command_is_still_a_command() {
        let root = testsupport::scratch::scratch("wisp-plain-indented-command");
        let mut chat = ChatSession::open(&root, None).expect("open session");
        chat.configure_plain_provider();
        let mut output = Vec::new();
        let mut diagnostics = Vec::new();
        run(
            &mut chat,
            &mut Cursor::new(b" /help\n/quit\n"),
            &mut output,
            &mut diagnostics,
            false,
            &mut crate::session::NullPump,
        )
        .expect("plain loop");
        let result = String::from_utf8(output).expect("utf8");
        assert!(
            !result.contains("echo:") && !result.contains("[exit"),
            "the indented command ran instead of being sent to the model: {result}"
        );
        assert!(
            diagnostics.is_empty(),
            "the indented command ran without an error: {:?}",
            String::from_utf8_lossy(&diagnostics)
        );
    }

    /// The menu says one line about the row the marker is on.
    ///
    /// The completer pays for these strings — a provider's login state,
    /// a command's argument hint — and the menu used to drop them, so
    /// the list was a column of names the operator had to decode: a
    /// provider list said nothing about which ones were ready. The line
    /// follows the pick, so it always describes the row Enter would
    /// take rather than the first one.
    #[test]
    fn the_menu_footer_describes_the_picked_row() {
        let context = CompletionContext {
            commands: vec![
                crate::complete::Candidate::sourced("help", "show the command reference", "", ""),
                crate::complete::Candidate::sourced("model", "switch the live model", "[id]", ""),
            ],
            ..CompletionContext::default()
        };
        let mut editor = Editor::new(History::load(None));
        editor.width = 80;
        editor.buffer = "/".chars().collect();
        editor.cursor = editor.buffer.len();
        let rows = editor.suggestion_rows(&context);
        let joined = rows.join("\n");
        assert!(
            joined.contains("show the command reference"),
            "the picked row's own line is shown:\n{joined}"
        );
        // The second row's line names its argument hint, because a
        // command's hint is what it takes and that is what the operator
        // needs before pressing Enter.
        assert!(
            !joined.contains("switch the live model"),
            "only the picked row's line is shown, not every row's:\n{joined}"
        );
        // Moving the pick moves the line with it.
        editor.move_pick(true);
        let rows = editor.suggestion_rows(&context);
        let joined = rows.join("\n");
        assert!(
            joined.contains("switch the live model") && joined.contains("[id]"),
            "the footer follows the pick and says what it takes:\n{joined}"
        );
    }

    /// The suggestion block never exceeds the terminal width.
    ///
    /// `column = widest + 2` had no cap, so one long candidate — a
    /// path, a model id — made the column wider than the terminal and
    /// every row of the block hard-wrapped into a staircase: at width
    /// 80 a 100-column candidate emitted rows that ran off the right
    /// edge and wrapped their own closing border onto the next line.
    /// The comment above the arithmetic described a fitting rule the
    /// code did not implement.
    #[test]
    fn the_suggestion_block_fits_the_terminal_width() {
        // A command candidate is the bare name (the slash is added
        // when it is inserted), so the long one is a name and the
        // buffer is a `/` prefix that matches it.
        let long = format!("edit{}", "z".repeat(100));
        let context = CompletionContext {
            commands: vec![
                crate::complete::Candidate::described(long.clone(), "file"),
                crate::complete::Candidate::described("help".to_string(), "command"),
            ],
            ..CompletionContext::default()
        };
        for width in [80usize, 40, 120] {
            let mut editor = Editor::new(History::load(None));
            editor.width = width;
            editor.buffer = "/edit".chars().collect();
            editor.cursor = editor.buffer.len();
            let rows = editor.suggestion_rows(&context);
            assert!(!rows.is_empty(), "the menu opens for a matching prefix");
            for row in &rows {
                let measured = display_width(row);
                assert!(
                    measured <= width,
                    "a menu row fits the {width}-column terminal, got {measured}: {row:?}"
                );
            }
        }
    }

    fn editor_ctx() -> CompletionContext {
        CompletionContext {
            commands: vec![
                "help".into(),
                "model".into(),
                "models".into(),
                "quit".into(),
            ],
            ..CompletionContext::default()
        }
    }

    /// The word motions cross one word at a time.
    ///
    /// The editor had no word motion at all: every word-wise move
    /// was a repeated arrow, and a long argument was one keypress per
    /// character. The rule is readline's — the whitespace goes first
    /// going back, and the caret lands *on* the next word going
    /// forward, so two presses cross two words.
    #[test]
    fn the_word_motions_cross_one_word_at_a_time() {
        let mut editor = Editor::new(History::load(None));
        editor.buffer = "alpha beta gamma".chars().collect();
        editor.bytes = editor.buffer.iter().map(|ch| ch.len_utf8()).sum();
        editor.cursor = editor.buffer.len();

        editor.move_word_back();
        assert_eq!(editor.cursor, 11, "the caret lands on the last word");
        editor.move_word_back();
        assert_eq!(editor.cursor, 6, "then on the one before it");
        editor.move_word_back();
        assert_eq!(editor.cursor, 0, "then on the first");

        editor.move_word_forward();
        assert_eq!(editor.cursor, 6, "forward lands on the next word");
        editor.move_word_forward();
        assert_eq!(editor.cursor, 11, "and on the one after it");
        editor.move_word_forward();
        assert_eq!(editor.cursor, 16, "and on the end of the line");
    }

    /// The word kills remove a word and leave the space before it.
    ///
    /// `Ctrl-W` on "alpha beta" leaves "alpha " — the word goes, the
    /// gap stays — which is what makes a second press kill the next
    /// word rather than the same one again.
    #[test]
    fn the_word_kills_remove_one_word_each() {
        let mut editor = Editor::new(History::load(None));
        editor.buffer = "alpha beta gamma".chars().collect();
        editor.bytes = editor.buffer.iter().map(|ch| ch.len_utf8()).sum();
        editor.cursor = editor.buffer.len();

        editor.kill_word_back();
        assert_eq!(editor.text(), "alpha beta ");
        assert_eq!(editor.cursor, 11, "the caret sits where the word was");

        editor.kill_word_back();
        assert_eq!(editor.text(), "alpha ");
        assert_eq!(editor.cursor, 6);

        // The forward kill takes the word after the caret and the gap
        // in front of it, because the caret lands on the *start* of
        // the next word: the two kills are mirrors, each removing the
        // word and the space on the side it moves toward.
        let mut editor = Editor::new(History::load(None));
        editor.buffer = "alpha beta gamma".chars().collect();
        editor.bytes = editor.buffer.iter().map(|ch| ch.len_utf8()).sum();
        editor.cursor = 0;
        editor.kill_word_forward();
        assert_eq!(editor.text(), "beta gamma");
        assert_eq!(editor.cursor, 0, "the caret does not move");
    }

    /// A word kill keeps the byte count in step.
    ///
    /// The byte count is what the line cap checks. A kill that
    /// forgets it leaves the editor believing the line is longer than
    /// it is, and the cap then refuses a keystroke the operator made
    /// room for — on a line with wide glyphs the drift is a whole
    /// character per kill.
    #[test]
    fn a_word_kill_keeps_the_byte_count_in_step() {
        let mut editor = Editor::new(History::load(None));
        editor.buffer = "héllo wörld".chars().collect();
        editor.bytes = editor.buffer.iter().map(|ch| ch.len_utf8()).sum();
        let before = editor.bytes;
        editor.cursor = editor.buffer.len();
        editor.kill_word_back();
        assert_eq!(editor.text(), "héllo ");
        assert_eq!(
            editor.bytes,
            editor.buffer.iter().map(|ch| ch.len_utf8()).sum::<usize>(),
            "the byte count matches the buffer"
        );
        assert!(editor.bytes < before, "the kill removed bytes");
    }

    /// Ctrl-Left and Ctrl-Right move by word.
    ///
    /// The editor consumed `ESC [ 1 ; 5 C` and did nothing with it,
    /// so Ctrl-Right was a key that arrived and went nowhere. The
    /// terminals disagree on the spelling, so the modifier that means
    /// "by word" is what the binding names.
    #[test]
    fn the_modified_arrows_move_by_word() {
        for (params, left, right) in [
            ("1;5", Key::CtrlLeft, Key::CtrlRight),
            ("1;3", Key::AltLeft, Key::AltRight),
            ("5", Key::CtrlLeft, Key::CtrlRight),
            ("3", Key::AltLeft, Key::AltRight),
        ] {
            let editor = Editor::new(History::load(None));
            for (key, final_byte) in [(left, b'D'), (right, b'C')] {
                let sequence = format!("\x1b[{params}{}", final_byte as char);
                let mut input = std::io::Cursor::new(sequence.into_bytes());
                // The ESC byte is consumed by the dispatch arm; the
                // parser reads what follows it.
                assert_eq!(input.fill_buf().unwrap()[0], 0x1b);
                input.consume(1);
                match editor.read_escape_key(&mut input).expect("sequence parses") {
                    EscapeKey::Key(parsed) => {
                        assert_eq!(parsed, key, "{params} names its modifier")
                    }
                    other => panic!("{params} parses to a key: {other:?}"),
                }
            }
        }
        // The named keys resolve to the word motions, and an unknown
        // modifier parses to nothing at all.
        let editor = Editor::new(History::load(None));
        assert_eq!(
            editor.bindings.resolve(&Key::CtrlLeft),
            Some(Action::WordBack)
        );
        assert_eq!(
            editor.bindings.resolve(&Key::AltRight),
            Some(Action::WordForward)
        );
        let mut input = std::io::Cursor::new(b"[1;2C".to_vec());
        assert!(
            matches!(editor.read_escape_key(&mut input), Ok(EscapeKey::Ignore)),
            "an unknown modifier is unbound"
        );
    }

    /// Enter on a directory pick walks into it instead of submitting.
    ///
    /// The resolver refuses `@src/` as a directory, so Enter taking
    /// that pick *and* submitting it handed the operator an error for
    /// the very name the surface had just recommended. A directory is
    /// a move: it lands in the line and the line stays open, so the
    /// next menu is the directory's contents.
    #[test]
    fn a_directory_pick_walks_instead_of_submitting() {
        let root = testsupport::scratch::scratch("wisp-mention-walk");
        let path = root.as_path().to_path_buf();
        std::fs::create_dir_all(path.join("src")).expect("scratch directory");
        std::fs::write(path.join("src/main.rs"), "fn main() {}\n").expect("scratch file");
        let context = CompletionContext {
            cwd: path,
            ..CompletionContext::default()
        };
        let mut editor = Editor::new(History::load(None));
        editor.width = 80;
        editor.buffer = "@sr".chars().collect();
        editor.cursor = editor.buffer.len();
        editor.bytes = editor.buffer.iter().map(|ch| ch.len_utf8()).sum();
        editor.suggestion_rows(&context);
        assert!(
            editor.accept_menu_pick(),
            "a directory pick is a move, not an answer"
        );
        assert_eq!(editor.text(), "@src/", "the line stands in the directory");

        // A file pick is an answer, and Enter submits it.
        editor.buffer = "@src/ma".chars().collect();
        editor.cursor = editor.buffer.len();
        editor.bytes = editor.buffer.iter().map(|ch| ch.len_utf8()).sum();
        editor.suggestion_rows(&context);
        assert!(!editor.accept_menu_pick(), "a file pick is an answer");
        assert_eq!(editor.text(), "@src/main.rs");
    }

    /// A mention pick is taken on Enter.
    ///
    /// The pick carries its `@`, and the guard that says "a pick that
    /// does not start with a slash is not a command" would have
    /// rejected it — so the mention menu was a menu the operator
    /// could look at and not use.
    #[test]
    fn a_mention_pick_is_taken_on_enter() {
        let root = testsupport::scratch::scratch("wisp-mention-pick");
        let path = root.as_path().to_path_buf();
        let src = path.join("src");
        std::fs::create_dir_all(&src).expect("scratch src directory");
        std::fs::write(src.join("main.rs"), "fn main() {}\n").expect("scratch file");
        let context = CompletionContext {
            cwd: path,
            ..CompletionContext::default()
        };
        let mut editor = Editor::new(History::load(None));
        editor.width = 80;
        editor.buffer = "@src/ma".chars().collect();
        editor.cursor = editor.buffer.len();
        editor.bytes = editor.buffer.iter().map(|ch| ch.len_utf8()).sum();
        // The menu the operator is looking at.
        let rows = editor.suggestion_rows(&context);
        assert!(!rows.is_empty(), "the mention menu opened: {rows:?}");
        editor.accept_menu_pick();
        assert_eq!(
            editor.text(),
            "@src/main.rs",
            "the pick was taken and keeps its mention marker"
        );
    }

    /// The caret is placed by terminal columns, not by character
    /// count. A wide glyph occupies two cells, so a character count
    /// put the caret in the wrong cell and the next keystroke
    /// overwrote the wrong one.
    #[test]
    fn the_caret_is_placed_by_display_columns() {
        let mut editor = Editor::new(History::load(None));
        for character in "中".chars() {
            editor.insert(character);
        }
        let mut out = Vec::new();
        editor.redraw(&mut out, &editor_ctx()).expect("redraw runs");
        let text = String::from_utf8(out).expect("utf8");
        // The prompt label is six columns wide and the ideograph is
        // two, so the caret belongs at column eight.
        assert!(
            text.contains("\u{1b}[8C"),
            "the caret lands after the wide glyph: {text:?}"
        );
        assert!(
            !text.contains("\u{1b}[6C"),
            "the caret is not placed by character count: {text:?}"
        );
    }

    /// The line cap is a byte cap, like the piped path's. Before the
    /// fix the editor counted characters, so the same number of
    /// four-byte ideographs was four times the documented limit.
    #[test]
    fn the_line_cap_counts_bytes_not_characters() {
        let mut editor = Editor::new(History::load(None));
        // Exactly the byte cap in four-byte characters.
        for _ in 0..(MAX_LINE_BYTES / 4) {
            editor.insert('😀');
        }
        assert_eq!(
            editor.text().chars().count(),
            MAX_LINE_BYTES / 4,
            "the characters fit: they are exactly the byte cap"
        );
        // One more would cross the byte cap.
        editor.insert('😀');
        assert_eq!(
            editor.text().chars().count(),
            MAX_LINE_BYTES / 4,
            "the byte cap stops the line before it passes the limit"
        );
        // And the counter stayed in step: removing one makes room for
        // exactly one more.
        editor.remove_at_cursor();
        editor.insert('😀');
        assert_eq!(
            editor.text().chars().count(),
            MAX_LINE_BYTES / 4,
            "the byte count tracks the buffer through a removal"
        );
    }

    #[test]
    fn login_lines_parse_without_a_key_argument() {
        assert!(matches!(parse_login("/model"), LoginArgs::NotLogin));
        assert!(matches!(parse_login("/loginx"), LoginArgs::NotLogin));
        assert!(matches!(parse_login("/login"), LoginArgs::List));
        assert!(matches!(
            parse_login("/login minimax"),
            LoginArgs::Ready(ref provider, None) if provider == "minimax"
        ));
        assert!(matches!(
            parse_login("/login lmstudio http://127.0.0.1:1234"),
            LoginArgs::Ready(_, Some(ref url)) if url == "http://127.0.0.1:1234"
        ));
        assert!(matches!(parse_login("/login a b c"), LoginArgs::Bad(_)));
    }

    #[test]
    fn secret_reads_are_masked_and_abortable() {
        let mut editor = Editor::new(History::load(None));
        let mut diagnostics = Vec::new();
        let key = editor
            .read_secret(
                &mut Cursor::new(b"s3cr3t-key\r"),
                &mut diagnostics,
                "minimax",
            )
            .expect("secret reads");
        assert_eq!(key.as_deref(), Some("s3cr3t-key"));
        let shown = String::from_utf8(diagnostics).unwrap();
        assert!(shown.contains('•'), "bullets render: {shown:?}");
        assert!(
            !shown.contains("s3cr3t-key"),
            "the key never renders: {shown:?}"
        );
        assert!(shown.contains("minimax key:"), "labelled prompt: {shown:?}");
        assert!(editor.buffer.is_empty(), "buffer wiped after secret read");

        let mut editor = Editor::new(History::load(None));
        let key = editor
            .read_secret(&mut Cursor::new(b"part\x03"), &mut Vec::new(), "minimax")
            .expect("abort reads");
        assert_eq!(key, None, "Ctrl-C aborts, never a partial key");
    }

    #[test]
    fn editor_shows_options_as_a_slash_command_is_typed() {
        let mut editor = Editor::new(History::load(None));
        let mut diagnostics = Vec::new();
        let line = editor
            .read_line(
                &mut Cursor::new(b"/mo\r"),
                &mut diagnostics,
                &editor_ctx(),
                None,
            )
            .expect("edited line reads");
        // Enter took the menu's pick: the list was the operator's
        // answer, so submitting the bare fragment would have been a
        // name no command answers to.
        assert_eq!(line, EditedLine::Line("/model".into()));
        let shown = String::from_utf8(diagnostics).unwrap();
        assert!(
            shown.contains("/model") && shown.contains("/models"),
            "options render as a menu under the prompt without Tab: {shown:?}"
        );
        // The menu is a titled, bordered block that says how many
        // candidates there are: a bare list of names reads as part of
        // whatever frame is above it.
        assert!(
            shown.contains('┌')
                && shown.contains("commands")
                && shown.contains('│')
                && shown.contains('└'),
            "the menu is a titled block: {shown:?}"
        );
    }

    /// A chord summons its slash without eating the draft.
    ///
    /// Ctrl-O is help over the composer, not a submit: the keystroke
    /// returns the chord, and the next line reopens on the stashed
    /// draft, so the prompt the chord was summoned over survives it.
    #[test]
    fn chord_help_fires_and_the_draft_survives_it() {
        let mut editor = Editor::new(History::load(None));
        let mut diagnostics = Vec::new();
        let fired = editor
            .read_line(
                &mut Cursor::new(b"hel\x0f"),
                &mut diagnostics,
                &editor_ctx(),
                None,
            )
            .expect("chord reads");
        assert_eq!(fired, EditedLine::Chord(ChordAction::Help));
        let restored = editor
            .read_line(
                &mut Cursor::new(b"\r"),
                &mut diagnostics,
                &editor_ctx(),
                None,
            )
            .expect("restored line reads");
        assert_eq!(restored, EditedLine::Line("hel".into()));
    }

    /// Each chord maps to the slash it summons, so the settled answer
    /// is exactly what typing the command would have produced — and
    /// the typed command is the fallback when a terminal swallows the
    /// keystroke.
    #[test]
    fn chords_map_to_the_slash_they_summon() {
        assert_eq!(ChordAction::Help.slash(), "/hotkeys");
        assert_eq!(ChordAction::Thinking.slash(), "/thinking");
        assert_eq!(ChordAction::Picker.slash(), "/model");
        let mut editor = Editor::new(History::load(None));
        let mut diagnostics = Vec::new();
        for (byte, action) in [
            (0x0f, ChordAction::Help),
            (0x14, ChordAction::Thinking),
            (0x10, ChordAction::Picker),
        ] {
            let fired = editor
                .read_line(
                    &mut Cursor::new(vec![byte]),
                    &mut diagnostics,
                    &editor_ctx(),
                    None,
                )
                .expect("chord reads");
            assert_eq!(fired, EditedLine::Chord(action));
        }
    }

    /// Secret prompts are modal: chords stay dead on a masked line, so
    /// a stray Ctrl-O over a key entry never summons output beside the
    /// credential being typed.
    #[test]
    fn chords_stay_dead_on_secret_lines() {
        let mut editor = Editor::new(History::load(None));
        editor.mask = true;
        let mut diagnostics = Vec::new();
        let line = editor
            .read_line(
                &mut Cursor::new(b"x\x0f\x14\x10\r"),
                &mut diagnostics,
                &editor_ctx(),
                None,
            )
            .expect("secret line reads");
        assert_eq!(line, EditedLine::Line("x".into()));
    }

    /// The menu's pick is what Enter accepts, and the arrows move it.
    ///
    /// Typing `/mo` used to show `/model` and then submit `/mo` — a
    /// name no command answers to, answered with three unrelated
    /// suggestions. The menu was on screen, so its pick is the
    /// operator's answer; this pins that the first row is picked by
    /// default, that Down moves the pick, and that Enter takes it.
    #[test]
    fn the_menu_pick_is_moved_by_the_arrows_and_taken_by_enter() {
        // Down once: the second candidate (`/models`) is picked, and
        // Enter submits it.
        let mut editor = Editor::new(History::load(None));
        let line = editor
            .read_line(
                &mut Cursor::new(b"/mo\x1b[B\r"),
                &mut Vec::new(),
                &editor_ctx(),
                None,
            )
            .expect("edited line reads");
        assert_eq!(line, EditedLine::Line("/models".into()));

        // The pick wraps: Up from the first row is the last one.
        let mut editor = Editor::new(History::load(None));
        let line = editor
            .read_line(
                &mut Cursor::new(b"/mo\x1b[A\r"),
                &mut Vec::new(),
                &editor_ctx(),
                None,
            )
            .expect("edited line reads");
        assert_eq!(line, EditedLine::Line("/models".into()));

        // The pick is marked on screen, so the operator can see what
        // Enter would take.
        let mut editor = Editor::new(History::load(None));
        let mut diagnostics = Vec::new();
        let _ = editor
            .read_line(
                &mut Cursor::new(b"/mo\x1b[B\r"),
                &mut diagnostics,
                &editor_ctx(),
                None,
            )
            .expect("edited line reads");
        let shown = String::from_utf8(diagnostics).unwrap();
        assert!(
            shown.contains("▸ /models"),
            "the pick is drawn on the row Enter would take: {shown:?}"
        );
    }

    /// A line that is not a bare name keeps what was typed.
    ///
    /// The pick completes a *name*, not a sentence: once the operator
    /// has arguments or a path, Enter submits the line rather than
    /// rewriting it into the first menu row.
    #[test]
    fn enter_submits_a_line_with_arguments_unchanged() {
        let mut editor = Editor::new(History::load(None));
        let line = editor
            .read_line(
                &mut Cursor::new(b"/model gpt\r"),
                &mut Vec::new(),
                &editor_ctx(),
                None,
            )
            .expect("edited line reads");
        assert_eq!(line, EditedLine::Line("/model gpt".into()));
    }

    #[test]
    fn editor_tab_extends_to_shared_prefix_and_cr_submits() {
        let mut editor = Editor::new(History::load(None));
        let mut diagnostics = Vec::new();
        let line = editor
            .read_line(
                &mut Cursor::new(b"/mod\t\r"),
                &mut diagnostics,
                &editor_ctx(),
                None,
            )
            .expect("edited line reads");
        assert_eq!(line, EditedLine::Line("/model".into()));
        let shown = String::from_utf8(diagnostics).unwrap();
        assert!(
            shown.contains("wisp> /model"),
            "redraw shows completion: {shown:?}"
        );
    }

    #[test]
    fn editor_tab_single_candidate_replaces_token_and_adds_space() {
        let mut editor = Editor::new(History::load(None));
        let line = editor
            .read_line(
                &mut Cursor::new(b"/qui\t\r"),
                &mut Vec::new(),
                &editor_ctx(),
                None,
            )
            .expect("edited line reads");
        assert_eq!(line, EditedLine::Line("/quit ".into()));
    }

    #[test]
    fn editor_up_arrow_recalls_and_down_restores_draft() {
        let mut history = History::load(None);
        history.push("earlier prompt");
        history.push("latest prompt");
        let mut editor = Editor::new(history);
        // Up (latest), up (earlier), down (latest), Enter submits latest.
        let line = editor
            .read_line(
                &mut Cursor::new(b"\x1b[A\x1b[A\x1b[B\r"),
                &mut Vec::new(),
                &editor_ctx(),
                None,
            )
            .expect("edited line reads");
        assert_eq!(line, EditedLine::Line("latest prompt".into()));

        // Down past the newest entry restores the typed draft.
        let mut history = History::load(None);
        history.push("old");
        let mut editor = Editor::new(history);
        let line = editor
            .read_line(
                &mut Cursor::new(b"draft\x1b[A\x1b[B\r"),
                &mut Vec::new(),
                &editor_ctx(),
                None,
            )
            .expect("edited line reads");
        assert_eq!(line, EditedLine::Line("draft".into()));
    }

    /// An unbound escape sequence types nothing into the line.
    ///
    /// `escape` handled `A B C D H F` and a bare `3`; every other
    /// second byte fell into a catch-all that consumed one byte and
    /// returned, so the REST of the sequence was read as typing.
    /// `ESC [ 1 ~` — the xterm spelling of Home, which many terminals
    /// send instead of `ESC [ H` — inserted a literal `~` into the
    /// prompt, and Ctrl-Right (`ESC [ 1 ; 5 C`) inserted `;5C`. Both
    /// are keys the operator pressed, so both must do nothing rather
    /// than write characters nobody typed.
    #[test]
    fn an_unbound_escape_sequence_types_nothing() {
        // Home (numbered form) moves the caret; the X lands in front.
        let mut editor = Editor::new(History::load(None));
        let line = editor
            .read_line(
                &mut Cursor::new(b"abc\x1b[1~X\r"),
                &mut Vec::new(),
                &editor_ctx(),
                None,
            )
            .expect("edited line reads");
        assert_eq!(
            line,
            EditedLine::Line("Xabc".into()),
            "ESC [ 1 ~ is Home: no `~` inserted, caret moved to the start"
        );

        // Every key with no binding must leave the buffer alone: a
        // leaked `~`, `;5C` or `2` would show up here.
        for sequence in [
            &b"abc\x1b[2~X\r"[..],   // Insert
            &b"abc\x1b[5~X\r"[..],   // PgUp
            &b"abc\x1b[6~X\r"[..],   // PgDn
            &b"abc\x1b[1;5CX\r"[..], // Ctrl-Right
            &b"abc\x1b[3~X\r"[..],   // Delete at the end: no-op
        ] {
            let mut editor = Editor::new(History::load(None));
            let line = editor
                .read_line(
                    &mut Cursor::new(sequence),
                    &mut Vec::new(),
                    &editor_ctx(),
                    None,
                )
                .expect("edited line reads");
            assert_eq!(
                line,
                EditedLine::Line("abcX".into()),
                "nothing from {:?} may reach the line",
                String::from_utf8_lossy(sequence)
            );
        }
    }

    #[test]
    fn editor_ctrl_c_cancels_and_ctrl_d_on_empty_is_eof() {
        let mut editor = Editor::new(History::load(None));
        let mut diagnostics = Vec::new();
        let line = editor
            .read_line(
                &mut Cursor::new(b"typed\x03"),
                &mut diagnostics,
                &editor_ctx(),
                None,
            )
            .expect("cancel reads");
        assert_eq!(line, EditedLine::Cancelled);
        assert!(editor.buffer.is_empty(), "cancel clears the line");
        let output = String::from_utf8(diagnostics).expect("terminal output is UTF-8");
        assert!(
            output.contains("typed") && output.ends_with("\r\u{1b}[2K^C\r\n"),
            "cancellation erases the visible draft before showing ^C: {output:?}"
        );

        let mut editor = Editor::new(History::load(None));
        let line = editor
            .read_line(
                &mut Cursor::new(b"\x04"),
                &mut Vec::new(),
                &editor_ctx(),
                None,
            )
            .expect("eof reads");
        assert_eq!(line, EditedLine::Eof);
    }

    #[test]
    fn editor_backspace_and_cursor_keys_edit_in_place() {
        let mut editor = Editor::new(History::load(None));
        // Type "helo", left, backspace removes "l", type "lp", Enter.
        let line = editor
            .read_line(
                &mut Cursor::new(b"helo\x1b[D\x7flp\r"),
                &mut Vec::new(),
                &editor_ctx(),
                None,
            )
            .expect("edited line reads");
        assert_eq!(line, EditedLine::Line("helpo".into()));
    }

    #[test]
    fn results_cannot_emit_terminal_controls() {
        assert_eq!(
            printable("\x1b[2Jhello\u{009b}world\x07\n\t!"),
            "[2Jhelloworld\n\t!"
        );
    }

    /// Ctrl-G hands the draft to `$VISUAL` and reads the rewrite
    /// back: the script sees the typed text in the file and the
    /// line submits what the script wrote.
    #[test]
    fn ctrl_g_returns_the_editor_rewrite_to_the_draft() {
        let (dir, script) = script_editor(
            "#!/bin/sh\n[ \"$(cat \"$1\")\" = 'hello' ] || exit 9\nprintf 'rewritten\\n' > \"$1\"\n",
        );
        let path = script.to_string_lossy().into_owned();
        let (line, _) = drive_external_edit(b"hello", Some(&path), None);
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(line, EditedLine::Line("rewritten".into()));
    }

    /// A failing editor leaves the draft untouched: exit 3 keeps
    /// every typed character, and the notice says what happened.
    #[test]
    fn ctrl_g_leaves_the_draft_when_the_editor_fails() {
        let (dir, script) = script_editor("#!/bin/sh\nexit 3\n");
        let path = script.to_string_lossy().into_owned();
        let (line, diagnostics) = drive_external_edit(b"hello", Some(&path), None);
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(line, EditedLine::Line("hello".into()));
        let text = String::from_utf8_lossy(&diagnostics);
        assert!(
            text.contains("exit 3") || text.contains("failed"),
            "the failure is reported, not silent: {text:?}"
        );
    }

    /// No editor configured, no handover: the draft stands and
    /// the notice names the missing `$VISUAL`/`$EDITOR`.
    #[test]
    fn ctrl_g_without_an_editor_keeps_the_draft() {
        let (line, diagnostics) = drive_external_edit(b"hello", None, None);
        assert_eq!(line, EditedLine::Line("hello".into()));
        let text = String::from_utf8_lossy(&diagnostics);
        assert!(
            text.contains("VISUAL") && text.contains("EDITOR"),
            "the notice names the fix: {text:?}"
        );
    }

    /// The G1 proof, step by step: word motion crosses a word,
    /// kills feed the ring (consecutive ones accumulate), yank
    /// brings the newest back, yank-pop brings back the one before
    /// that, and undo restores what each step took. The draft is
    /// asserted after every step.
    #[test]
    fn composer_kill_ring_yank_and_undo_drive() {
        let mut editor = Editor::new(History::load(None));
        for ch in "alpha beta".chars() {
            editor.insert(ch);
        }
        assert_eq!(editor.text(), "alpha beta");
        editor.move_word_back();
        assert_eq!(editor.cursor, 6, "motion crosses the word");
        editor.move_word_forward();
        assert_eq!(editor.cursor, 10, "and back");
        editor.kill_word_back();
        assert_eq!(editor.text(), "alpha ", "the kill takes the word");
        assert_eq!(editor.kill_ring, vec!["beta".to_string()]);
        editor.yank();
        assert_eq!(editor.text(), "alpha beta", "yank brings it back");
        assert_eq!(editor.cursor, 10);

        // A typed word between kills splits the ring: two entries,
        // newest last. Yank takes the newest; yank-pop cycles back
        // to the one before that.
        for ch in " gamma".chars() {
            editor.insert(ch);
        }
        assert_eq!(editor.text(), "alpha beta gamma");
        editor.kill_word_back();
        assert_eq!(editor.text(), "alpha beta ");
        assert_eq!(
            editor.kill_ring,
            vec!["beta".to_string(), "gamma".to_string()]
        );
        editor.yank();
        assert_eq!(editor.text(), "alpha beta gamma");
        editor.yank_pop();
        assert_eq!(
            editor.text(),
            "alpha beta beta",
            "yank-pop brings back the one before that"
        );
        editor.undo();
        assert_eq!(
            editor.text(),
            "alpha beta gamma",
            "undo restores before yank-pop"
        );
        editor.undo();
        assert_eq!(
            editor.text(),
            "alpha beta ",
            "undo restores before the yank"
        );

        // Two consecutive backward kills accumulate into one
        // entry, newest text last: the entry reads whole.
        let mut editor = Editor::new(History::load(None));
        for ch in "ab cd".chars() {
            editor.insert(ch);
        }
        editor.kill_word_back();
        editor.kill_word_back();
        assert_eq!(editor.text(), "");
        assert_eq!(
            editor.kill_ring,
            vec!["ab cd".to_string()],
            "consecutive kills accumulate"
        );
        editor.yank();
        assert_eq!(editor.text(), "ab cd");
    }

    /// The chords dispatch through the key loop: Ctrl-W kills,
    /// Ctrl-Y yanks, Alt-Y pops, Ctrl-- undoes.
    #[test]
    fn composer_chords_dispatch_kill_yank_and_undo() {
        let mut editor = Editor::new(History::load(None));
        let line = editor
            .read_line(
                &mut Cursor::new(b"alpha beta\x17\x19\r"),
                &mut Vec::new(),
                &editor_ctx(),
                None,
            )
            .expect("edited line reads");
        assert_eq!(line, EditedLine::Line("alpha beta".into()));

        let mut editor = Editor::new(History::load(None));
        let line = editor
            .read_line(
                &mut Cursor::new(b"alpha beta\x17\x1f\r"),
                &mut Vec::new(),
                &editor_ctx(),
                None,
            )
            .expect("edited line reads");
        assert_eq!(
            line,
            EditedLine::Line("alpha beta".into()),
            "undo restores the killed word"
        );

        // Two kills with a typed word between, then yank and
        // yank-pop: the pop cycles back to the first kill.
        let mut editor = Editor::new(History::load(None));
        let line = editor
            .read_line(
                &mut Cursor::new(b"one two\x17X\x17\x19\x1by\r"),
                &mut Vec::new(),
                &editor_ctx(),
                None,
            )
            .expect("edited line reads");
        assert_eq!(line, EditedLine::Line("one two".into()));
    }

    /// A rebound chord fires under its new key and sleeps under
    /// its old one; a disabled chord sleeps everywhere it used to
    /// fire. Yank moves to Ctrl-N here and kill-to-end unbinds: the
    /// kill still rings (Ctrl-W is untouched), so the yank-back
    /// proves which key woke it.
    #[test]
    fn rebound_chord_fires_and_disabled_chord_sleeps() {
        let path = std::env::temp_dir().join(format!(
            "wisp-rebind-{}-{}.json",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::write(&path, r#"{"line.yank": "ctrl+n", "line.kill-to-end": []}"#)
            .expect("write keybindings");
        let bindings = Keybindings::load(&path).expect("keybindings load");

        // The rebound key yanks the kill back.
        let mut editor = Editor::new(History::load(None));
        editor.set_bindings(bindings.clone());
        let line = editor
            .read_line(
                &mut Cursor::new(b"alpha beta\x17\x0e\r"),
                &mut Vec::new(),
                &editor_ctx(),
                None,
            )
            .expect("edited line reads");
        assert_eq!(line, EditedLine::Line("alpha beta".into()));

        // The old key sleeps: the kill stays killed.
        let mut editor = Editor::new(History::load(None));
        editor.set_bindings(bindings.clone());
        let line = editor
            .read_line(
                &mut Cursor::new(b"alpha beta\x17\x19\r"),
                &mut Vec::new(),
                &editor_ctx(),
                None,
            )
            .expect("edited line reads");
        assert_eq!(line, EditedLine::Line("alpha ".into()));

        // The disabled chord fires nowhere: no kill, no ring.
        let mut editor = Editor::new(History::load(None));
        editor.set_bindings(bindings);
        let line = editor
            .read_line(
                &mut Cursor::new(b"alpha beta\x0b\r"),
                &mut Vec::new(),
                &editor_ctx(),
                None,
            )
            .expect("edited line reads");
        assert_eq!(line, EditedLine::Line("alpha beta".into()));

        let _ = std::fs::remove_file(&path);
    }

    /// Ctrl-J and Alt-Enter insert newlines; Enter still submits
    /// the whole draft, newlines and all.
    #[test]
    fn composer_newline_chords_go_multiline_and_enter_submits_whole() {
        let mut editor = Editor::new(History::load(None));
        let mut diagnostics = Vec::new();
        let line = editor
            .read_line(
                &mut Cursor::new(b"ab\x0aCD\r"),
                &mut diagnostics,
                &editor_ctx(),
                None,
            )
            .expect("edited line reads");
        assert_eq!(line, EditedLine::Line("ab\nCD".into()));
        let paint = String::from_utf8(diagnostics).expect("terminal output is UTF-8");
        assert!(
            paint.contains("\r\n\x1b[KCD"),
            "the second row paints on its own cleared row: {paint:?}"
        );

        let mut editor = Editor::new(History::load(None));
        let line = editor
            .read_line(
                &mut Cursor::new(b"ab\x1b\rCD\r"),
                &mut Vec::new(),
                &editor_ctx(),
                None,
            )
            .expect("edited line reads");
        assert_eq!(line, EditedLine::Line("ab\nCD".into()));
    }

    /// Arrows move by row inside a multiline draft (holding the
    /// column where the row allows) and recall history only when
    /// the draft is one row.
    #[test]
    fn composer_arrows_move_rows_in_multiline() {
        let mut editor = Editor::new(History::load(None));
        let line = editor
            .read_line(
                &mut Cursor::new(b"ab\x0aCD\x1b[AX\x1b[BY\r"),
                &mut Vec::new(),
                &editor_ctx(),
                None,
            )
            .expect("edited line reads");
        assert_eq!(line, EditedLine::Line("abX\nCDY".into()));
    }

    /// Home, End, Ctrl-A, Ctrl-E, and Ctrl-K are row-wise: on one
    /// row they read exactly as before, and on a later row they
    /// stay on it. Ctrl-K at a row end eats the newline.
    #[test]
    fn composer_row_motion_and_kill_stay_on_the_row() {
        let mut editor = Editor::new(History::load(None));
        let line = editor
            .read_line(
                &mut Cursor::new(b"ab\x0aCD\x1b[HX\x0b\r"),
                &mut Vec::new(),
                &editor_ctx(),
                None,
            )
            .expect("edited line reads");
        assert_eq!(
            line,
            EditedLine::Line("ab\nX".into()),
            "Home lands on the row, Ctrl-K kills to its end"
        );

        let mut editor = Editor::new(History::load(None));
        let line = editor
            .read_line(
                &mut Cursor::new(b"ab\x0aCD\x01X\r"),
                &mut Vec::new(),
                &editor_ctx(),
                None,
            )
            .expect("edited line reads");
        assert_eq!(
            line,
            EditedLine::Line("ab\nXCD".into()),
            "Ctrl-A lands on the row, not the buffer"
        );
    }

    /// Bracketed paste inserts the whole paste — newlines included —
    /// as one undo unit, and the markers never leak into the draft.
    #[test]
    fn composer_bracketed_paste_inserts_whole() {
        let mut editor = Editor::new(History::load(None));
        let line = editor
            .read_line(
                &mut Cursor::new(b"\x1b[200~pasted\ntext\x1b[201~\r"),
                &mut Vec::new(),
                &editor_ctx(),
                None,
            )
            .expect("edited line reads");
        assert_eq!(line, EditedLine::Line("pasted\ntext".into()));

        let mut editor = Editor::new(History::load(None));
        let line = editor
            .read_line(
                &mut Cursor::new(b"ab\x1b[200~XY\x1b[201~\x1f\r"),
                &mut Vec::new(),
                &editor_ctx(),
                None,
            )
            .expect("edited line reads");
        assert_eq!(
            line,
            EditedLine::Line("ab".into()),
            "one undo takes the whole paste back"
        );
    }

    /// Secrets refuse newlines: a key never holds one, and a
    /// swallowed Ctrl-J must not submit the half-pasted key.
    #[test]
    fn composer_secrets_refuse_newlines() {
        let mut editor = Editor::new(History::load(None));
        let key = editor
            .read_secret(
                &mut Cursor::new(b"part\x0arest\r"),
                &mut Vec::new(),
                "minimax",
            )
            .expect("secret reads");
        assert_eq!(key.as_deref(), Some("partrest"));
    }

    #[test]
    fn question_prompts_take_text_and_closed_stdin_waits_on_the_answer_file() {
        use crate::session::{PromptAnswer, PromptKind};
        let root = testsupport::scratch::scratch("wisp-plain-question");
        let mut diagnostics = Vec::new();
        let answer = answer_prompt(
            &mut Cursor::new(b"\n  typed answer  \n"),
            &mut diagnostics,
            "q-1",
            PromptKind::Question,
            "Which branch?",
            &root,
            "s-1",
        )
        .expect("a question takes text");
        assert_eq!(answer, PromptAnswer::Answer("typed answer".to_string()));
        let printed = String::from_utf8(diagnostics).expect("diagnostics utf8");
        assert!(printed.contains("Which branch?"), "{printed:?}");

        {
            let _serial = UI_WAIT_SERIAL
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let previous = std::env::var("WISP_UI_ANSWER_WAIT_SECS").ok();
            std::env::remove_var("WISP_UI_ANSWER_WAIT_SECS");
            let error = answer_prompt(
                &mut Cursor::new(b""),
                &mut Vec::new(),
                "q-1",
                PromptKind::Question,
                "Which branch?",
                &root,
                "s-1",
            )
            .expect_err("EOF without a wait refuses");
            assert!(
                error.contains("input ended while an answer was required"),
                "{error}"
            );
            match previous {
                Some(value) => std::env::set_var("WISP_UI_ANSWER_WAIT_SECS", value),
                None => std::env::remove_var("WISP_UI_ANSWER_WAIT_SECS"),
            }
        }

        let _wait = ScopedUiWait::set("10");
        let answers = root.join(corelib::inbox::UI_ANSWER_FILE);
        corelib::inbox::append_ui_answer(
            &answers,
            &corelib::inbox::InboxMessage {
                token: "q-2".to_string(),
                session: "s-1".to_string(),
                text: "green".to_string(),
            },
        )
        .expect("the answer appends");
        let answer = answer_prompt(
            &mut Cursor::new(b""),
            &mut Vec::new(),
            "q-2",
            PromptKind::Question,
            "Which colour?",
            &root,
            "s-1",
        )
        .expect("the supervisor answered the question");
        assert_eq!(answer, PromptAnswer::Answer("green".to_string()));
    }
}
