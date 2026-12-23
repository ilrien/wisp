//! Named editor actions and the keybindings file (C4/G2, F3).
//!
//! Pi's stead, cut to the surfaces Wisp ships: named actions, a
//! `keybindings.json` beside the config file, `[]` disables,
//! `/reload` re-reads, conflicts refuse loudly, and `/hotkeys`
//! prints the resolved maps. Two namespaces share the one file:
//! 23 `line.*` actions for the line editor and 27 `tui.*` actions
//! for the fullscreen surface, with the structural keys (submit,
//! cancel, EOF, escape) fixed and unbindable.
//!
//! File shape (an object; unknown actions and bad keys refuse with
//! the name quoted):
//!
//! ```json
//! {
//!   "line.yank": "ctrl+p",
//!   "line.undo": [],
//!   "line.kill-draft": ["ctrl+u", "alt+k"],
//!   "tui.command-palette": "ctrl+g",
//!   "tui.transcript-search": []
//! }
//! ```
//!
//! A value is one key, a list of keys, or `[]`/`""` to unbind. Each
//! entry *replaces* the action's default keys. Conflicts refuse per
//! surface: two actions on one surface claiming one key refuse the
//! whole file, because silently picking a winner would be a binding
//! the operator cannot predict — while the same key on both
//! surfaces is fine, because one process runs one surface and the
//! two never read the keyboard together.

use std::path::{Path, PathBuf};

/// A key either surface can name: what the terminal delivered,
/// canonicalized so every spelling of one key resolves once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Key {
    /// A raw control byte (`ctrl+a` is 0x01, tab is 0x09). Submit
    /// (0x0d), cancel (0x03), and EOF (0x04) parse but never bind:
    /// they are structural, and a file claiming one is refused.
    Ctrl(u8),
    /// Control with shift (`ctrl+shift+f`): distinct from the bare
    /// control byte, because the shifted spelling fires a search
    /// the bare one must not.
    CtrlShift(u8),
    /// `ESC` plus a byte: `alt+b` is `b`, `alt+enter` is 0x0d.
    /// `alt+backspace` canonicalizes both spellings (0x08, 0x7f) to
    /// 0x7f, the way the bare key does.
    Alt(u8),
    /// Backspace, either spelling the terminal sends (0x08, 0x7f).
    Backspace,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    Delete,
    CtrlLeft,
    CtrlRight,
    AltLeft,
    AltRight,
    AltUp,
    AltDown,
    PageUp,
    PageDown,
    /// Bare escape: parses but never binds. It cancels and closes
    /// modals, so it is structural like submit and the exits.
    Esc,
    /// Shift with enter: the composer's newline, distinct from the
    /// submit the bare key is.
    ShiftEnter,
}

impl Key {
    /// Parses one file token: `ctrl+g`, `alt+enter`, `up`, and the
    /// like, case-insensitive. Anything else is refused with the
    /// token quoted.
    pub fn parse(token: &str) -> Result<Self, String> {
        let word = token.trim().to_ascii_lowercase();
        match word.as_str() {
            "up" => return Ok(Key::Up),
            "down" => return Ok(Key::Down),
            "left" => return Ok(Key::Left),
            "right" => return Ok(Key::Right),
            "home" => return Ok(Key::Home),
            "end" => return Ok(Key::End),
            "delete" => return Ok(Key::Delete),
            "backspace" => return Ok(Key::Backspace),
            "tab" => return Ok(Key::Ctrl(0x09)),
            "enter" => return Ok(Key::Ctrl(0x0d)),
            "esc" | "escape" => return Ok(Key::Esc),
            "pageup" | "page-up" => return Ok(Key::PageUp),
            "pagedown" | "page-down" => return Ok(Key::PageDown),
            "shift+enter" => return Ok(Key::ShiftEnter),
            "ctrl+left" => return Ok(Key::CtrlLeft),
            "ctrl+right" => return Ok(Key::CtrlRight),
            "alt+left" => return Ok(Key::AltLeft),
            "alt+right" => return Ok(Key::AltRight),
            "alt+up" => return Ok(Key::AltUp),
            "alt+down" => return Ok(Key::AltDown),
            "alt+enter" => return Ok(Key::Alt(b'\r')),
            "alt+backspace" => return Ok(Key::Alt(0x7f)),
            _ => {}
        }
        if let Some(rest) = word.strip_prefix("ctrl+shift+") {
            let mut chars = rest.chars();
            let (Some(first), None) = (chars.next(), chars.next()) else {
                return Err(format!("bad key {token:?}: ctrl+shift takes one character"));
            };
            if first.is_ascii_lowercase() {
                return Ok(Key::CtrlShift(first as u8 - b'a' + 1));
            }
            return Err(format!("bad key {token:?}: no ctrl+shift+{first} arrives"));
        }
        if let Some(rest) = word.strip_prefix("ctrl+") {
            let mut chars = rest.chars();
            let (Some(first), None) = (chars.next(), chars.next()) else {
                return Err(format!("bad key {token:?}: ctrl takes one character"));
            };
            if first.is_ascii_lowercase() {
                return Ok(Key::Ctrl(first as u8 - b'a' + 1));
            }
            // 0x1f is what the terminal sends for Ctrl-/ and
            // Ctrl-_, and the docs spell it Ctrl--: all three name
            // the one byte.
            if matches!(first, '/' | '-' | '_') {
                return Ok(Key::Ctrl(0x1f));
            }
            return Err(format!("bad key {token:?}: no ctrl+{first} arrives"));
        }
        if let Some(rest) = word.strip_prefix("alt+") {
            let mut chars = rest.chars();
            let (Some(first), None) = (chars.next(), chars.next()) else {
                return Err(format!("bad key {token:?}: alt takes one character"));
            };
            if first.is_ascii_alphanumeric() {
                return Ok(Key::Alt(first as u8));
            }
            return Err(format!("bad key {token:?}: no alt+{first} arrives"));
        }
        Err(format!(
            "bad key {token:?}: expected ctrl+x, alt+x, or a named key"
        ))
    }

    /// Whether the key is structural — submit, cancel, EOF, escape
    /// — and can never be bound. A file claiming one is refused,
    /// not honored: no binding may swallow the submit, the exits,
    /// or the cancel.
    pub fn fixed(self) -> bool {
        matches!(
            self,
            Key::Ctrl(0x03) | Key::Ctrl(0x04) | Key::Ctrl(0x0d) | Key::Esc
        )
    }

    /// Canonical display spelling, matching the docs (`Ctrl--` undoes).
    pub fn spell(self) -> String {
        match self {
            Key::Ctrl(0x09) => "Tab".to_string(),
            Key::Ctrl(0x0d) => "Enter".to_string(),
            Key::Ctrl(0x1f) => "Ctrl--".to_string(),
            Key::Ctrl(byte) if (0x01..=0x1a).contains(&byte) => {
                format!("Ctrl-{}", (b'A' + byte - 1) as char)
            }
            Key::Ctrl(byte) => format!("Ctrl-0x{byte:02x}"),
            Key::CtrlShift(byte) if (0x01..=0x1a).contains(&byte) => {
                format!("Ctrl-Shift-{}", (b'A' + byte - 1) as char)
            }
            Key::CtrlShift(byte) => format!("Ctrl-Shift-0x{byte:02x}"),
            Key::Alt(b'\r') => "Alt-Enter".to_string(),
            Key::Alt(0x08) | Key::Alt(0x7f) => "Alt-Backspace".to_string(),
            Key::Alt(byte) if byte.is_ascii_alphabetic() => {
                format!("Alt-{}", byte.to_ascii_uppercase() as char)
            }
            Key::Alt(byte) => format!("Alt-{}", byte as char),
            Key::Backspace => "Backspace".to_string(),
            Key::Up => "Up".to_string(),
            Key::Down => "Down".to_string(),
            Key::Left => "Left".to_string(),
            Key::Right => "Right".to_string(),
            Key::Home => "Home".to_string(),
            Key::End => "End".to_string(),
            Key::Delete => "Delete".to_string(),
            Key::CtrlLeft => "Ctrl-Left".to_string(),
            Key::CtrlRight => "Ctrl-Right".to_string(),
            Key::AltLeft => "Alt-Left".to_string(),
            Key::AltRight => "Alt-Right".to_string(),
            Key::AltUp => "Alt-Up".to_string(),
            Key::AltDown => "Alt-Down".to_string(),
            Key::PageUp => "PageUp".to_string(),
            Key::PageDown => "PageDown".to_string(),
            Key::Esc => "Esc".to_string(),
            Key::ShiftEnter => "Shift-Enter".to_string(),
        }
    }
}

/// One named thing the line editor does on a chord.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
    Newline,
    Help,
    Thinking,
    Picker,
    Complete,
    DeleteBack,
    DeleteForward,
    BeginningOfRow,
    EndOfRow,
    KillToEnd,
    KillDraft,
    KillWordBack,
    KillWordForward,
    ExternalEdit,
    Yank,
    YankPop,
    Undo,
    WordBack,
    WordForward,
    CursorUp,
    CursorDown,
    CursorLeft,
    CursorRight,
}

impl Action {
    /// Every action, in `/hotkeys` order.
    pub const ALL: [Action; 23] = [
        Action::Newline,
        Action::Help,
        Action::Thinking,
        Action::Picker,
        Action::Complete,
        Action::DeleteBack,
        Action::DeleteForward,
        Action::BeginningOfRow,
        Action::EndOfRow,
        Action::KillToEnd,
        Action::KillDraft,
        Action::KillWordBack,
        Action::KillWordForward,
        Action::ExternalEdit,
        Action::Yank,
        Action::YankPop,
        Action::Undo,
        Action::WordBack,
        Action::WordForward,
        Action::CursorUp,
        Action::CursorDown,
        Action::CursorLeft,
        Action::CursorRight,
    ];

    /// The file name: `line.yank`.
    pub fn name(self) -> &'static str {
        match self {
            Action::Newline => "line.newline",
            Action::Help => "line.help",
            Action::Thinking => "line.thinking",
            Action::Picker => "line.picker",
            Action::Complete => "line.complete",
            Action::DeleteBack => "line.delete-back",
            Action::DeleteForward => "line.delete-forward",
            Action::BeginningOfRow => "line.beginning-of-row",
            Action::EndOfRow => "line.end-of-row",
            Action::KillToEnd => "line.kill-to-end",
            Action::KillDraft => "line.kill-draft",
            Action::KillWordBack => "line.kill-word-back",
            Action::KillWordForward => "line.kill-word-forward",
            Action::ExternalEdit => "line.external-edit",
            Action::Yank => "line.yank",
            Action::YankPop => "line.yank-pop",
            Action::Undo => "line.undo",
            Action::WordBack => "line.word-back",
            Action::WordForward => "line.word-forward",
            Action::CursorUp => "line.cursor-up",
            Action::CursorDown => "line.cursor-down",
            Action::CursorLeft => "line.cursor-left",
            Action::CursorRight => "line.cursor-right",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .find(|action| action.name() == name)
            .copied()
    }

    /// One line for `/hotkeys`: what the chord does, in words.
    /// Never names the retired surface — the map test pins that.
    pub fn describe(self) -> &'static str {
        match self {
            Action::Newline => "newline; the draft goes multiline and Enter submits it whole",
            Action::Help => "summon /hotkeys over the draft; the draft survives",
            Action::Thinking => "summon /thinking over the draft; the draft survives",
            Action::Picker => "summon /model over the draft; the draft survives",
            Action::Complete => "complete the slash command or argument being typed",
            Action::DeleteBack => "delete the character before the caret",
            Action::DeleteForward => "delete the character under the caret",
            Action::BeginningOfRow => "jump to the start of the row",
            Action::EndOfRow => "jump to the end of the row",
            Action::KillToEnd => "kill to the end of the row",
            Action::KillDraft => "kill the whole draft",
            Action::KillWordBack => "kill the word before the caret",
            Action::KillWordForward => "kill the word after the caret",
            Action::ExternalEdit => "edit the draft in $VISUAL/$EDITOR and read it back",
            Action::Yank => "yank the last kill",
            Action::YankPop => "cycle the ring after a yank",
            Action::Undo => "undo the last edit",
            Action::WordBack => "move by word",
            Action::WordForward => "move by word",
            Action::CursorUp => "move the menu pick, the caret row, or recall earlier prompts",
            Action::CursorDown => "move the menu pick, the caret row, or step prompt history",
            Action::CursorLeft => "move the caret one character back",
            Action::CursorRight => "move the caret one character forward",
        }
    }

    /// The shipped keys: exactly what the editor dispatched before
    /// bindings existed, so defaults change no behavior.
    fn default_keys(self) -> Vec<Key> {
        match self {
            Action::Newline => vec![Key::Ctrl(0x0a), Key::Alt(b'\r')],
            Action::Help => vec![Key::Ctrl(0x0f)],
            Action::Thinking => vec![Key::Ctrl(0x14)],
            Action::Picker => vec![Key::Ctrl(0x10)],
            Action::Complete => vec![Key::Ctrl(0x09)],
            Action::DeleteBack => vec![Key::Backspace],
            Action::DeleteForward => vec![Key::Delete],
            Action::BeginningOfRow => vec![Key::Ctrl(0x01), Key::Home],
            Action::EndOfRow => vec![Key::Ctrl(0x05), Key::End],
            Action::KillToEnd => vec![Key::Ctrl(0x0b)],
            Action::KillDraft => vec![Key::Ctrl(0x15)],
            Action::KillWordBack => vec![Key::Ctrl(0x17), Key::Alt(0x7f)],
            Action::KillWordForward => vec![Key::Alt(b'd')],
            Action::ExternalEdit => vec![Key::Ctrl(0x07)],
            Action::Yank => vec![Key::Ctrl(0x19)],
            Action::YankPop => vec![Key::Alt(b'y')],
            Action::Undo => vec![Key::Ctrl(0x1f)],
            Action::WordBack => vec![Key::Alt(b'b'), Key::CtrlLeft, Key::AltLeft],
            Action::WordForward => vec![Key::Alt(b'f'), Key::CtrlRight, Key::AltRight],
            Action::CursorUp => vec![Key::Up],
            Action::CursorDown => vec![Key::Down],
            Action::CursorLeft => vec![Key::Left],
            Action::CursorRight => vec![Key::Right],
        }
    }
}

/// One named thing the fullscreen surface does on a chord.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TuiAction {
    Help,
    ModelPicker,
    ResultsToggle,
    CommandPalette,
    TranscriptSearch,
    ScrollTop,
    ScrollBottom,
    ScrollPageUp,
    ScrollPageDown,
    RecallQueue,
    Newline,
    Complete,
    HistoryPrev,
    HistoryNext,
    CaretLeft,
    CaretRight,
    WordLeft,
    WordRight,
    KillWordBack,
    KillWordForward,
    KillToEnd,
    KillDraft,
    Yank,
    YankPop,
    Undo,
    DeleteBack,
    AttachImage,
    PasteImage,
    ExternalEdit,
}

impl TuiAction {
    /// Every action, in `/hotkeys` order.
    pub const ALL: [TuiAction; 29] = [
        TuiAction::Help,
        TuiAction::ModelPicker,
        TuiAction::ResultsToggle,
        TuiAction::CommandPalette,
        TuiAction::TranscriptSearch,
        TuiAction::ScrollTop,
        TuiAction::ScrollBottom,
        TuiAction::ScrollPageUp,
        TuiAction::ScrollPageDown,
        TuiAction::RecallQueue,
        TuiAction::Newline,
        TuiAction::Complete,
        TuiAction::HistoryPrev,
        TuiAction::HistoryNext,
        TuiAction::CaretLeft,
        TuiAction::CaretRight,
        TuiAction::WordLeft,
        TuiAction::WordRight,
        TuiAction::KillWordBack,
        TuiAction::KillWordForward,
        TuiAction::KillToEnd,
        TuiAction::KillDraft,
        TuiAction::Yank,
        TuiAction::YankPop,
        TuiAction::Undo,
        TuiAction::DeleteBack,
        TuiAction::AttachImage,
        TuiAction::PasteImage,
        TuiAction::ExternalEdit,
    ];

    /// The file name: `tui.yank`.
    pub fn name(self) -> &'static str {
        match self {
            TuiAction::Help => "tui.help",
            TuiAction::ModelPicker => "tui.model-picker",
            TuiAction::ResultsToggle => "tui.results-toggle",
            TuiAction::CommandPalette => "tui.command-palette",
            TuiAction::TranscriptSearch => "tui.transcript-search",
            TuiAction::ScrollTop => "tui.scroll-top",
            TuiAction::ScrollBottom => "tui.scroll-bottom",
            TuiAction::ScrollPageUp => "tui.scroll-page-up",
            TuiAction::ScrollPageDown => "tui.scroll-page-down",
            TuiAction::RecallQueue => "tui.recall-queue",
            TuiAction::Newline => "tui.newline",
            TuiAction::Complete => "tui.complete",
            TuiAction::HistoryPrev => "tui.history-prev",
            TuiAction::HistoryNext => "tui.history-next",
            TuiAction::CaretLeft => "tui.caret-left",
            TuiAction::CaretRight => "tui.caret-right",
            TuiAction::WordLeft => "tui.word-left",
            TuiAction::WordRight => "tui.word-right",
            TuiAction::KillWordBack => "tui.kill-word-back",
            TuiAction::KillWordForward => "tui.kill-word-forward",
            TuiAction::KillToEnd => "tui.kill-to-end",
            TuiAction::KillDraft => "tui.kill-draft",
            TuiAction::Yank => "tui.yank",
            TuiAction::YankPop => "tui.yank-pop",
            TuiAction::Undo => "tui.undo",
            TuiAction::DeleteBack => "tui.delete-back",
            TuiAction::AttachImage => "tui.attach-image",
            TuiAction::PasteImage => "tui.paste-image",
            TuiAction::ExternalEdit => "tui.external-edit",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .find(|action| action.name() == name)
            .copied()
    }

    /// One line for `/hotkeys`: what the chord does, in words.
    pub fn describe(self) -> &'static str {
        match self {
            TuiAction::Help => "open the command reference over the transcript",
            TuiAction::ModelPicker => "open the model list, or providers with no live pair",
            TuiAction::ResultsToggle => "expand or collapse every call result at once",
            TuiAction::CommandPalette => "open the fuzzy command list",
            TuiAction::TranscriptSearch => "search the transcript and step the hits",
            TuiAction::ScrollTop => "scroll the transcript to the top",
            TuiAction::ScrollBottom => "stick the transcript to the newest row",
            TuiAction::ScrollPageUp => "scroll the transcript up a page",
            TuiAction::ScrollPageDown => "scroll the transcript down a page",
            TuiAction::RecallQueue => "hand the queued messages back to the composer",
            TuiAction::Newline => "insert a line break without submitting",
            TuiAction::Complete => "accept the completion the popup picked",
            TuiAction::HistoryPrev => "move the popup pick, or recall the earlier prompt",
            TuiAction::HistoryNext => "move the popup pick, or step toward the newer prompt",
            TuiAction::CaretLeft => "move the caret one character back",
            TuiAction::CaretRight => "move the caret one character forward",
            TuiAction::WordLeft => "move the caret to the previous word's start",
            TuiAction::WordRight => "move the caret to the next word's start",
            TuiAction::KillWordBack => "kill the word before the caret",
            TuiAction::KillWordForward => "kill the word after the caret",
            TuiAction::KillToEnd => "kill to the end of the row",
            TuiAction::KillDraft => "kill the whole draft",
            TuiAction::Yank => "yank the last kill",
            TuiAction::YankPop => "cycle the ring after a yank",
            TuiAction::Undo => "undo the last edit",
            TuiAction::DeleteBack => "delete the character before the caret",
            TuiAction::AttachImage => "insert @ to summon the file picker for an image",
            TuiAction::PasteImage => "attach the clipboard PNG to the current draft",
            TuiAction::ExternalEdit => "edit the draft in $VISUAL or $EDITOR",
        }
    }

    /// The shipped keys: exactly what the driver dispatched before
    /// bindings existed, so defaults change no behavior.
    fn default_keys(self) -> Vec<Key> {
        match self {
            TuiAction::Help => vec![Key::Ctrl(0x0f)],
            TuiAction::ModelPicker => vec![Key::Ctrl(0x0c)],
            TuiAction::ResultsToggle => vec![Key::Ctrl(0x14)],
            TuiAction::CommandPalette => vec![Key::Ctrl(0x10)],
            TuiAction::TranscriptSearch => vec![Key::CtrlShift(0x06)],
            TuiAction::ScrollTop => vec![Key::Ctrl(0x01), Key::Home],
            TuiAction::ScrollBottom => vec![Key::Ctrl(0x05), Key::End],
            TuiAction::ScrollPageUp => vec![Key::PageUp],
            TuiAction::ScrollPageDown => vec![Key::PageDown],
            TuiAction::RecallQueue => vec![Key::AltUp],
            TuiAction::Newline => vec![Key::ShiftEnter, Key::Alt(b'\r')],
            TuiAction::Complete => vec![Key::Ctrl(0x09)],
            TuiAction::HistoryPrev => vec![Key::Up],
            TuiAction::HistoryNext => vec![Key::Down],
            TuiAction::CaretLeft => vec![Key::Left],
            TuiAction::CaretRight => vec![Key::Right],
            TuiAction::WordLeft => vec![Key::Alt(b'b'), Key::CtrlLeft, Key::AltLeft],
            TuiAction::WordRight => vec![Key::Alt(b'f'), Key::CtrlRight, Key::AltRight],
            TuiAction::KillWordBack => vec![Key::Ctrl(0x17), Key::Alt(0x7f)],
            TuiAction::KillWordForward => vec![Key::Alt(b'd')],
            TuiAction::KillToEnd => vec![Key::Ctrl(0x0b)],
            TuiAction::KillDraft => vec![Key::Ctrl(0x15)],
            TuiAction::Yank => vec![Key::Ctrl(0x19)],
            TuiAction::YankPop => vec![Key::Alt(b'y')],
            TuiAction::Undo => vec![Key::Ctrl(0x1f)],
            TuiAction::DeleteBack => vec![Key::Backspace],
            TuiAction::AttachImage => vec![Key::Alt(b'a')],
            TuiAction::PasteImage => vec![Key::Ctrl(0x16)],
            TuiAction::ExternalEdit => vec![Key::Ctrl(0x07)],
        }
    }
}

/// Largest keybindings file read: key prefs, never payloads.
pub const MAX_KEYBINDINGS_BYTES: u64 = 64 * 1024;

/// The resolved map: every action to its keys, every key to at most
/// one action.
#[derive(Debug, Clone)]
pub struct Keybindings {
    table: Vec<(Action, Vec<Key>)>,
    by_key: Vec<(Key, Action)>,
    tui_table: Vec<(TuiAction, Vec<Key>)>,
    #[cfg(any(feature = "tui", test))]
    by_tui_key: Vec<(Key, TuiAction)>,
    /// File entries applied: 0 for pure defaults.
    entries: usize,
}

impl Default for Keybindings {
    fn default() -> Self {
        Self::defaults()
    }
}

impl Keybindings {
    /// The shipped table, conflict-free by construction (pinned by
    /// `defaults_claim_no_key_twice`).
    pub fn defaults() -> Self {
        let table: Vec<(Action, Vec<Key>)> = Action::ALL
            .iter()
            .map(|action| (*action, action.default_keys()))
            .collect();
        let by_key = invert(&table).expect("shipped defaults claim no key twice");
        let tui_table: Vec<(TuiAction, Vec<Key>)> = TuiAction::ALL
            .iter()
            .map(|action| (*action, action.default_keys()))
            .collect();
        let _by_tui_key = invert_tui(&tui_table).expect("shipped tui defaults claim no key twice");
        Keybindings {
            table,
            by_key,
            tui_table,
            #[cfg(any(feature = "tui", test))]
            by_tui_key: _by_tui_key,
            entries: 0,
        }
    }

    /// File entries applied over the defaults: 0 when no file (or an
    /// empty object) shaped this table.
    pub fn entries(&self) -> usize {
        self.entries
    }

    /// Loads `path`, or defaults when it is missing. A malformed file
    /// — bad JSON, an unknown action, a bad key, a fixed key, a
    /// conflict — is refused with the reason; the caller keeps its
    /// previous table.
    pub fn load(path: &Path) -> Result<Self, String> {
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::defaults());
            }
            Err(error) => return Err(format!("read {}: {error}", path.display())),
        };
        if bytes.len() as u64 > MAX_KEYBINDINGS_BYTES {
            return Err(format!(
                "read {}: keybindings past {MAX_KEYBINDINGS_BYTES} bytes",
                path.display()
            ));
        }
        let value = provider::parse_json(&bytes)
            .map_err(|error| format!("parse {}: {error}", path.display()))?;
        let provider::JVal::Obj(pairs) = &value else {
            return Err(format!(
                "parse {}: keybindings is an object of action to keys",
                path.display()
            ));
        };
        let mut table: Vec<(Action, Vec<Key>)> = Action::ALL
            .iter()
            .map(|action| (*action, action.default_keys()))
            .collect();
        let mut tui_table: Vec<(TuiAction, Vec<Key>)> = TuiAction::ALL
            .iter()
            .map(|action| (*action, action.default_keys()))
            .collect();
        for (name, keys) in pairs {
            // One file, two namespaces: a `line.*` name lands in the
            // line table, a `tui.*` name in the fullscreen one, and
            // anything else is refused with the name quoted.
            enum Slot {
                Line(Action),
                Tui(TuiAction),
            }
            let Some(slot) = Action::parse(name)
                .map(Slot::Line)
                .or_else(|| TuiAction::parse(name).map(Slot::Tui))
            else {
                return Err(format!("{}: unknown action {name:?}", path.display()));
            };
            let mut parsed = Vec::new();
            match keys {
                // `""` unbinds, like `[]`: an action with no keys.
                provider::JVal::Str(one) if one.is_empty() => {}
                provider::JVal::Str(one) => parsed.push(key_in(path, name, one)?),
                provider::JVal::Arr(items) => {
                    for item in items {
                        let provider::JVal::Str(one) = item else {
                            return Err(format!(
                                "{}: {name} takes keys as strings",
                                path.display()
                            ));
                        };
                        parsed.push(key_in(path, name, one)?);
                    }
                }
                _ => {
                    return Err(format!(
                        "{}: {name} takes one key, a list of keys, or []",
                        path.display()
                    ));
                }
            }
            for key in &parsed {
                if key.fixed() {
                    return Err(format!(
                        "{}: {name} claims {}, which is fixed and cannot be rebound",
                        path.display(),
                        key.spell()
                    ));
                }
            }
            // Dedup, file order kept: one action naming a key
            // twice binds it once.
            let mut seen = Vec::with_capacity(parsed.len());
            parsed.retain(|key| {
                if seen.contains(key) {
                    return false;
                }
                seen.push(*key);
                true
            });
            match slot {
                Slot::Line(action) => {
                    let row = table
                        .iter_mut()
                        .find(|(candidate, _)| *candidate == action)
                        .expect("every action has a table row");
                    row.1 = parsed;
                }
                Slot::Tui(action) => {
                    let row = tui_table
                        .iter_mut()
                        .find(|(candidate, _)| *candidate == action)
                        .expect("every tui action has a table row");
                    row.1 = parsed;
                }
            }
        }
        // Defaults for new actions yield to existing custom bindings.
        for (action, key) in [
            (TuiAction::ExternalEdit, Key::Ctrl(0x07)),
            (TuiAction::PasteImage, Key::Ctrl(0x16)),
        ] {
            if !pairs.iter().any(|(name, _)| name == action.name())
                && tui_table
                    .iter()
                    .any(|(other, keys)| *other != action && keys.contains(&key))
            {
                let row = tui_table
                    .iter_mut()
                    .find(|(candidate, _)| *candidate == action)
                    .expect("every tui action has a table row");
                row.1.clear();
            }
        }
        let by_key = invert(&table).map_err(|(key, first, second)| {
            format!(
                "{}: {} is claimed by {} and {}",
                path.display(),
                key.spell(),
                first.name(),
                second.name()
            )
        })?;
        // Conflicts refuse per surface: the same key on both
        // surfaces is fine — one process runs one surface — but
        // two fullscreen actions claiming one key refuse like the
        // line pair above.
        let _by_tui_key = invert_tui(&tui_table).map_err(|(key, first, second)| {
            format!(
                "{}: {} is claimed by {} and {}",
                path.display(),
                key.spell(),
                first.name(),
                second.name()
            )
        })?;
        Ok(Keybindings {
            table,
            by_key,
            tui_table,
            #[cfg(any(feature = "tui", test))]
            by_tui_key: _by_tui_key,
            entries: pairs.len(),
        })
    }

    /// The action a key fires, if any. Unbound keys do nothing —
    /// exactly what unrecognized keys did before bindings existed.
    pub fn resolve(&self, key: &Key) -> Option<Action> {
        self.by_key
            .iter()
            .find(|(candidate, _)| candidate == key)
            .map(|(_, action)| *action)
    }

    /// The fullscreen action a key fires, if any. The line table is
    /// never consulted: a `line.*` binding does not fire on this
    /// surface, however the file spells it.
    #[cfg(any(feature = "tui", test))]
    pub fn resolve_tui(&self, key: &Key) -> Option<TuiAction> {
        self.by_tui_key
            .iter()
            .find(|(candidate, _)| candidate == key)
            .map(|(_, action)| *action)
    }

    /// An action's resolved keys, in file order (defaults order when
    /// untouched). Empty means unbound.
    pub fn keys_for(&self, action: Action) -> &[Key] {
        self.table
            .iter()
            .find(|(candidate, _)| *candidate == action)
            .map(|(_, keys)| keys.as_slice())
            .unwrap_or(&[])
    }

    /// A fullscreen action's resolved keys, in file order (defaults
    /// order when untouched). Empty means unbound.
    pub fn keys_for_tui(&self, action: TuiAction) -> &[Key] {
        self.tui_table
            .iter()
            .find(|(candidate, _)| *candidate == action)
            .map(|(_, keys)| keys.as_slice())
            .unwrap_or(&[])
    }
}

fn key_in(path: &Path, action: &str, token: &str) -> Result<Key, String> {
    Key::parse(token).map_err(|error| format!("{}: {action}: {error}", path.display()))
}

/// Inverts action→keys into key→action, or the first key two
/// actions claim.
fn invert(table: &[(Action, Vec<Key>)]) -> Result<Vec<(Key, Action)>, (Key, Action, Action)> {
    let mut by_key = Vec::new();
    for (action, keys) in table {
        for key in keys {
            if let Some((_, first)) = by_key.iter().find(|(candidate, _)| candidate == key) {
                return Err((*key, *first, *action));
            }
            by_key.push((*key, *action));
        }
    }
    Ok(by_key)
}

/// The same inversion for the fullscreen table: conflicts refuse
/// within this surface, never against the line table's keys.
fn invert_tui(
    table: &[(TuiAction, Vec<Key>)],
) -> Result<Vec<(Key, TuiAction)>, (Key, TuiAction, TuiAction)> {
    let mut by_key = Vec::new();
    for (action, keys) in table {
        for key in keys {
            if let Some((_, first)) = by_key.iter().find(|(candidate, _)| candidate == key) {
                return Err((*key, *first, *action));
            }
            by_key.push((*key, *action));
        }
    }
    Ok(by_key)
}

/// The keybindings file: beside the config file, so
/// `WISP_CONFIG_FILE` isolation covers it in tests.
pub fn default_path() -> PathBuf {
    config::default_config_path()
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(|dir| dir.join("keybindings.json"))
        .unwrap_or_else(|| PathBuf::from("keybindings.json"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_notation_round_trips_and_refuses_garbage() {
        assert_eq!(Key::parse("ctrl+g"), Ok(Key::Ctrl(0x07)));
        assert_eq!(Key::parse("CTRL+Y"), Ok(Key::Ctrl(0x19)));
        assert_eq!(Key::parse("ctrl+/"), Ok(Key::Ctrl(0x1f)));
        assert_eq!(Key::parse("ctrl+-"), Ok(Key::Ctrl(0x1f)));
        assert_eq!(Key::parse("ctrl+_"), Ok(Key::Ctrl(0x1f)));
        assert_eq!(Key::parse("tab"), Ok(Key::Ctrl(0x09)));
        assert_eq!(Key::parse("alt+enter"), Ok(Key::Alt(b'\r')));
        assert_eq!(Key::parse("alt+backspace"), Ok(Key::Alt(0x7f)));
        assert_eq!(Key::parse("ctrl+left"), Ok(Key::CtrlLeft));
        assert_eq!(Key::parse("up"), Ok(Key::Up));
        assert!(Key::parse("ctrl+").is_err());
        assert!(Key::parse("ctrl+ab").is_err());
        assert!(Key::parse("alt+").is_err());
        assert!(Key::parse("frob").is_err());
        assert!(Key::parse("").is_err());
        assert_eq!(Key::Ctrl(0x07).spell(), "Ctrl-G");
        assert_eq!(Key::Ctrl(0x1f).spell(), "Ctrl--");
        assert_eq!(Key::Alt(b'y').spell(), "Alt-Y");
    }

    #[test]
    fn defaults_claim_no_key_twice_and_resolve_every_default() {
        let bindings = Keybindings::defaults();
        for action in Action::ALL {
            for key in action.default_keys() {
                assert_eq!(
                    bindings.resolve(&key),
                    Some(action),
                    "{:?} keeps its default",
                    action
                );
            }
        }
        assert_eq!(bindings.entries(), 0);
    }

    #[test]
    fn new_spellings_parse_and_round_trip() {
        assert_eq!(Key::parse("pageup"), Ok(Key::PageUp));
        assert_eq!(Key::parse("page-down"), Ok(Key::PageDown));
        assert_eq!(Key::parse("esc"), Ok(Key::Esc));
        assert_eq!(Key::parse("escape"), Ok(Key::Esc));
        assert_eq!(Key::parse("shift+enter"), Ok(Key::ShiftEnter));
        assert_eq!(Key::parse("ctrl+shift+f"), Ok(Key::CtrlShift(0x06)));
        assert_eq!(Key::parse("alt+up"), Ok(Key::AltUp));
        assert_eq!(Key::parse("alt+down"), Ok(Key::AltDown));
        assert!(Key::parse("ctrl+shift+").is_err());
        assert!(Key::parse("ctrl+shift+ab").is_err());
        assert_eq!(Key::PageUp.spell(), "PageUp");
        assert_eq!(Key::Esc.spell(), "Esc");
        assert_eq!(Key::ShiftEnter.spell(), "Shift-Enter");
        assert_eq!(Key::CtrlShift(0x06).spell(), "Ctrl-Shift-F");
        assert_eq!(Key::AltUp.spell(), "Alt-Up");
        assert!(Key::Esc.fixed(), "escape is structural");
    }

    #[test]
    fn tui_defaults_claim_no_key_twice_and_resolve_every_default() {
        let bindings = Keybindings::defaults();
        for action in TuiAction::ALL {
            for key in action.default_keys() {
                assert_eq!(
                    bindings.resolve_tui(&key),
                    Some(action),
                    "{:?} keeps its default",
                    action
                );
            }
        }
    }

    #[test]
    fn tui_file_replaces_disables_and_shares_keys_with_line() {
        let path = write_temp(
            "tui",
            r#"{"tui.command-palette": "ctrl+g", "tui.transcript-search": []}"#,
        );
        let bindings = Keybindings::load(&path).expect("loads");
        assert_eq!(bindings.entries(), 2);
        assert!(bindings.keys_for_tui(TuiAction::ExternalEdit).is_empty());
        assert_eq!(
            bindings.resolve_tui(&Key::Ctrl(0x07)),
            Some(TuiAction::CommandPalette),
            "the rebind fires"
        );
        assert_eq!(
            bindings.resolve_tui(&Key::Ctrl(0x10)),
            None,
            "the replaced default no longer fires"
        );
        assert!(
            bindings
                .keys_for_tui(TuiAction::TranscriptSearch)
                .is_empty(),
            "the disabled action has no keys"
        );
        // Untouched actions keep every default key.
        assert_eq!(
            bindings.resolve_tui(&Key::Ctrl(0x19)),
            Some(TuiAction::Yank)
        );
        let _ = std::fs::remove_file(&path);
        // The same key on both surfaces loads fine: one process
        // runs one surface, so sharing is safe and required —
        // both surfaces bind Tab, arrows, and the kill chords.
        let path = write_temp("shared", r#"{"line.yank": "ctrl+n", "tui.yank": "ctrl+n"}"#);
        let bindings = Keybindings::load(&path).expect("cross-surface sharing loads");
        assert_eq!(bindings.resolve(&Key::Ctrl(0x0e)), Some(Action::Yank));
        assert_eq!(
            bindings.resolve_tui(&Key::Ctrl(0x0e)),
            Some(TuiAction::Yank)
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn tui_conflicts_and_fixed_keys_refuse() {
        for (case, text) in [
            (
                "tui conflict",
                r#"{"tui.yank": "ctrl+g", "tui.undo": "ctrl+g"}"#,
            ),
            ("fixed esc", r#"{"tui.yank": "esc"}"#),
            ("fixed submit", r#"{"tui.yank": "enter"}"#),
        ] {
            let path = write_temp("tui-bad", text);
            let error = Keybindings::load(&path).expect_err("refused");
            assert!(!error.is_empty(), "{case} refuses with a reason: {error:?}");
            let _ = std::fs::remove_file(&path);
        }
    }

    fn write_temp(name: &str, text: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "wisp-keybindings-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::write(&path, text).expect("write keybindings");
        path
    }

    #[test]
    fn a_file_replaces_disables_and_refuses_loudly() {
        let path = write_temp(
            "ok",
            r#"{"line.yank": "ctrl+n", "line.undo": [], "line.kill-draft": ["ctrl+u", "alt+k"]}"#,
        );
        let bindings = Keybindings::load(&path).expect("loads");
        assert_eq!(bindings.entries(), 3);
        assert_eq!(bindings.resolve(&Key::Ctrl(0x0e)), Some(Action::Yank));
        assert_eq!(bindings.resolve(&Key::Ctrl(0x19)), None);
        assert!(bindings.keys_for(Action::Undo).is_empty());
        assert_eq!(
            bindings.keys_for(Action::KillDraft),
            &[Key::Ctrl(0x15), Key::Alt(b'k')]
        );
        // Untouched actions keep every default key.
        assert_eq!(
            bindings.resolve(&Key::Ctrl(0x07)),
            Some(Action::ExternalEdit)
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn unknown_actions_bad_keys_fixed_keys_and_conflicts_refuse() {
        for (case, text) in [
            ("unknown action", r#"{"line.frob": "ctrl+p"}"#),
            ("bad key", r#"{"line.yank": "ctrl+"}"#),
            ("non-string", r#"{"line.yank": 7}"#),
            ("non-object", r#"["line.yank"]"#),
            ("fixed submit", r#"{"line.yank": "enter"}"#),
            ("fixed cancel", r#"{"line.yank": "ctrl+c"}"#),
            ("fixed eof", r#"{"line.yank": "ctrl+d"}"#),
            (
                "conflict",
                r#"{"line.yank": "ctrl+p", "line.undo": "ctrl+p"}"#,
            ),
        ] {
            let path = write_temp("bad", text);
            let error = Keybindings::load(&path).expect_err("refused");
            assert!(!error.is_empty(), "{case} refuses with a reason: {error:?}");
            let _ = std::fs::remove_file(&path);
        }
        // A missing file is pure defaults, silent.
        let missing = std::env::temp_dir().join(format!(
            "wisp-keybindings-absent-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        let bindings = Keybindings::load(&missing).expect("missing is defaults");
        assert_eq!(bindings.entries(), 0);
        assert_eq!(
            bindings.resolve(&Key::Ctrl(0x19)),
            Some(Action::Yank),
            "defaults resolve without a file"
        );
    }
}
