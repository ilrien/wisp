//! Transport-neutral session projection used by CLI and web frontends.
//!
//! This module deliberately contains no terminal, browser, or rendering
//! types. It is the small state contract that a daemon can serialize and
//! multiple frontends can consume without owning runtime effects.

use crate::FrontendEvent;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputKey {
    Char(char),
    /// The submit key. The view treats it as "the session's to
    /// submit" and does nothing but clear a pending navigation
    /// letter.
    Enter,
    /// The submit key pressed with Shift. It is a *newline*, not a
    /// submit: the habit is that Shift+Enter inserts a line
    /// break, and mapping it to [`InputKey::Enter`] would make a
    /// multi-line draft impossible to type — the first Shift+Enter
    /// would hand a half-written prompt to the provider.
    ///
    /// A distinct variant rather than a modifier flag on `Enter`,
    /// because the distinction is dispatch-time and a flag would have
    /// to be re-derived at every site that already matches `Enter`.
    ShiftEnter,
    Esc,
    /// The completion key.
    ///
    /// Tab accepts the candidate the completion popup has picked, and
    /// does nothing else: a key that means one thing on this surface
    /// has to mean that thing everywhere, and "accept the completion"
    /// is what every editor's Tab means. Enter agrees with Tab when the
    /// popup is offering a whole-line pick for the word being typed —
    /// the line surface's rule — and submits what was typed otherwise.
    Tab,
    Up,
    Down,
    Backspace,
    Left,
    Right,
    /// The caret to the start of the previous word: `Alt+Left`,
    /// `Ctrl+Left`, `Alt+B` — whichever the terminal reports.
    ///
    /// A distinct variant rather than a modifier flag on `Left`,
    /// because the distinction is dispatch-time: the composer moves
    /// by words, and a `Left` with ALT stripped is one character
    /// left, which is what the chord used to do by accident.
    WordLeft,
    /// The caret to the start of the next word: `Alt+Right`,
    /// `Ctrl+Right`, `Alt+F` — whichever the terminal reports.
    ///
    /// Distinct from `Right` for the same reason `WordLeft` is
    /// distinct from `Left`: stripping the modifier would move one
    /// character, silently undershooting the word the chord names.
    WordRight,
    /// Kill the word before the caret (`Ctrl+W`, `Alt+Backspace`).
    KillWordBack,
    /// Kill the word after the caret (`Alt+D`).
    KillWordForward,
    /// Kill to the row end, eating the newline under the caret
    /// (`Ctrl+K`).
    KillToEnd,
    /// Kill the whole draft (`Ctrl+U`): Wisp's documented gesture,
    /// not row-start, kept identical on both surfaces.
    KillDraft,
    /// Yank the kill ring's newest entry at the caret (`Ctrl+Y`).
    Yank,
    /// Replace the last yank with the ring's previous entry
    /// (`Alt+Y`).
    YankPop,
    /// Restore the last undo snapshot (`Ctrl+-`).
    Undo,
    /// Insert `@` to summon the file picker (`Alt+A`): the attach
    /// gesture. The picker opens when the mark starts a word, exactly
    /// as if the operator had typed it.
    AttachImage,
    /// Ask the fullscreen driver for the clipboard PNG.
    PasteImage,
    /// Ask the fullscreen driver to open the draft in an external editor.
    ExternalEdit,
    PageUp,
    PageDown,
    /// The wheel scrolled up: three rows of history, whatever one row of
    /// a key press is.
    WheelUp,
    /// The wheel scrolled down: three rows toward the newest output.
    WheelDown,
    Home,
    End,
    ControlC,
    ControlD,
    /// Ctrl+L: the model picker's chord.
    ///
    /// The bare `/model` opens a picker over every authed provider's
    /// cached catalog, and the operator's habit is a chord, not a
    /// slash line — the picker is the fastest way to see what is
    /// available, and Ctrl+L is the key every other surface of this
    /// shape already spends on it. A distinct variant rather than a
    /// modifier flag on a `Char`, because the distinction is
    /// dispatch-time: the session answers it, the composer never sees
    /// it as text, and a `Char('l')` with CONTROL stripped is an
    /// ordinary letter that belongs in a draft.
    ///
    /// Not a quit, and not a clear-screen: the always-quit chords stay
    /// Ctrl+C/Ctrl+D, and an accidental Ctrl+L opens a picker the T04
    /// routing already makes Escape closable.
    ControlL,
    /// Alt+Up: the queued messages come back to the composer.
    ///
    /// A message the operator wrote during a run is queued, and a
    /// queued message is not editable — the operator cannot fix a
    /// half-thought they have already sent. This chord hands the
    /// queue back to the composer so it can be edited and sent
    /// again, which is what the reference implementation spends the
    /// same chord on (`app.message.dequeue`).
    ///
    /// It does not stop the run: cancelling is `Esc`'s job, and a
    /// chord that quietly ended the work would be a worse surprise
    /// than the one it replaces.
    ///
    /// A distinct variant rather than a modifier flag on `Up`,
    /// because the distinction is dispatch-time: the session answers
    /// it, and an `Up` with ALT stripped is an ordinary cursor key
    /// that belongs in the composer.
    RecallQueue,
    /// Ctrl+O: the help overlay's chord.
    ///
    /// The references spend a chord on showing what the surface has
    /// loaded (pi's `ctrl+o` prints its full startup help and loaded
    /// resources), and Wisp's own first paint already advertises it —
    /// which is exactly why it has to exist. A chord on the surface
    /// that was only ever a line of prose is the defect this closes.
    /// A distinct variant for the same reason as [`Self::ControlL`]:
    /// the session answers it, and a `Char('o')` is an ordinary
    /// letter that belongs in a draft.
    ///
    /// Not a quit, and not a picker: it opens the help overlay over
    /// whatever is on screen, closable with Esc or Enter.
    ControlO,
    /// Ctrl+T: the results chord — it expands the collapsed tool
    /// results, and collapses them again.
    ///
    /// The reference implementation spends `ctrl+o` on this, and this
    /// surface cannot: `ctrl+o` is the help overlay's chord here, it
    /// is advertised in the first paint, and the key table names it.
    /// Spending it twice would break a contract that shipped, so the
    /// chord moved.
    ///
    /// It moved to `ctrl+t` rather than to `ctrl+g` (which the
    /// migration map reserves for the external editor) or to an
    /// Alt-chord (which a terminal delivers as Escape followed by a
    /// letter, and Escape is the cancel key here). `ctrl+t` is bound
    /// to nothing on this surface, and the reference implementation
    /// spends it on a thinking level — a thing this surface has no
    /// part of.
    ///
    /// A distinct variant for the same reason as [`Self::ControlO`]:
    /// the view answers it, and a `Char('t')` is an ordinary letter
    /// that belongs in a draft.
    ControlT,
    /// Ctrl+Shift+F: the transcript search chord.
    ///
    /// The reference implementation spends `ctrl+shift+f` on searching
    /// the conversation, and the engine (`find.rs`) already existed as
    /// a line command — this is the chord that brings it to the
    /// fullscreen surface. A distinct variant for the same reason as
    /// [`Self::ControlL`]: the session answers it, and a `Char('f')`
    /// with the modifiers stripped is an ordinary letter that belongs
    /// in a draft.
    Search,
    /// Ctrl+P: the command palette's chord.
    ///
    /// The references spend a chord on the palette — the fuzzy,
    /// registry-backed list of every command — and Wisp's widget
    /// (`CommandPalette`), its draw path, and its selection-executes
    /// path all already existed; only the opener was missing on the
    /// fullscreen surface. Ctrl+P is the quick-open chord every other
    /// surface of this shape spends on it, and it is unbound here.
    /// A distinct variant for the same reason as [`Self::ControlL`]:
    /// the session answers it, and a `Char('p')` with CONTROL stripped
    /// is an ordinary letter that belongs in a draft.
    ///
    /// Not a quit, and not a picker over models: it opens the command
    /// list itself, closable with Esc, and selecting a row dispatches
    /// that registry command through the same slash router a typed
    /// line uses — one registry, no second command list.
    ControlP,
}

/// How many rows one wheel notch moves the transcript.
///
/// Three, and not one. A wheel notch is a much larger gesture than a key
/// press — the hand moves rather than the finger — and a three-line jump
/// per notch is about what it takes to cross a screenful of a typical
/// answer in three or four notches. One row per notch turns reading back
/// through a long answer into dozens of presses, which is the outcome
/// the wheel exists to avoid.
///
/// The same number for both directions, and named here rather than
/// written at the call site, so "three rows" is one fact rather than two
/// literals that can disagree.
pub const WHEEL_ROWS: u16 = 3;

/// One candidate in the inline completion popup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionCandidate {
    /// The text that replaces the token being typed.
    pub text: String,
    /// One line about what the candidate is: the command's summary,
    /// the model's provider, whether a path is a file or a directory.
    pub detail: String,
    /// The registry's compact argument hint, when the candidate takes
    /// one: `?`, `<session-root>`, `<provider>`.
    ///
    /// Empty when the candidate takes nothing, and empty for the
    /// candidates that are not commands at all — a provider, a model, a
    /// path. The hint is a fact about the command, and it comes from
    /// the registry rather than from a second place that could
    /// disagree with it.
    pub argument_hint: String,
    /// Where the candidate came from, when that is not the default.
    ///
    /// Empty for the registry's own commands: a command that needs no
    /// tag is one of ours, and a tag on every row would be noise. A
    /// contributed command carries its scope, so a plugin's command is
    /// never mistaken for one of the built-ins.
    pub source: String,
}

impl CompletionCandidate {
    /// A candidate with a line about itself.
    pub fn new(text: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            detail: detail.into(),
            argument_hint: String::new(),
            source: String::new(),
        }
    }

    /// A candidate that also says what it takes and where it came
    /// from.
    pub fn sourced(
        text: impl Into<String>,
        detail: impl Into<String>,
        argument_hint: impl Into<String>,
        source: impl Into<String>,
    ) -> Self {
        Self {
            text: text.into(),
            detail: detail.into(),
            argument_hint: argument_hint.into(),
            source: source.into(),
        }
    }
}

/// How many rows the completion list shows when nothing says otherwise.
///
/// A list longer than the screen is a list nobody reads, and the rows
/// nearest the caret are the ones the operator is choosing between.
/// Eight is enough to see the shape of the answer.
pub const DEFAULT_COMPLETION_ROWS: usize = 8;
/// The fewest rows a completion list may show.
///
/// Fewer than three and the list is a sliver: the border, one row and
/// the line the operator is typing on.
pub const MIN_COMPLETION_ROWS: usize = 3;
/// The most rows a completion list may show.
///
/// Twenty is already more than a small terminal has, and a list that
/// promises rows it cannot draw is a list that covers the transcript.
pub const MAX_COMPLETION_ROWS: usize = 20;

/// Clamps a requested height into the range the list can be drawn at.
///
/// A setting is a wish; the surface gets the last word on what it can
/// draw, so an out-of-range value is brought into range rather than
/// refused.
pub fn clamp_completion_rows(rows: usize) -> usize {
    rows.clamp(MIN_COMPLETION_ROWS, MAX_COMPLETION_ROWS)
}

/// The inline completion popup: what the token being typed can
/// become, and which of those the operator has picked.
///
/// The popup is view state and nothing else. It holds no idea where
/// the candidates came from — the session's completer owns that — so
/// the same popup is drawn by a terminal renderer and would be drawn
/// the same way by any other.
#[derive(Debug, Clone, Default)]
struct CompletionPopup {
    candidates: Vec<CompletionCandidate>,
    selected: usize,
    /// The list is open and nothing matched.
    ///
    /// An empty list is not the same answer as a closed one: a closed
    /// list says nothing, and a list that matched nothing has to say
    /// so, or the operator is left wondering whether the surface heard
    /// them at all.
    no_match: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaletteCommand {
    pub name: String,
    pub aliases: &'static [&'static str],
    pub argument_hint: String,
    pub summary: String,
    pub category: String,
    pub surface: String,
    pub trust: String,
    pub destructive: bool,
}

impl PaletteCommand {
    pub fn new(
        name: impl Into<String>,
        argument_hint: impl Into<String>,
        summary: impl Into<String>,
        category: impl Into<String>,
        surface: impl Into<String>,
        trust: impl Into<String>,
        destructive: bool,
    ) -> Self {
        Self {
            name: name.into(),
            aliases: &[],
            argument_hint: argument_hint.into(),
            summary: summary.into(),
            category: category.into(),
            surface: surface.into(),
            trust: trust.into(),
            destructive,
        }
    }

    /// Makes registry aliases available to the palette's exact-name lookup.
    pub fn with_aliases(mut self, aliases: &'static [&'static str]) -> Self {
        self.aliases = aliases;
        self
    }

    fn matches_name(&self, token: &str) -> bool {
        self.name.eq_ignore_ascii_case(token)
            || self
                .aliases
                .iter()
                .any(|alias| alias.eq_ignore_ascii_case(token))
    }
}

/// What a palette row is, read from its `surface` tag.
///
/// The tag is the only per-row fact about which picker a row belongs to, so
/// it has to be unambiguous. It was not: a command palette row and a
/// resume-picker row both carried `"session"` -- the command's *entry*
/// surface and the picker's kind, two meanings in one field -- which is why
/// dispatch needed an `is_model_picker()` gate and four predicates to
/// untangle them, and why a session command row was one rename away from
/// dispatching `/resume`. Resume rows carry `"resume"` now, and a command
/// row maps to [`RowKind::Command`] whatever its entry surface says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowKind {
    Theme,
    Provider,
    Session,
    Model,
    Command,
}

impl PaletteCommand {
    /// This row's kind, from its surface tag. An unrecognized tag reads as a
    /// command: the palette's own rows are the only ones whose surface
    /// carries an entry-surface value rather than a picker kind, and a
    /// command is the safe reading for those.
    pub fn kind(&self) -> RowKind {
        match self.surface.as_str() {
            "theme" => RowKind::Theme,
            "provider" => RowKind::Provider,
            "resume" => RowKind::Session,
            "model" => RowKind::Model,
            _ => RowKind::Command,
        }
    }

    fn search_rank(
        &self,
        needles: &[String],
        corrections: &[Vec<String>],
    ) -> Option<(usize, usize, i64, usize)> {
        use crate::search::fuzzy_match;
        let [name, category, summary, hint] = [
            &self.name,
            &self.category,
            &self.summary,
            &self.argument_hint,
        ]
        .map(|text| text.to_lowercase());
        let mut rank = (0, 0, 0, 0);
        let mut corrected = false;
        for (index, needle) in needles.iter().enumerate() {
            if name.starts_with(needle)
                || self.aliases.iter().any(|alias| alias.starts_with(needle))
            {
                continue;
            }
            if [name.as_str(), &category, &summary, &hint]
                .into_iter()
                .chain(self.aliases.iter().copied())
                .any(|field| field.contains(needle))
            {
                rank.1 += 1;
                continue;
            }
            // Fuzzy prose can match unrelated commands by accident.
            let identifier_match = |word: &str| {
                [name.as_str(), &category]
                    .into_iter()
                    .chain(self.aliases.iter().copied())
                    .filter_map(|field| fuzzy_match(field, word))
                    .min()
            };
            let matched = match identifier_match(needle) {
                Some(matched) => matched,
                None if !corrected => {
                    corrected = true;
                    corrections
                        .get(index)?
                        .iter()
                        .filter_map(|word| identifier_match(word))
                        .min()?
                }
                None => return None,
            };
            rank.0 += 1;
            rank.2 += matched.score;
        }
        if self.kind() == RowKind::Model {
            // If the query matches the same span, prefer the base model over
            // its longer variants even when they come from another provider.
            rank.3 = name.len();
        }
        Some(rank)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaletteAction {
    Updated,
    Ignored,
    Close,
    Dispatch(String),
    /// A provider-picker row was chosen. Handled directly by the
    /// session (fetch models or guide the login), never a slash line:
    /// provider names are not slash commands and must not reach the
    /// registry.
    SelectProvider(String),
}

/// One transcript search hit, as the overlay shows it.
///
/// Plain data: the row the match lives on (so navigation can scroll to
/// it), a label, and the excerpt with the match in context. The engine
/// that found it lives in the host (`find.rs`), not in this pixels-only
/// crate — the view carries the result, never the search itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    /// The transcript row the match lives on.
    pub row: usize,
    /// A short label: the role and the line within it.
    pub label: String,
    /// The matching line, excerpted around the match.
    pub excerpt: String,
}

/// The transcript search overlay's state.
///
/// The query is edited here; the host runs the engine and installs the
/// hits; navigation steps the caret and scrolls the transcript to the
/// match. The overlay is modal while open: the composer does not see
/// the keystrokes that belong to the query.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchState {
    open: bool,
    query: String,
    hits: Vec<SearchHit>,
    index: usize,
    searched: usize,
    skipped: usize,
    error: Option<String>,
}

impl SearchState {
    pub fn is_open(&self) -> bool {
        self.open
    }
    pub fn query(&self) -> &str {
        &self.query
    }
    pub fn hits(&self) -> &[SearchHit] {
        &self.hits
    }
    pub fn index(&self) -> usize {
        self.index
    }
    pub fn searched(&self) -> usize {
        self.searched
    }
    pub fn skipped(&self) -> usize {
        self.skipped
    }
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }
    /// The hit the caret is on, if any.
    pub fn current(&self) -> Option<&SearchHit> {
        self.hits.get(self.index)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsPage {
    Overview,
    Welcome,
    Theme,
    Policy,
    Trust,
}

#[derive(Debug, Clone, Default)]
pub struct CommandPalette {
    settings: Option<SettingsPage>,
    commands: Vec<PaletteCommand>,
    saved_commands: Option<Vec<PaletteCommand>>,
    query: String,
    selected: usize,
    open: bool,
}

impl CommandPalette {
    pub fn new(commands: Vec<PaletteCommand>) -> Self {
        Self {
            commands,
            ..Self::default()
        }
    }

    pub fn open_settings(&mut self, page: SettingsPage, rows: Vec<PaletteCommand>) {
        self.open_models(rows);
        self.settings = Some(page);
    }

    pub fn settings(&self) -> Option<SettingsPage> {
        self.settings
    }

    /// Reuses keyboard navigation for models; closing restores commands.
    pub fn open_models(&mut self, models: Vec<PaletteCommand>) {
        self.close();
        self.saved_commands = Some(std::mem::replace(&mut self.commands, models));
        self.open();
    }

    /// Same modal machinery for providers; closing restores commands.
    pub fn open_providers(&mut self, providers: Vec<PaletteCommand>) {
        self.close();
        self.saved_commands = Some(std::mem::replace(&mut self.commands, providers));
        self.open();
    }

    pub fn is_model_picker(&self) -> bool {
        self.saved_commands.is_some()
    }

    /// The row kind every row in the list shares, or `None` when the rows
    /// are mixed or the list is empty.
    ///
    /// This is the single derivation of a picker's kind. It used to be four
    /// predicates, each re-reading the same surface strings under its own
    /// rule -- `all()` for provider and session, `any()` for theme, and a
    /// bare per-row check for the theme dispatch -- so they could disagree
    /// about one list, and a picker whose rows did not match whichever rule
    /// ran fell through to the model arm and switched the live model.
    pub fn row_kind(&self) -> Option<RowKind> {
        let mut kind: Option<RowKind> = None;
        for command in &self.commands {
            match kind {
                None => kind = Some(command.kind()),
                Some(seen) if seen == command.kind() => {}
                Some(_) => return None,
            }
        }
        kind
    }

    /// A session picker is the resume modal, whose rows carry the `resume`
    /// surface. Same reason as the theme variant: the box must say what it
    /// lists.
    pub fn is_session_picker(&self) -> bool {
        self.row_kind() == Some(RowKind::Session)
    }

    /// A provider picker is a model-picker-modal whose rows all carry the
    /// `provider` surface.
    pub fn is_provider_picker(&self) -> bool {
        self.row_kind() == Some(RowKind::Provider)
    }

    /// A theme picker is a model-picker-modal whose rows carry the `theme`
    /// surface. Defined by the rows, not by a flag, so the Enter arms
    /// dispatch on what the rows say rather than on which modal opened
    /// them -- a row-kind check that silently degrades into the model
    /// fallback is how a theme picker used to change the live model.
    pub fn is_theme_picker(&self) -> bool {
        self.row_kind() == Some(RowKind::Theme)
    }

    pub fn is_open(&self) -> bool {
        self.open
    }
    pub fn query(&self) -> &str {
        &self.query
    }
    pub fn commands(&self) -> &[PaletteCommand] {
        &self.commands
    }

    pub fn filtered(&self) -> Vec<&PaletteCommand> {
        let mut words = self.query.split_whitespace();
        let Some(first) = words.next() else {
            let mut rows: Vec<_> = self.commands.iter().collect();
            // Bare slash opens help. Put it under the highlight so
            // Enter always runs the row the operator can see.
            if !self.is_model_picker() {
                if let Some(help) = rows.iter().position(|row| row.name == "help") {
                    rows[..=help].rotate_right(1);
                }
            }
            return rows;
        };
        // An exact command or alias owns its argument tail. Picker queries
        // have no argument tail, so exact-name precedence applies only to
        // a single-word search there.
        if !self.is_model_picker() || words.clone().next().is_none() {
            let exact: Vec<_> = self
                .commands
                .iter()
                .filter(|row| row.matches_name(first))
                .collect();
            if !exact.is_empty() {
                return exact;
            }
        }
        let needles: Vec<_> = std::iter::once(first)
            .chain(words)
            .map(str::to_lowercase)
            .collect();
        let rank_rows = |corrections: &[Vec<String>]| -> Vec<_> {
            self.commands
                .iter()
                .filter_map(|row| {
                    row.search_rank(&needles, corrections)
                        .map(|rank| (rank, row))
                })
                .collect()
        };
        let mut matches = rank_rows(&[]);
        if matches.is_empty()
            && matches!(
                self.row_kind(),
                Some(RowKind::Command | RowKind::Model | RowKind::Provider)
            )
        {
            let corrections: Vec<_> = needles
                .iter()
                .map(|word| crate::search::transpositions(word))
                .collect();
            matches = rank_rows(&corrections);
        }
        matches.sort_by_key(|(rank, _)| *rank);
        matches.into_iter().map(|(_, row)| row).collect()
    }

    pub fn selected(&self) -> Option<&PaletteCommand> {
        self.filtered().get(self.selected).copied()
    }
    pub fn selected_index(&self) -> usize {
        self.selected
    }
    pub fn set_commands(&mut self, commands: Vec<PaletteCommand>) {
        // Dropping the stash is what keeps a live picker's rows from being
        // silently restored over the new ones when it closes. Callers that
        // open a picker use `open_models`/`open_providers`, which stash on
        // purpose; this is the plain replacement the palette itself uses.
        self.settings = None;
        self.saved_commands = None;
        self.commands = commands;
        self.query.clear();
        self.selected = 0;
    }
    pub fn open(&mut self) {
        self.query.clear();
        self.selected = 0;
        self.open = true;
    }
    pub fn close(&mut self) {
        self.settings = None;
        if let Some(commands) = self.saved_commands.take() {
            self.commands = commands;
        }
        self.open = false;
        self.query.clear();
        self.selected = 0;
    }

    /// What Enter does, by the row under the caret.
    ///
    /// The selected row decides; when the query has filtered every row out,
    /// the whole row set does. One table, so a new picker is a new arm
    /// rather than a new predicate re-derived from the same strings -- and
    /// no arm can fall through into another picker's behaviour, which is
    /// what let a theme picker switch the live model.
    fn enter_action(&mut self) -> PaletteAction {
        // Settings rows are local choices. Only the host can act on them.
        if self.settings.is_some() {
            return PaletteAction::Updated;
        }
        let kind = self
            .selected()
            .map(|row| row.kind())
            .or_else(|| self.row_kind());
        // A picker whose rows the query emptied has no row to point at, and
        // reading no kind off it must not land in the command arm: the typed
        // text would dispatch as an unknown slash line, or `/help`, instead
        // of the picker's own nothing. `saved_commands` is the fact that a
        // picker is open, so this guard is the picker's own no-op.
        if kind.is_none() && self.saved_commands.is_some() {
            return PaletteAction::Updated;
        }
        let kind = kind.unwrap_or(RowKind::Command);
        match kind {
            RowKind::Theme => self.enter_theme(),
            RowKind::Provider => self.enter_provider(),
            RowKind::Session => self.enter_session(),
            RowKind::Model => self.enter_model(),
            RowKind::Command => self.enter_command(),
        }
    }

    /// The theme picker reuses the model picker's modal machinery: the
    /// entries are PaletteCommands with `surface = "theme"`, and Enter
    /// dispatches `/styles <name>` so the existing routing handles the
    /// switch.
    fn enter_theme(&mut self) -> PaletteAction {
        match self.selected() {
            Some(entry) => {
                let line = format!("/styles {}", entry.name);
                self.close();
                PaletteAction::Dispatch(line)
            }
            // A theme row list that the query emptied has no row to apply,
            // and a theme surface must never reach the model arm:
            // `/model <typed>` would switch the live model on the strength
            // of a theme query.
            None => PaletteAction::Updated,
        }
    }

    /// The provider picker reuses the same modal: every row carries
    /// `surface = "provider"`, and Enter hands the name to the session,
    /// which fetches models for logged-in providers or guides the login
    /// for the rest. Typed text cannot create a provider, so a filter
    /// matching nothing is just Updated — there is no safe bare-name
    /// dispatch.
    fn enter_provider(&mut self) -> PaletteAction {
        match self.selected() {
            Some(entry) => {
                let name = entry.name.clone();
                self.close();
                PaletteAction::SelectProvider(name)
            }
            None => PaletteAction::Updated,
        }
    }

    /// The resume picker reuses the same modal machinery: every row carries
    /// `surface = "resume"`, and Enter jumps straight there
    /// (`/resume <id>`). An unmatched single id can still be entered
    /// directly.
    fn enter_session(&mut self) -> PaletteAction {
        match self.selected() {
            Some(entry) => {
                let line = format!("/resume {}", entry.name);
                self.close();
                PaletteAction::Dispatch(line)
            }
            None => {
                let typed = self.query.trim().to_string();
                if typed.split_whitespace().count() == 1 {
                    let line = format!("/resume {typed}");
                    self.close();
                    PaletteAction::Dispatch(line)
                } else {
                    PaletteAction::Updated
                }
            }
        }
    }

    /// Runs the highlighted provider/model pair. A single unmatched id
    /// still goes to the session's direct model resolver.
    fn enter_model(&mut self) -> PaletteAction {
        let typed = self.query.trim();
        let line = if let Some(model) = self.selected() {
            format!("/model {} {}", model.category, model.name)
        } else if typed.split_whitespace().count() == 1 && typed != "save" {
            format!("/model {typed}")
        } else {
            return PaletteAction::Updated;
        };
        self.close();
        PaletteAction::Dispatch(line)
    }

    /// Runs the highlighted command, preserving arguments on an exact
    /// command name or alias. Unmatched commands reach the resolver.
    fn enter_command(&mut self) -> PaletteAction {
        let typed = self.query.trim();
        let line = if let Some(command) = self.selected() {
            let (first, tail) = typed.split_once(char::is_whitespace).unwrap_or((typed, ""));
            if command.matches_name(first) && !tail.is_empty() {
                format!("/{} {tail}", command.name)
            } else {
                format!("/{}", command.name)
            }
        } else if typed.is_empty() {
            "/help".to_string()
        } else {
            format!("/{typed}")
        };
        self.close();
        PaletteAction::Dispatch(line)
    }

    pub fn handle_key(&mut self, key: InputKey) -> PaletteAction {
        if !self.open {
            return PaletteAction::Ignored;
        }
        match key {
            InputKey::Esc => {
                self.close();
                PaletteAction::Close
            }
            InputKey::Enter => self.enter_action(),
            InputKey::Up => {
                self.move_selection(-1);
                PaletteAction::Updated
            }
            InputKey::Down => {
                self.move_selection(1);
                PaletteAction::Updated
            }
            InputKey::Backspace => {
                self.query.pop();
                self.selected = 0;
                PaletteAction::Updated
            }
            InputKey::Char(character) => {
                self.query.push(character);
                self.selected = 0;
                PaletteAction::Updated
            }
            InputKey::ControlC | InputKey::ControlD | InputKey::Left | InputKey::Right => {
                PaletteAction::Ignored
            }
            // Word motions are composer gestures, and the open palette
            // is the modal top: its query is a filter string with no
            // caret to move by words. Escape closes, and the chords
            // apply again on the composer underneath.
            InputKey::WordLeft | InputKey::WordRight => PaletteAction::Ignored,
            // Kills, yanks and undo are composer gestures for the
            // same reason: the palette's query has no ring and no
            // undo stack. Escape closes first.
            InputKey::KillWordBack
            | InputKey::KillWordForward
            | InputKey::KillToEnd
            | InputKey::KillDraft
            | InputKey::Yank
            | InputKey::YankPop
            | InputKey::Undo
            | InputKey::AttachImage => PaletteAction::Ignored,
            // Ctrl+L is the model picker's chord, and an open palette
            // is the modal top: the picker's own query is what the
            // operator is typing into, and a chord that opened a
            // second picker over it would replace the rows they are
            // filtering. Escape closes, and the chord applies again on
            // the composer underneath.
            InputKey::ControlL => PaletteAction::Ignored,
            // Ctrl+O is the help overlay's chord, and an open palette is
            // the modal top: the palette has no help to show, and a
            // second overlay over it would replace the rows the
            // operator is filtering. Escape closes, and the chord
            // applies again on the composer underneath.
            InputKey::ControlO => PaletteAction::Ignored,
            // Ctrl+T is the results chord, and an open palette is the
            // modal top: the rows the operator is filtering are not
            // the transcript's results, and expanding them under the
            // palette would redraw rows nobody is reading. Escape
            // closes, and the chord applies again on the composer
            // underneath.
            InputKey::ControlT => PaletteAction::Ignored,
            // The search chord is the session's to open, and an open
            // palette is the modal top: Escape closes, and the chord
            // applies again on the composer underneath.
            InputKey::Search => PaletteAction::Ignored,
            // Ctrl+P opens the command palette, and an open palette is
            // already the modal top: re-opening would clear the query
            // the operator is typing. Escape closes, and the chord
            // applies again on the composer underneath.
            InputKey::ControlP => PaletteAction::Ignored,
            InputKey::PageUp | InputKey::PageDown | InputKey::Home | InputKey::End => {
                PaletteAction::Ignored
            }
            // The wheel is the transcript's, and the palette has nothing
            // scrollable to give it: the match list is clipped to the box
            // rather than paged, so a notch has nowhere to land and the
            // honest answer is to do nothing at all. `Ignored` rather than
            // `Updated`, so a notch over an open palette does not even
            // cost a redraw.
            InputKey::WheelUp | InputKey::WheelDown => PaletteAction::Ignored,
            // Shift+Enter is a composer newline, not a palette action:
            // the open palette is the modal top, the composer's own
            // shift+enter is hidden behind it, and ignoring it here is
            // the only way the type-ahead stays a type-ahead. Enter
            // already handles submit-on-palette.
            InputKey::ShiftEnter => PaletteAction::Ignored,
            // Tab is the completion key, and the open palette is the
            // modal top: the palette's rows are picked with the arrow
            // keys and confirmed with Enter, so a Tab over it has
            // nothing to complete. Ignoring it here is what keeps the
            // composer's Tab from completing a token underneath a
            // list the operator is still reading.
            InputKey::Tab => PaletteAction::Ignored,
            // The recall is about the session's queue, and the palette
            // is the modal top: a chord aimed at the queue has nothing
            // to do with the command list the operator is reading.
            InputKey::RecallQueue | InputKey::ExternalEdit | InputKey::PasteImage => {
                PaletteAction::Ignored
            }
        }
    }

    fn move_selection(&mut self, delta: isize) {
        let count = self.filtered().len();
        if count == 0 {
            self.selected = 0;
            return;
        }
        let current = self.selected.min(count - 1) as isize;
        self.selected = (current + delta).rem_euclid(count as isize) as usize;
    }
}

/// One labelled fact of the start block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartFact {
    /// The label the fact is filed under: `model`, `keys`, `note`.
    pub label: String,
    /// The fact itself, in the words the operator reads.
    pub value: String,
}

/// The start block: what a fresh session says about itself.
///
/// The facts are facts, not prose. A greeting written as one wrapped
/// paragraph is the shape an operator reported as broken — it opens
/// with a wall of words that says nothing a title could not say
/// better. A set of labelled facts is the shape a tool reads: each
/// fact has a name, and the surfaces lay them out in their own shape
/// while the words stay the same words.
///
/// The version, the live model (or the way to get one), what Wisp can
/// be asked, and the standing boundary statement are the facts the
/// design record names; the session builds them and the surfaces draw
/// them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartBlock {
    /// The brand line: the name and the version.
    pub brand: String,
    /// One line saying what Wisp is for.
    pub tagline: String,
    /// The facts, in the order they are shown.
    pub facts: Vec<StartFact>,
}

/// The card's tagline: what Wisp can be asked, in one line.
pub const START_TAGLINE: &str = "ask how to use or extend Wisp — it explains its own features";

/// The labels the card files its facts under.
pub const START_MODEL_LABEL: &str = "model";
pub const START_KEYS_LABEL: &str = "keys";
pub const START_NOTICE_LABEL: &str = "note";
pub const START_RESUME_LABEL: &str = "resume";

/// The labels the line surface's card files its inventory under.
///
/// The line surface has no strip and no palette, so the card is the
/// only place the operator can see what the session is holding:
/// which project docs feed the model, how many commands answer, which
/// contributed commands are present, and the two standings that
/// decide what the session may do. The retired fullscreen renderer
/// showed those facts elsewhere; the supported line surface keeps them
/// on its compact start card.
pub const START_CONTEXT_LABEL: &str = "context";
pub const START_COMMANDS_LABEL: &str = "commands";
pub const START_EXTENSIONS_LABEL: &str = "extensions";
pub const START_TRUST_LABEL: &str = "trust";
pub const START_POLICY_LABEL: &str = "policy";

impl StartFact {
    /// One labelled fact, from the label and the words.
    pub fn new(label: &str, value: impl Into<String>) -> Self {
        Self {
            label: label.to_string(),
            value: value.into(),
        }
    }
}

/// The start card, built from the parts a session knows.
///
/// The wording lives here, in the crate the session, the surfaces and
/// the goldens all link, so the card cannot drift between them: the
/// session says what the card says, and the frames the goldens pin
/// are the frames the binary draws.
pub fn start_block(brand: &str, model: String, keys: String, notice: &str) -> StartBlock {
    StartBlock {
        brand: brand.to_string(),
        tagline: START_TAGLINE.to_string(),
        facts: vec![
            StartFact {
                label: START_MODEL_LABEL.to_string(),
                value: model,
            },
            StartFact {
                label: START_KEYS_LABEL.to_string(),
                value: keys,
            },
            StartFact {
                label: START_NOTICE_LABEL.to_string(),
                value: notice.to_string(),
            },
        ],
    }
}

/// One row of the start card: the label it is filed under (empty on a
/// continuation row) and the text beside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartCardRow {
    /// The label, already padded to the label column.
    pub label: String,
    /// The text beside the label.
    pub value: String,
}

/// The gap between a label and its value.
const LABEL_GAP: usize = 2;

/// The least room a fact's VALUE keeps when the label column is
/// measured. A card too narrow to hold both still draws a box: the
/// label gives way, because the value is the fact and the label names
/// it.
const MIN_VALUE_WIDTH: usize = 4;

/// The card's rows, laid out in the label column.
///
/// `width` is the columns the rows may use: the frame's width less
/// the box and its padding. The tagline takes the full width — the
/// label column belongs to the facts — and a value that does not fit
/// continues under itself, because a continuation at the left margin
/// reads as a second fact rather than as the rest of the first one.
///
/// The layout lives here, in the crate both surfaces link, so the
/// fullscreen card and the line surface's board file their facts in
/// the same column and cannot disagree about where a value starts.
pub fn start_card_rows(block: &StartBlock, width: usize) -> Vec<StartCardRow> {
    let mut rows = Vec::new();
    for value in wrap_text(&block.tagline, width) {
        rows.push(StartCardRow {
            label: String::new(),
            value,
        });
    }
    // The label column is bounded by the card's own width. Unbounded,
    // it is derived from the longest label alone, so on a narrow card
    // the column alone exceeded the inner width and every fact row
    // came out wider than the frame — ratatui then clipped the right
    // border instead of drawing a box. The column keeps room for at
    // least one value column and truncates the label to fit.
    let widest_label = block
        .facts
        .iter()
        .map(|fact| display_width(&fact.label))
        .max()
        .unwrap_or(0);
    let column = (widest_label + LABEL_GAP).min(width.saturating_sub(MIN_VALUE_WIDTH));
    for fact in &block.facts {
        let value_width = width.saturating_sub(column).max(1);
        for (index, value) in wrap_text(&fact.value, value_width).into_iter().enumerate() {
            let label = if index == 0 {
                // Clipped to the column by DISPLAY COLUMNS, so a label
                // wider than the space it was given cannot widen the
                // row — and a wide glyph costs two.
                let mut clipped = String::new();
                let mut used = 0;
                for ch in fact.label.chars() {
                    let width = display_width(&ch.to_string());
                    if used + width > column {
                        break;
                    }
                    used += width;
                    clipped.push(ch);
                }
                let pad = column.saturating_sub(used);
                format!("{clipped}{}", " ".repeat(pad))
            } else {
                " ".repeat(column)
            };
            rows.push(StartCardRow { label, value });
        }
    }
    rows
}

/// Wrap text to a width, in terminal columns.
///
/// A word longer than the width is broken at a character boundary, so
/// a long path or a long command cannot push a row past the frame,
/// and a wide glyph is never split in half.
fn wrap_text(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut rows: Vec<String> = Vec::new();
    let mut current = String::new();
    for word in text.split(' ') {
        let candidate = if current.is_empty() {
            word.to_string()
        } else {
            format!("{current} {word}")
        };
        if display_width(&candidate) <= width {
            current = candidate;
            continue;
        }
        if !current.is_empty() {
            rows.push(std::mem::take(&mut current));
        }
        let mut rest = word.to_string();
        while display_width(&rest) > width {
            let mut taken = String::new();
            let mut used = 0usize;
            for character in rest.chars() {
                let step = char_width(character);
                if used + step > width {
                    break;
                }
                used += step;
                taken.push(character);
            }
            if taken.is_empty() {
                break;
            }
            // The taken bytes leave `rest`: the length is read before
            // the take empties it, or `rest` never shrinks and a word
            // longer than the width spins forever — which is what a
            // narrow window did to the start card.
            let consumed = taken.len();
            rows.push(std::mem::take(&mut taken));
            rest = rest[consumed..].to_string();
        }
        current = rest;
    }
    if !current.is_empty() {
        rows.push(current);
    }
    if rows.is_empty() {
        rows.push(String::new());
    }
    rows
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
    System,
    /// A call the turn made: the tool's name and its arguments.
    ///
    /// A call is part of the conversation, not a strip above it: what
    /// ran, and what it was asked to do, belongs in the order it
    /// happened, where the operator reads the rest of the turn.
    Call,
}

impl Role {
    pub const fn tag(self) -> &'static str {
        match self {
            Self::User => "you: ",
            Self::Assistant => "wisp: ",
            Self::System => "sys: ",
            Self::Call => "call: ",
        }
    }
}

/// Whether a system line's text is an approval fact — the gate's
/// verdict about a call, in the format [`SessionView::push_approval`]
/// draws. The surfaces read this to tell an approval from machinery
/// prose; the format lives in one place so the reader and the writer
/// cannot drift.
pub fn is_approval_text(text: &str) -> bool {
    text.starts_with("[approval ")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolStatus {
    Pending,
    Running,
    Done,
    Failed,
}

impl ToolStatus {
    pub const fn token(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Done => "done",
            Self::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatLine {
    pub role: Role,
    pub text: String,
}

/// Provider connection input kept outside the prompt draft. A key
/// renders as bullets. Only a server URL renders as text.
#[derive(Debug, Clone, Default)]
pub struct MaskedPrompt {
    /// The provider the key unlocks: the prompt's label.
    pub provider: String,
    /// Whether the connection prompt is reading a server URL.
    pub endpoint: bool,
    /// Keystrokes accumulated, never journaled or recalled.
    pub buffer: String,
}

/// One attached image the transcript draws a row for.
///
/// The row anchors after a transcript line (normally the
/// `included @… as image` line pushed beside it); the renderer
/// draws the block there, and a replay rebuilds the same anchors
/// in journal order. Dimensions are `None` when the header
/// parser knew no shape — the row draws without them.
#[derive(Debug, Clone)]
pub struct ViewImage {
    /// Placement id, unique in this view, never zero.
    pub id: u32,
    /// The mention token as typed.
    pub name: String,
    /// The stored asset's absolute path: what the driver reads
    /// to transmit, and what the row names when inline is off.
    pub stored: std::path::PathBuf,
    /// The wire media type.
    pub media: String,
    /// The file's bytes on attach.
    pub byte_len: usize,
    /// Pixel width, when the header named one.
    pub width: Option<u32>,
    /// Pixel height, when the header named one.
    pub height: Option<u32>,
    /// Transcript line index the block draws after.
    pub line: usize,
}

/// Upper bound on source lines shown in a collapsed result.
pub const RESULT_PREVIEW_LINES: usize = 3;

/// Long single-line output can wrap into a wall of text too.
const RESULT_PREVIEW_CHARS: usize = 100;

/// The chord that expands a collapsed result, as the marker and the
/// first paint write it.
pub const RESULT_CHORD: &str = "Ctrl+T";

/// The marker a collapsed result ends with: how many lines are hidden,
/// and the key that shows them.
///
/// The count is in the marker because "some output was cut" is not a
/// fact an operator can act on — "twelve lines are hidden, and this is
/// the key" is.
fn result_marker(hidden: usize) -> String {
    let unit = if hidden == 1 { "line" } else { "lines" };
    format!("... ({hidden} more {unit}, {RESULT_CHORD} to expand)")
}

/// The text a call's row draws: its header, and its result in the
/// shape the toggle asks for.
///
/// Collapsed, the result is a preview and a marker; expanded, it is
/// the whole thing and no marker, because nothing is hidden any more.
/// A result that fits the preview outright is shown whole either way —
/// a marker that says "0 more lines" would be a marker about nothing.
///
/// The trailing newline a shell leaves behind is not a row of its own,
/// so it does not become one here.
fn result_row_text(header: &str, result: &str, expanded: bool, hidden: bool) -> String {
    let body = result.trim_end_matches('\n');
    if body.is_empty() {
        return header.to_string();
    }
    if expanded {
        return format!("{header}\n{body}");
    }
    if hidden {
        // A hidden result is never previewed: the header is the whole
        // collapsed reading, and the chord is the only way the body
        // surfaces. The marker still names how much is hidden and the
        // key that shows it.
        return format!("{header}\n{}", result_marker(body.lines().count()));
    }
    let mut lines = body.lines();
    let mut preview = header.to_string();
    let mut shortened = false;
    for line in lines.by_ref().take(RESULT_PREVIEW_LINES) {
        preview.push('\n');
        if let Some((end, _)) = line.char_indices().nth(RESULT_PREVIEW_CHARS) {
            preview.push_str(&line[..end]);
            preview.push('…');
            shortened = true;
        } else {
            preview.push_str(line);
        }
    }
    let hidden = lines.count();
    if hidden > 0 {
        preview.push('\n');
        preview.push_str(&result_marker(hidden));
    } else if shortened {
        preview.push_str(&format!("\n... ({RESULT_CHORD} to expand)"));
    }
    preview
}

/// One approval the gate decided, kept for the run report.
///
/// The transcript already carries the decision as a system line
/// (`[approval bash/run: AllowedByAsk — ...]`), and that line is what
/// the operator reads while the run moves. The report is a different
/// reading of the same fact: one row per approval, with the tool, the
/// scope that was asked about, the decision, and the policy source that
/// produced it. Parsing the line back into those fields would make the
/// report depend on a wording it does not own, so the fact is kept
/// structured and the line is drawn from it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalFact {
    /// The tool the approval was about.
    pub tool: String,
    /// The scope the approval covered: the command, the path, the
    /// operation the operator was asked about.
    pub scope: String,
    /// The decision, in the gate's own words (`AllowedByAsk`).
    pub decision: String,
    /// The detail the gate recorded with the decision.
    pub detail: String,
}

/// One call's settled facts, as the run report reads them.
///
/// The transcript has one row per call — two calls to the same tool
/// are two rows — so the report's call rows are these, one per call.
/// The strip above the transcript is a *summary*: one row per tool,
/// which is the right shape for a glance and the wrong shape for a
/// record of what ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallRecord {
    /// The transcript row the call owns.
    pub row: usize,
    /// The tool's name.
    pub name: String,
    /// The call's arguments as the row shows them.
    pub arguments: String,
    /// How the call ended.
    pub status: ToolStatus,
    /// Why it failed, when it failed.
    pub reason: String,
    /// How long the call took, measured around the work.
    pub took: Option<Duration>,
}

/// One call the executor ran, as the view settles it.
///
/// Plain fields, no `cli` import: the view settles its own rows
/// from the facts the executor hands over, and the executor keeps its
/// own record. The optional row is the transcript row the call owns;
/// when the executor knows it, the settle cannot mistake one call for
/// another.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettleRecord {
    /// The transcript row the call owns, when the executor knows it.
    pub row: Option<usize>,
    /// The tool's name.
    pub name: String,
    /// Whether the call worked.
    pub ok: bool,
    /// Why it failed, when it failed.
    pub reason: String,
    /// How long the call took, measured around the work.
    pub took: Duration,
}

/// One call's settled result, as the run report reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResultFact {
    /// The call's own header: the tool's name and its arguments.
    pub header: String,
    /// The whole result the executor produced.
    pub text: String,
    /// The result's length in bytes.
    pub bytes: usize,
    /// How many lines the result has.
    pub lines: usize,
}

/// One call's settled result, kept beside the transcript row it
/// belongs to.
///
/// The row draws the result *collapsed* — a preview and a marker — so
/// the whole result has to be kept somewhere: the chord redraws the
/// row from it, and the line surface's reply is read from it.
/// One undone exchange, stashed for `/redo`: the cut tail with
/// the index it was cut from and the results that went with it.
/// View memory only — a reopened session has nothing to redo.
#[derive(Debug, Clone)]
struct UndoneExchange {
    /// Transcript index the tail starts at on restore.
    index: usize,
    /// The cut lines, oldest first.
    lines: Vec<ChatLine>,
    /// The cut rows' results, in row order.
    results: Vec<CallResult>,
}

/// Undone exchanges kept for redo. Thirty-two deep, like the
/// composer's undo and kill ring: deeper than any transcript's
/// archaeology.
const REDO_CAP: usize = 32;

#[derive(Debug, Clone)]
struct CallResult {
    /// The transcript row the result belongs to.
    row: usize,
    /// The call's own header: the tool's name and its arguments.
    header: String,
    /// The result the executor produced, whole.
    text: String,
    /// A hidden result is never previewed: collapsed, the row shows
    /// only its header and the expand marker. A provider failure's
    /// raw body uses this so no provider JSON leaks into the
    /// transcript; a call's output previews normally (`false`).
    hidden: bool,
}

/// One tool in the strip: the call's name, where it stands, and what
/// it acted on.
///
/// The **subject** is the call's subject in the operator's words — the
/// path, the command, the file. It is what the call *did*, and a name
/// alone does not say it: `bash/run` names a tool, not the command that
/// ran. The subject is empty when the caller does not know one (the
/// headless projection, a call whose arguments are not a shape this
/// surface reads), and a row without one says so rather than guessing.
///
/// One row per tool name, not per call: the strip is a summary of the
/// turn's tools, and the subject is the most recent call's. The
/// transcript carries each call's outcome in full, so the strip does
/// not have to be a log to be worth reading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolRow {
    pub name: String,
    pub status: ToolStatus,
    pub subject: String,
    /// Why the call failed, in the executor's own words.
    ///
    /// Empty for a call that did not fail. The reason is the difference
    /// between a row that says `failed` and a row that says `failed:
    /// path escapes the plugin root`, and the second one is the one an
    /// operator can act on.
    pub reason: String,
    /// How long the settled call took.
    ///
    /// None for a call that has not settled: a duration is a fact at
    /// settle time, so there is nothing to show before it, and a
    /// replayed row has none because the journal does not carry one.
    ///
    /// The fact is carried, not written: the renderer says it in the
    /// shape a duration is read, so the shape lives in one place.
    pub took: Option<Duration>,
}

/// What the run is doing right now.
///
/// This is the frame's one live line: the phase the run is in and the
/// subject it is acting on. It exists because the status strip cannot
/// carry it — the strip is capped to identity on purpose (see
/// [`StatusSnapshot::line_fit`]) — and an operator who cannot see the
/// run's state cannot tell a slow provider from a hung one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Activity {
    pub phase: ActivityPhase,
    /// The subject of the current step: the model while the provider
    /// answers, the call while a tool runs. `None` when the step has
    /// no subject to name.
    pub subject: Option<String>,
    /// The frame's clock: how many times the frame has been drawn
    /// since the run went live.
    ///
    /// The border's marker is read from it, so a frame that is
    /// working says so. A frame that is drawn only when the run has
    /// something to say cannot: a provider that takes ten seconds to
    /// answer looks exactly like a wedged one.
    pub clock: u64,
    /// How long the current phase has been running.
    ///
    /// This is the frame's own reading of the elapsed time, pushed in
    /// by the driver when the frame is drawn: the driver owns the
    /// clock, and the frame owns the reading. A duration read anywhere
    /// else would be a second reading of the same fact, free to
    /// disagree with the frame.
    ///
    /// It is zero while the phase is new, and it starts again with
    /// every phase: the question is how long *this* step has been
    /// running, not how long the run has.
    pub elapsed: std::time::Duration,
}

/// The phase a run is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivityPhase {
    /// The provider is answering.
    Streaming,
    /// A tool call is running.
    Running,
    /// The turn is settling: the provider has answered and the turn is
    /// being committed to the journal.
    Settling,
}

impl ActivityPhase {
    /// The word the row leads with.
    pub const fn word(self) -> &'static str {
        match self {
            Self::Streaming => "streaming",
            Self::Running => "running",
            Self::Settling => "settling",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Banner {
    Error(String),
    Cancelled(String),
}

/// The strip's second line: where the session is, what it is called,
/// and what the run has spent so far.
///
/// The identity line says *who* the session is talking to (trust,
/// policy, the live pair). This line says *where* it is and *what it
/// has cost*: the folder and its branch, the session's name, the
/// tokens billed so far, the cost so far, and the context's fill
/// against the model's window.
///
/// Every field drops out when its fact is unknown — an unknown fact
/// leaves no bare label behind — and the line drops whole fields
/// before it clips a word, the way the identity line does.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StripState {
    /// The folder the session is working in, `~`-shortened.
    pub folder: String,
    /// The git branch that folder is on, when it is a repository.
    pub branch: String,
    /// The session's own name, when it has one.
    pub session: String,
    /// Prompt tokens billed so far.
    pub tokens_in: u64,
    /// Completion tokens billed so far.
    pub tokens_out: u64,
    /// Cost billed so far, in micro-USD.
    pub cost_micro: u64,
    /// The tokens the model was last given: the context's own size.
    pub context_used: u64,
    /// The model's context window, when the catalog knows it.
    pub context_window: Option<u64>,
}

/// Context utilization rounded to the nearest tenth of a percent.
pub fn context_percent_tenths(used: u64, window: u64) -> Option<u128> {
    let window = u128::from(std::num::NonZeroU64::new(window)?.get());
    Some((u128::from(used) * 1000 + window / 2) / window)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextLevel {
    Normal,
    Warning,
    Critical,
}

impl ContextLevel {
    pub fn from_percent_tenths(tenths: u128) -> Self {
        match tenths {
            901.. => Self::Critical,
            701..=900 => Self::Warning,
            _ => Self::Normal,
        }
    }
}

impl StripState {
    /// True when the state line has no fact to say.
    pub fn is_empty(&self) -> bool {
        self.ranked_fields().is_empty()
    }

    /// The state line's fields in display order, each with the rank
    /// that says how long it survives a narrow strip.
    ///
    /// The display order is the reference implementation's: where it
    /// is, what it is called, then what it has spent. The ranks are
    /// the drop order — the spend goes first, because a narrow strip
    /// should still say *where* it is.
    fn ranked_fields(&self) -> Vec<(u8, String)> {
        let mut fields: Vec<(u8, String)> = Vec::new();
        if !self.folder.is_empty() {
            fields.push((5, self.folder.clone()));
        }
        if !self.branch.is_empty() {
            fields.push((4, format!("({})", self.branch)));
        }
        if !self.session.is_empty() {
            fields.push((3, self.session.clone()));
        }
        if let Some(tokens) = token_pair(self.tokens_in, self.tokens_out) {
            fields.push((2, tokens));
        }
        if self.cost_micro > 0 {
            fields.push((1, format_dollars(self.cost_micro)));
        }
        if let Some(gauge) = self.gauge() {
            fields.push((0, gauge));
        }
        fields
    }

    /// The state line's wording, whole: what `/status` and the export
    /// print alongside the identity line.
    pub fn line(&self) -> String {
        self.ranked_fields()
            .iter()
            .map(|(_, text)| text.clone())
            .collect::<Vec<_>>()
            .join(" · ")
    }

    /// The state line at `width`: whole fields drop, in rank order,
    /// before anything clips.
    pub fn line_fit(&self, width: usize) -> String {
        self.line_fit_with_context(width).0
    }

    /// Fitted line and the byte offset and level of any retained context gauge.
    pub fn line_fit_with_context(&self, width: usize) -> (String, Option<(usize, ContextLevel)>) {
        let fields = self.ranked_fields();
        if fields.is_empty() {
            return (String::new(), None);
        }
        let keep = vec![true; fields.len()];
        let (line, keep) = fit_fields(&fields, keep, width);
        // The folder is the last field to go: when it is alone and
        // still too wide, shorten from the head so its tail stays visible.
        if fields[0].0 == 5 && line == fields[0].1 && display_width(&line) > width {
            return (shorten_folder(&fields[0].1, width), None);
        }
        let gauge = fields.last().filter(|(rank, _)| *rank == 0);
        let context = gauge
            .zip(self.context_tenths())
            .and_then(|((_, gauge), tenths)| {
                keep.last().copied().unwrap_or(false).then(|| {
                    (
                        line.len() - gauge.len(),
                        ContextLevel::from_percent_tenths(tenths),
                    )
                })
            });
        (line, context)
    }

    fn context_tenths(&self) -> Option<u128> {
        context_percent_tenths(self.context_used, self.context_window?)
    }

    /// The context fill and its model window. Omitted for an unknown window.
    fn gauge(&self) -> Option<String> {
        let window = self.context_window?;
        let tenths = self.context_tenths()?;
        Some(format!(
            "{}.{}%/{}",
            tenths / 10,
            tenths % 10,
            format_tokens(window)
        ))
    }
}

/// The tokens billed so far, in the reference implementation's shapes:
/// `↑` for what went in, `↓` for what came back, and no arrow at all
/// for a side that billed nothing.
fn token_pair(tokens_in: u64, tokens_out: u64) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    if tokens_in > 0 {
        parts.push(format!("↑{}", format_tokens(tokens_in)));
    }
    if tokens_out > 0 {
        parts.push(format!("↓{}", format_tokens(tokens_out)));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" "))
    }
}

/// A token count in the reference implementation's wording: whole
/// numbers below a thousand, one decimal below ten thousand, whole
/// thousands below a million, and so on up to millions.
fn format_tokens(tokens: u64) -> String {
    if tokens < 1_000 {
        return tokens.to_string();
    }
    if tokens < 10_000 {
        return format!("{:.1}k", tokens as f64 / 1_000.0);
    }
    if tokens < 1_000_000 {
        return format!("{}k", tokens / 1_000);
    }
    if tokens < 10_000_000 {
        return format!("{:.1}M", tokens as f64 / 1_000_000.0);
    }
    format!("{}M", tokens / 1_000_000)
}

/// Micro-USD in dollars, to three decimals: the reference
/// implementation's precision, and the same unit. Shared with the
/// spend-cap refusals so every dollar figure in the product reads
/// the same.
pub fn format_dollars(cost_micro: u64) -> String {
    format!("${:.3}", cost_micro as f64 / 1_000_000.0)
}

/// A path that fits `width`, shortened from the head: a path's tail
/// names the project, and its head is the part the operator knows.
///
/// A dropped head is marked with an ellipsis rather than dropped
/// silently — `Dev/wisp` reads as a different path than `…/wisp` does.
fn shorten_folder(folder: &str, width: usize) -> String {
    if display_width(folder) <= width {
        return folder.to_string();
    }
    let mut tail = folder;
    loop {
        let Some((_head, rest)) = tail.split_once('/') else {
            // The last segment: there is nothing left to drop.
            return tail.to_string();
        };
        tail = rest;
        let candidate = format!("…/{tail}");
        if display_width(&candidate) <= width {
            return candidate;
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StatusSnapshot {
    pub loadout: String,
    pub provider: String,
    pub model: String,
    /// Thinking level name, empty when off. Empty renders no field,
    /// so a session that never thought reads exactly as before.
    pub thinking: String,
    pub trust: String,
    pub policy: String,
    pub phase: String,
    pub status: String,
    pub hints: String,
    /// The strip's second line: where the session is and what it has
    /// spent.
    pub state: StripState,
}

impl StatusSnapshot {
    /// The strip's wording, shared by the on-screen strip, `/status`,
    /// and the export: one source so the three can never disagree.
    /// Segments group with `·` (pi-footer parity): the loadout leads,
    /// the live pair fuses as `provider/model` the way the transcript
    /// already names it, and phase/status fuse into one state word.
    /// Empty fields drop out rather than printing bare labels.
    pub fn line(&self) -> String {
        self.ranked_fields()
            .iter()
            .map(|(_, text)| text.clone())
            .collect::<Vec<_>>()
            .join(" · ")
    }

    /// Fields in display order with keep ranks: the live pair leads
    /// the *drop* order (kept longest) and is rendered **rightmost**,
    /// the way pi puts the model at the right edge of its footer — the
    /// one field an operator must always see. Policy outranks the
    /// identity details after that (Allow-vs-Ask is safety state),
    /// then trust and liveness; loadout and static help rank lowest
    /// because they change least. The live pair is pushed last so
    /// display order puts it rightmost, and ranked highest so the fit
    /// never drops it before everything else. Hints are a field too,
    /// ranked lowest, so one writer serves both `line` and `line_fit`
    /// and the two can only ever differ by dropped fields, never by
    /// wording.
    fn ranked_fields(&self) -> Vec<(u8, String)> {
        let mut fields: Vec<(u8, String)> = Vec::new();
        if !self.loadout.is_empty() {
            fields.push((2, format!("loadout {}", self.loadout)));
        }
        if !self.trust.is_empty() {
            fields.push((3, format!("trust {}", self.trust)));
        }
        if !self.policy.is_empty() {
            fields.push((4, format!("policy {}", self.policy)));
        }
        let state = match (self.phase.is_empty(), self.status.is_empty()) {
            (false, false) => format!("{} {}", self.phase, self.status),
            (false, true) => self.phase.clone(),
            (true, false) => self.status.clone(),
            (true, true) => String::new(),
        };
        if !state.is_empty() {
            fields.push((1, state));
        }
        if !self.hints.is_empty() {
            fields.push((0, self.hints.clone()));
        }
        let pair = match (self.provider.is_empty(), self.model.is_empty()) {
            (false, false) => format!("{}/{}", self.provider, self.model),
            (false, true) => self.provider.clone(),
            (true, false) => self.model.clone(),
            (true, true) => String::new(),
        };
        if !pair.is_empty() {
            fields.push((6, pair));
        }
        // Ranked with the pair it qualifies: dropped before the
        // pair, after everything else.
        if !self.thinking.is_empty() {
            fields.push((5, format!("thinking {}", self.thinking)));
        }
        fields
    }

    /// Width-aware strip for the on-screen bottom row: the priority
    /// subset (`model` rightmost, then `policy`, then `trust`),
    /// dropping `loadout` / phase / `hints` first — and dropping
    /// `trust` then `policy` if even the cap would clip, so the
    /// single highest-ranked survivor — the live pair — is the
    /// last field standing. Headless and logged surfaces keep the
    /// full `line`; the cap is only the on-screen bottom row, and
    /// it never becomes a long wall regardless of terminal width.
    pub fn line_fit(&self, width: usize) -> String {
        let fields = self.ranked_fields();
        // Pre-keep only the cap fields (model, policy, trust) and
        // drop everything else regardless of width — that is what
        // makes the strip *capped*, not just width-fit: the loadout
        // and the phase word are facts of record on `/status`, the
        // hints are keybinds the first paint already advertises, and
        // putting any of them in the strip would be the same "wall
        // of status text" the operator reported.
        let keep: Vec<bool> = fields.iter().map(|(_, text)| is_cap_field(text)).collect();
        // Within the cap, drop the lowest-rank kept field, then
        // re-check fit, until the survivors fit or only the live
        // pair remains. The cap's ranks are trust(3) -> policy(4) ->
        // pair(6), so the rank order and the display order are the
        // same order: the pair is the last field standing.
        fit_fields(&fields, keep, width).0
    }
}

/// The fitted line: the kept fields, joined with `·`, with whole
/// fields dropped — lowest rank first — until the survivors fit.
///
/// One writer serves both of the strip's lines: the identity line and
/// the state line differ only in which fields they carry and in their
/// ranks, never in how a width turns into a line. A field is never
/// clipped: a line that cannot fit drops a field instead, and the
/// lone survivor prints whole (identity outranks brevity).
fn fit_fields(fields: &[(u8, String)], mut keep: Vec<bool>, width: usize) -> (String, Vec<bool>) {
    loop {
        let line = fields
            .iter()
            .enumerate()
            .filter(|(index, _)| keep[*index])
            .map(|(_, (_, text))| text.clone())
            .collect::<Vec<_>>()
            .join(" · ");
        if display_width(&line) <= width {
            return (line, keep);
        }
        if keep.iter().filter(|kept| **kept).count() <= 1 {
            return (line, keep);
        }
        // The lowest rank is the first to go.
        let Some(index) = keep
            .iter()
            .enumerate()
            .filter(|(_, kept)| **kept)
            .min_by_key(|(index, _)| fields[*index].0)
            .map(|(index, _)| index)
        else {
            return (line, keep);
        };
        keep[index] = false;
    }
}

/// Display width of one Unicode code point in terminal columns.
///
/// `frontend` does not depend on `unicode-width` (only `core`),
/// so the column count is computed locally against the UAX-11 East
/// Asian Wide + Fullwidth
/// ranges the audit names. The set covers CJK Unified Ideographs
/// (U+4E00–U+9FFF) and the common extension blocks, Hangul Jamo +
/// Syllables, Hiragana, Katakana, CJK Compatibility Ideographs,
/// Fullwidth Forms, and the common emoji blocks. It is not the full
/// UAX-11 table (the real table also tags some uncommon scripts and
/// legacy blocks East Asian Wide that this subset omits), and a
/// future audit that runs into one of those should swap this for
/// `unicode-width`. The audit's reachable trigger — a provider name
/// or model id containing a CJK ideograph — is covered, and the
/// regression test pins the exact set.
fn char_width(c: char) -> usize {
    let cp = c as u32;
    if is_wide(cp) {
        2
    } else {
        1
    }
}

fn is_wide(cp: u32) -> bool {
    matches!(cp,
        0x1100..=0x115F |   // Hangul Jamo
        0x2329..=0x232A |   // Angle / corner brackets
        0x2E80..=0x303E |   // CJK Radicals .. CJK Symbols
        0x3041..=0x33FF |   // Hiragana .. CJK Compat
        0x3400..=0x4DBF |   // CJK Ext A
        0x4E00..=0x9FFF |   // CJK Unified (the main block)
        0xA000..=0xA4CF |   // Yi
        0xAC00..=0xD7A3 |   // Hangul Syllables
        0xF900..=0xFAFF |   // CJK Compat Ideographs
        0xFE30..=0xFE4F |   // CJK Compat Forms
        0xFF00..=0xFF60 |   // Fullwidth Forms
        0xFFE0..=0xFFE6 |   // Fullwidth Signs
        0x1F300..=0x1F64F | // Misc Symbols & Pictographs .. Emoticons
        0x1F900..=0x1F9FF | // Supplemental symbols & pictographs
        0x20000..=0x2FFFD | // CJK Ext B–F + Compat
        0x30000..=0x3FFFD) // CJK Ext G
}

/// Display width of a string in terminal columns. Wide code points
/// count as two, narrow as one — the column count the line editor
/// and the paint board share, so measuring and drawing agree on
/// what "fits" means.
///
/// Public because the plain line editor measures the same thing: a
/// caret placed by character count lands in the wrong cell as soon
/// as the line holds a wide glyph, and the editor and the board have
/// to agree on what a column is.
pub fn display_width(text: &str) -> usize {
    text.chars().map(char_width).sum()
}

/// True when the rendered field text belongs on the bottom strip —
/// the cap is `model` (rightmost), `policy`, `trust`. The label
/// prefix (`policy `, `trust `) is part of the text, so the check
/// looks for the first word. `loadout` and the phase/state word are
/// NOT cap fields; the hints line starts with `/help` and is also
/// NOT a cap field (a slash at the start of the first word is a
/// keybind, not the live pair, which renders `provider/model` with
/// no leading slash). They live on `/status` and the first paint
/// respectively, and a strip that included them is the wall the
/// operator reported as broken.
fn is_cap_field(text: &str) -> bool {
    let first = text.split_whitespace().next().unwrap_or("");
    // The three cap fields: `policy <word>`, `trust <word>`, and
    // the live pair `provider/model` (no whitespace, contains '/').
    // Hints lines start with `/help` and are excluded by the
    // `no whitespace` check (they always contain a space).
    matches!(first, "policy" | "trust")
        || (text.contains('/') && !text.split_whitespace().nth(1).is_some())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionPrompt {
    pub tool: String,
    pub detail: String,
    /// Whether answering `y` grants for the session (tool calls) or
    /// answers once (imports): the prompt states the scope, so the
    /// operator never mistakes a session grant for a single call.
    pub session_grant: bool,
    /// Whether the tool is in the destructive set: the prompt marks
    /// the risk at decision time, not after.
    pub destructive: bool,
}

impl PermissionPrompt {
    pub fn ask(&self) -> String {
        // The scope lives on the `y` side because the answers differ:
        // `y` grants for the session, `n` refuses once. The old
        // `allow {tool} {detail}?` shape survives as the tail, so the
        // detail stays verbatim and existing readers keep their anchor.
        let scope = if self.session_grant {
            "y allow for this session / n deny"
        } else {
            "y allow once / n deny"
        };
        let risk = if self.destructive {
            " [destructive]"
        } else {
            ""
        };
        format!("{scope}: allow {} {}?{risk}", self.tool, self.detail)
    }
}

/// One parked `ask_question` prompt: the question, optional choices,
/// and the draft answer the operator is typing. The composer draft is
/// untouched while this prompt owns the keyboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuestionPrompt {
    pub question: String,
    pub options: Vec<(String, String)>,
    pub draft: String,
}

impl QuestionPrompt {
    pub fn ask(&self) -> String {
        let mut text = self.question.clone();
        for (label, description) in &self.options {
            text.push_str("\n- ");
            text.push_str(label);
            text.push_str(" — ");
            text.push_str(description);
        }
        text.push_str("\nanswer: ");
        text.push_str(&self.draft);
        text
    }
}

/// What the last composer edit was: consecutive kills
/// accumulate into one ring entry, and yank-pop only follows a
/// yank. The line editor's chain, kept identical here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LastEdit {
    Other,
    Type,
    Kill,
    Yank,
}

/// Undo snapshots and kill-ring entries kept per composer. The
/// line editor bounds both at thirty-two — deeper than any
/// draft's archaeology — and this surface keeps the same caps
/// so the two agree on what survives.
const UNDO_CAP: usize = 32;
const KILL_RING_CAP: usize = 32;

/// Artwork for the fullscreen welcome screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Welcome {
    Classic,
    Dusk,
}

impl Welcome {
    pub fn name(self) -> &'static str {
        match self {
            Self::Classic => "classic",
            Self::Dusk => "dusk",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        [Self::Classic, Self::Dusk]
            .into_iter()
            .find(|art| art.name() == name)
    }
}

/// The daemon-owned, presentation-neutral view state.
#[derive(Debug)]
pub struct SessionView {
    lines: Vec<ChatLine>,
    /// The greeting a fresh session opens with, if it opened with one.
    ///
    /// It is not a transcript line: a greeting is not something the
    /// operator said and the journal does not carry it. The renderer
    /// draws it as the oldest content of the frame, so it scrolls away
    /// with the conversation instead of standing over it.
    start: Option<StartBlock>,
    tools: Vec<ToolRow>,
    /// The settled results of the calls in the transcript.
    ///
    /// One entry per call that settled with output, in the order the
    /// calls happened. The transcript row carries the drawn text — the
    /// preview and its marker, or the whole result — and this keeps
    /// the whole result, so the chord can redraw the row either way
    /// without asking the executor again.
    results: Vec<CallResult>,
    /// Undone exchanges, newest last, for `/redo`. A new user line
    /// clears the stack: redo never resurrects a turn the
    /// transcript moved past.
    redo: Vec<UndoneExchange>,
    /// One record per call, in the order the calls happened.
    ///
    /// The strip holds one row per *tool*; this holds one per *call*,
    /// which is the granularity the transcript has and the granularity
    /// a report of what ran needs.
    calls: Vec<CallRecord>,
    /// The approvals the gate decided, in the order it decided them.
    ///
    /// Kept beside the transcript rather than parsed out of it: the
    /// report reads one row per approval, and a report that had to
    /// recognise a line's wording to find the fact would break the
    /// moment the wording changed.
    approvals: Vec<ApprovalFact>,
    /// Whether the results are drawn expanded.
    ///
    /// One flag for every result, like the reference implementation's
    /// single `toolOutputExpanded`: an operator reads a turn, and the
    /// collapsed and expanded readings of the same turn differ
    /// everywhere or nowhere, not row by row.
    results_expanded: bool,
    /// What the run is doing right now, if a run is live.
    ///
    /// `None` when the surface is idle: the row is the run's state,
    /// and there is no state to show when nothing is running.
    activity: Option<Activity>,
    /// The operator's own messages waiting for the running turn.
    ///
    /// They are **view state, not journal state**: the journal records
    /// what was said, not what is pending. A message that is waiting has
    /// not reached the model yet, so a row that showed it as part of the
    /// conversation would be a row the journal cannot prove.
    ///
    /// The row above the composer is where they are shown, because they
    /// are the operator's words waiting for their own turn, and the
    /// operator's eye is at the composer.
    queued: Vec<String>,
    banner: Option<Banner>,
    permission: Option<PermissionPrompt>,
    question: Option<QuestionPrompt>,
    status: Option<StatusSnapshot>,
    input: String,
    cursor: usize,
    /// A masked secret prompt (`/login` key entry): keystrokes
    /// accumulate here, never in the draft — so the key is never
    /// journaled, recalled, completed, or drawn as text. The buffer
    /// is dropped on every exit path (submit, cancel, quit).
    masked: Option<MaskedPrompt>,
    /// Attached images, in attach order: what the transcript's
    /// image rows draw from. Bytes stay out of here — the driver
    /// reads them from the stored asset at transmit time, so a
    /// session with many pictures costs rows, not megabytes, in
    /// the view.
    images: Vec<ViewImage>,
    /// Next image id. Starts at one: zero means "no id" on the
    /// wire the driver speaks.
    next_image_id: u32,
    /// Whether the terminal draws images inline. The driver sets
    /// this once from what it detected; the renderer draws the
    /// compact row plus a placement when true, the detail row
    /// alone when false. Off by default: an escape a terminal
    /// does not speak is garbage on its screen.
    inline_images: bool,
    clipboard_image_staged: bool,
    /// Emacs-style kill ring: killed text, newest last, capped.
    /// Consecutive kills accumulate into one entry (backward
    /// kills prepend, forward kills append); anything else starts
    /// a new entry. The line editor's ring, kept identical here.
    kill_ring: Vec<String>,
    /// What the last composer edit was: consecutive kills
    /// accumulate, and yank-pop only follows a yank.
    last_edit: LastEdit,
    /// Characters inserted by the last yank or yank-pop, so a
    /// yank-pop knows what to replace.
    yanked: usize,
    /// Snapshot undo: draft plus caret before each mutation run,
    /// capped. Cleared on submit — undo is per-line, while the
    /// ring survives it.
    undo: Vec<(String, usize)>,
    palette: CommandPalette,
    /// The transcript search overlay (Ctrl+Shift+F).
    search: SearchState,
    /// Rows the operator has scrolled up from the bottom. Zero is
    /// "stuck to the newest output".
    scroll: u16,
    /// The centered start hero, shown while the session is at rest
    /// (fresh or just restored). Any transcript addition or scroll
    /// dismisses it, revealing the conversation.
    hero: bool,
    pub welcome: Welcome,
    /// Rows the transcript region last had, which is what a page is.
    viewport: u16,
    /// Columns the transcript region last had: the width the row
    /// counts are keyed by, so a search hit can be scrolled to without
    /// the renderer being asked again.
    viewport_width: u16,
    /// How far up the history actually reaches, in rows: what the last
    /// frame's transcript had above the window.
    ///
    /// The view cannot wrap text — that is the renderer's engine, and
    /// the renderer is the only place the widths are known — so it is
    /// told, next to the viewport height it is already told, by the same
    /// call. That number is what makes the scroll offsets real: `Home`
    /// is this many rows up, not a sentinel that only the renderer can
    /// interpret, so one `Down` from the top is one row down instead of
    /// 65 534 presses away from it.
    max_scroll: u16,
    /// A navigation letter waiting to find out whether it is repeated.
    pending: Option<char>,
    /// How many rows each transcript line occupies, per width.
    row_counts: RowCounts,
    /// The diff of the edits this session has proposed, if it is open.
    diff: DiffView,
    changes: DiffView,
    /// The command reference, if it is open.
    help: HelpView,
    /// Submitted operator lines, oldest first, newest last.
    ///
    /// Only lines typed into the composer and submitted with Enter
    /// land here. A slash command is a dispatch, not a recall
    /// candidate: `/quit` is in the palette, and pressing Up over a
    /// history of commands to fetch a command is a slower way to
    /// reach the thing the palette already sorts.
    history: Vec<String>,
    /// Where the composer stands in [`Self::history`].
    ///
    /// `None` is "editing the draft", which is where every other key
    /// leaves the composer. `Some(index)` is "showing a history
    /// entry", where the draft belongs to that entry and the
    /// operator's own text is stashed in [`Self::history_draft`]
    /// until they browse back down to it. A cursor rather than
    /// "the last-pressed direction", because the answer to "what
    /// does Down show" has to be derivable without re-walking the
    /// history from the top.
    history_cursor: Option<usize>,
    /// The draft the operator was composing before they browsed up
    /// into history, kept so Down can restore it rather than
    /// replacing their own words with the newest entry they merely
    /// walked past.
    history_draft: Option<String>,
    /// The completion popup: what the token the caret is in can
    /// become, and which of those the operator has picked.
    completion: CompletionPopup,
    /// How many rows the completion list shows at once.
    ///
    /// A setting, not a constant: the operator's own taste, carried in
    /// the view so every renderer draws the same height. Clamped to
    /// 3–20 when it is set, so the list is always drawable.
    completion_rows: usize,
    /// Compatibility state for whether a `/` typed on an empty
    /// composer opens the former fullscreen command palette instead of
    /// being typed. The active line editor types `/` and shows
    /// suggestions below the prompt; no fullscreen consumer is shipped.
    palette_on_slash: bool,
}

/// How many rows the transcript's lines occupy, per width.
///
/// The renderer wraps text, so it is the only place that can answer this;
/// the view holds the numbers it is told, exactly as it already holds
/// `viewport` and `max_scroll`. A width is the key because that is the
/// one input the count depends on, and holding it per width means a
/// resize back to a previous width is a lookup rather than a re-wrap of
/// the whole session.
///
/// The counts are **per line**, not one total, and that is the whole
/// point. Drawing a window near the top of a long session has to find
/// which lines fall inside it, and doing that by counting each line as
/// it walks past would wrap — and allocate a cleaned copy of — every line
/// in the session, on every frame. With the counts here, the walk is
/// arithmetic and the only lines whose text is touched are the ones the
/// window actually shows.
///
/// Each entry also keeps **its own** watermark: the lowest line index
/// whose change it has not yet absorbed. That has to be per entry and not
/// one number on the view, because re-counting a width absorbs only that
/// width's pending changes. A single shared watermark is consumed by
/// whichever width revalidates first, and every other width then reads
/// "nothing changed" and re-stamps its stale counts as fresh — a scroll
/// bound that silently stops describing the session.
#[derive(Debug, Default)]
pub struct RowCounts {
    /// One entry per width seen, least recently used last. A terminal has
    /// one width; a drag-resize produces a bounded handful of others.
    entries: Vec<RowCount>,
}

/// The rows of one width.
#[derive(Debug)]
struct RowCount {
    width: u16,
    /// Rows per line, indexed as the transcript's lines are. `rows[i]` is
    /// meaningful only for `i < valid`.
    rows: Vec<u16>,
    /// How many leading lines are known good. A streamed answer changes
    /// only its last line, so this tracks the counts as the answer grows
    /// instead of dropping to zero on every chunk.
    valid: usize,
    /// The lowest line index changed since this entry last absorbed the
    /// changes, or `usize::MAX` when it has absorbed them all — which is
    /// exactly the condition under which the entry is entirely fresh.
    pending: usize,
    /// Bumped when the entry is read or written, so the least recently
    /// used one can be the one evicted.
    used: u64,
}

impl RowCounts {
    /// Records that line `from` changed, for every width that has not yet
    /// absorbed it.
    ///
    /// Called at the point the transcript is mutated rather than being
    /// read back later, because the information is about which lines
    /// moved — not about when anyone looked.
    pub(crate) fn note_changed(&mut self, from: usize) {
        for entry in &mut self.entries {
            entry.pending = entry.pending.min(from);
        }
    }

    /// The counts for `width`, if any were taken.
    pub fn for_width(&self, width: u16) -> Option<(usize, &[u16], usize)> {
        self.entries
            .iter()
            .find(|entry| entry.width == width)
            .map(|entry| (entry.valid, entry.rows.as_slice(), entry.pending))
    }

    /// The total rows for `width`, but only if nothing is pending.
    ///
    /// "Nothing pending" is the whole freshness test. There is no separate
    /// revision to keep in step: an entry is stale exactly when some line
    /// has changed since it last absorbed them.
    pub fn total(&self, width: u16) -> Option<u16> {
        let entry = self.entries.iter().find(|entry| entry.width == width)?;
        (entry.pending == usize::MAX).then(|| saturating_sum(&entry.rows))
    }

    /// Moves the counts for `width` out, for a caller that has to hold
    /// them while it also reads the transcript.
    ///
    /// The view cannot lend out its counts and its lines at once, and a
    /// caller that re-counts needs both.
    pub fn take(&mut self, width: u16) -> Option<(usize, Vec<u16>, usize)> {
        let index = self.entries.iter().position(|entry| entry.width == width)?;
        let entry = self.entries.remove(index);
        Some((entry.valid, entry.rows, entry.pending))
    }

    /// Records counts for `width`, which by construction have absorbed
    /// every change noted so far.
    pub fn set(&mut self, width: u16, rows: Vec<u16>, valid: usize) {
        // The stamp is one past the highest in use, so it is derived
        // rather than kept as a field that could drift from the entries.
        let used = self
            .entries
            .iter()
            .map(|entry| entry.used)
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        self.entries.retain(|entry| entry.width != width);
        self.entries.push(RowCount {
            width,
            rows,
            valid,
            pending: usize::MAX,
            used,
        });
        // A drag-resize can visit more widths than any terminal is
        // really using, and each entry costs a vector as long as the
        // transcript. Bounded, least recently used first.
        const WIDTHS_KEPT: usize = 8;
        while self.entries.len() > WIDTHS_KEPT {
            let oldest = self
                .entries
                .iter()
                .enumerate()
                .min_by_key(|(_, entry)| entry.used)
                .map(|(index, _)| index)
                .expect("a non-empty vector has a minimum");
            self.entries.remove(oldest);
        }
    }

    /// How many widths are held.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Appends `text` to the export with everything a terminal would have
/// acted on removed.
///
/// The export is what the operator pastes somewhere else, and "somewhere
/// else" includes a shell. A transcript is assembled from what a plugin or
/// a model wrote on a pipe — and subprocess plugins run with the user's own
/// authority, so a stray `\e[2J` or an OSC title is not a hypothetical
/// input, it is an input the contract already accepts. Pasting one back
/// into a terminal clears it or retitles it; pasting one into a command line
/// puts bytes there that the shell will treat as themselves.
///
/// So the removal is part of what "plain" means, and it is done here,
/// once, rather than trusted from every producer. Two things are dropped:
///
/// * **Control bytes** other than newline and tab. Newline is the export's
///   own line structure and tab is horizontal space a model may well have
///   meant. Everything else below `0x20`, plus `0x7f`, is terminal
///   machinery and never text.
/// * **Escape sequences**, and this has to consume the whole sequence.
///   Removing the `\e` alone would leave `[2J` behind as literal text, so
///   a clear-screen would arrive at the paste target as four visible
///   characters instead of one invisible one.
///
/// Everything else is copied byte for byte, including the markdown source:
/// the export is what was said, not what the terminal drew from it.
fn push_plain(out: &mut String, text: &str) {
    let mut rest = text;
    while let Some((at, character)) = rest.char_indices().find(|(_, c)| is_dropped(*c)) {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        rest = match character {
            // An escape swallows its whole sequence; a bare control byte
            // is just itself.
            '\u{1b}' => after_escape(rest),
            other => rest.get(other.len_utf8()..).unwrap_or(""),
        };
    }
    out.push_str(rest);
}

/// Whether the export drops this character.
///
/// Newline and tab are kept: newline is the export's own line structure and
/// tab is horizontal space a model may well have meant. Everything else that
/// is control is terminal machinery, and an escape is always dropped.
fn is_dropped(character: char) -> bool {
    match character {
        '\u{1b}' | '\u{7f}' => true,
        '\n' | '\t' => false,
        other => other.is_control(),
    }
}

/// The text following `text`'s leading escape sequence.
///
/// A length that is not a char boundary must never be used to slice: `ESC`
/// followed by one ASCII byte and then a two-byte character lands in the
/// middle of that character, and slicing there is either a panic or — with
/// a `get(..).unwrap_or("")` — the silent loss of everything after it. An
/// exported transcript that quietly ends mid-sentence is the worst outcome
/// this function can have, so the fallback drops the `ESC` alone and keeps
/// the rest. A dangling escape costs one byte of the text; it does not
/// cost the text.
fn after_escape(text: &str) -> &str {
    let length = escape_len(text);
    match text.get(length..) {
        // `length` is never 0: an escape is at least the `ESC` itself, and
        // a zero-length slice would spin this loop forever.
        Some(rest) if length >= 1 => rest,
        _ => text.get(1..).unwrap_or(""),
    }
}

/// How many bytes of `text` the escape sequence at its start occupies.
///
/// An escape sequence is at least two bytes, and the sequence after a CSI
/// or an OSC introducer runs to its own terminator rather than to a fixed
/// length, so this cannot be a constant.
fn escape_len(text: &str) -> usize {
    let bytes = text.as_bytes();
    let Some(introducer) = bytes.get(1).copied() else {
        // A lone ESC at the end of the text.
        return 1;
    };
    // Every sequence byte in ECMA-48 is 7-bit. A byte of 0x80 or above is
    // the start of a UTF-8 character, so it is text the model wrote
    // immediately after a dangling escape rather than a sequence
    // parameter — and consuming it would drop the character.
    if introducer >= 0x80 {
        return 1;
    }
    match introducer {
        // CSI: parameter and intermediate bytes, then a final byte.
        b'[' => bytes[2..]
            .iter()
            .position(|byte| (0x40..=0x7e).contains(byte))
            .map_or(bytes.len(), |at| at + 3),
        // OSC and the string-terminated families: run to BEL, or to the
        // ST that closes them.
        b']' | b'P' | b'X' | b'^' | b'_' => {
            let mut at = 2;
            while at < bytes.len() {
                match bytes[at] {
                    0x07 => return at + 1,
                    0x1b if bytes.get(at + 1) == Some(&b'\\') => return at + 2,
                    _ => at += 1,
                }
            }
            bytes.len()
        }
        // An escape with intermediate bytes, as in `ESC ( B`: ESC, then
        // zero or more of 0x20..=0x2f, then one final byte in
        // 0x30..=0x7e. Without the intermediate rule `ESC ( B` is read as
        // two bytes and its final letter is exported as text.
        _ if (0x20..=0x2f).contains(&introducer) => bytes[2..]
            .iter()
            .position(|byte| (0x30..=0x7e).contains(byte))
            .map_or(bytes.len(), |at| at + 3),
        // Anything else is ESC followed by its final byte.
        _ => 2,
    }
}

/// Rows summed without overflowing: a transcript longer than a frame
/// cannot scroll further in any case, and an offset is a `u16`.
fn saturating_sum(rows: &[u16]) -> u16 {
    rows.iter()
        .fold(0u16, |total, rows| total.saturating_add(*rows))
        .max(1)
}

/// A fresh view: no transcript, no history, and no row counts.
impl Default for SessionView {
    fn default() -> Self {
        Self {
            lines: Vec::new(),
            start: None,
            tools: Vec::new(),
            results: Vec::new(),
            redo: Vec::new(),
            calls: Vec::new(),
            approvals: Vec::new(),
            results_expanded: false,
            activity: None,
            queued: Vec::new(),
            banner: None,
            permission: None,
            question: None,
            status: None,
            input: String::new(),
            cursor: 0,
            masked: None,
            images: Vec::new(),
            next_image_id: 1,
            inline_images: false,
            clipboard_image_staged: false,
            kill_ring: Vec::new(),
            last_edit: LastEdit::Other,
            yanked: 0,
            undo: Vec::new(),
            palette: CommandPalette::default(),
            search: SearchState::default(),
            scroll: 0,
            hero: false,
            welcome: Welcome::Classic,
            viewport: 0,
            viewport_width: 0,
            max_scroll: 0,
            pending: None,
            row_counts: RowCounts::default(),
            diff: DiffView::default(),
            changes: DiffView::default(),
            help: HelpView::default(),
            history: Vec::new(),
            history_cursor: None,
            history_draft: None,
            completion: CompletionPopup::default(),
            completion_rows: DEFAULT_COMPLETION_ROWS,
            palette_on_slash: true,
        }
    }
}

impl SessionView {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_palette_commands(&mut self, commands: Vec<PaletteCommand>) {
        self.palette.set_commands(commands);
    }

    pub fn open_palette(&mut self) {
        self.palette.open();
    }
    pub fn close_palette(&mut self) {
        self.palette.close();
    }
    pub fn palette_is_open(&self) -> bool {
        self.palette.is_open()
    }
    pub fn palette_query(&self) -> &str {
        self.palette.query()
    }
    pub fn palette(&self) -> &CommandPalette {
        &self.palette
    }
    pub fn palette_mut(&mut self) -> &mut CommandPalette {
        &mut self.palette
    }
    pub fn palette_selected(&self) -> Option<&PaletteCommand> {
        self.palette.selected()
    }

    /// The candidates for the token the caret is in, best first.
    pub fn completion_candidates(&self) -> &[CompletionCandidate] {
        &self.completion.candidates
    }

    /// How many rows the completion list shows at once.
    pub fn completion_rows(&self) -> usize {
        self.completion_rows
    }

    /// Sets how many rows the completion list shows at once.
    ///
    /// The value is clamped: a list that promises more rows than the
    /// surface can draw is a list that covers the transcript, and one
    /// that promises fewer than three is a sliver. A setting the
    /// operator wrote is a wish; the surface gets the last word.
    pub fn set_completion_rows(&mut self, rows: usize) {
        self.completion_rows = clamp_completion_rows(rows);
    }

    /// Whether the completion popup has anything to show.
    pub fn completion_is_open(&self) -> bool {
        !self.completion.candidates.is_empty() || self.completion.no_match.is_some()
    }

    /// Whether the popup is open because nothing matched.
    ///
    /// The two are different answers: a list of candidates is a list
    /// to pick from, and a list that matched nothing is a fact about
    /// what the operator typed.
    pub fn completion_is_no_match(&self) -> bool {
        self.completion.no_match.is_some()
    }

    pub fn completion_no_match_label(&self) -> Option<&'static str> {
        self.completion.no_match
    }

    /// The candidate the operator has picked.
    pub fn completion_selected(&self) -> Option<&CompletionCandidate> {
        self.completion.candidates.get(self.completion.selected)
    }

    /// The index of the picked candidate, in the candidate list.
    pub fn completion_selected_index(&self) -> usize {
        self.completion.selected
    }

    /// Replace the popup's candidates.
    ///
    /// The pick goes back to the first one: a different list is a
    /// different answer, and the old row's position means nothing in
    /// it. The candidates arrive already ranked, so the first one is
    /// the best match.
    pub fn set_completion_candidates(&mut self, candidates: Vec<CompletionCandidate>) {
        self.completion.candidates = candidates;
        self.completion.selected = 0;
        self.completion.no_match = None;
    }

    /// Open the popup with nothing in it, to say that nothing
    /// matched.
    ///
    /// The candidates go, and the fact comes: a popup that is open and
    /// empty is the one state that tells the operator the surface
    /// heard them and had nothing to offer.
    pub fn set_completion_no_match(&mut self, label: &'static str) {
        self.completion.candidates.clear();
        self.completion.selected = 0;
        self.completion.no_match = Some(label);
    }

    /// Take the popup down.
    pub fn clear_completion(&mut self) {
        self.completion = CompletionPopup::default();
    }

    /// Whether the compatibility consumer treats `/` as a fullscreen
    /// palette action rather than input. The active line editor keeps
    /// it in the prompt and shows the suggestion rows below.
    pub fn set_palette_on_slash(&mut self, on_slash: bool) {
        self.palette_on_slash = on_slash;
    }

    /// Whether the current draft includes a clipboard image.
    pub fn clipboard_image_staged(&self) -> bool {
        self.clipboard_image_staged
    }

    pub fn set_clipboard_image_staged(&mut self, staged: bool) {
        self.clipboard_image_staged = staged;
    }

    /// Move the pick through the popup.
    ///
    /// The list wraps. A popup is short, and a selection that stops
    /// at the end is one the operator has to hunt for: the next
    /// candidate is a keystroke away, not a hunt.
    pub fn move_completion_selection(&mut self, delta: isize) {
        let count = self.completion.candidates.len();
        if count == 0 {
            return;
        }
        let count = count as isize;
        let next = (self.completion.selected as isize + delta).rem_euclid(count);
        self.completion.selected = next as usize;
    }
    /// Every palette row in declaration order, including contributed
    /// rows. The dispatch path filters; tests want the unfiltered
    /// view to assert row shape, owner prefix, and trust marker.
    pub fn palette_commands(&self) -> &[PaletteCommand] {
        self.palette.commands()
    }
    pub fn handle_palette_key(&mut self, key: InputKey) -> PaletteAction {
        self.palette.handle_key(key)
    }
    pub fn input(&self) -> &str {
        &self.input
    }

    /// Placeholder for the empty composer: pi-style — a friendly
    /// "Ask anything…" prompt, then the two gestures a fresh
    /// operator needs (`/` opens the palette, Enter sends). It is
    /// chrome, not content — the renderer shows it only while the
    /// draft is empty, and it never journals, submits, or exports —
    /// so the first paint teaches without persisting a lie.
    pub fn composer_hint(&self) -> Option<&str> {
        if self.input.is_empty() {
            Some("Ask anything…  ·  / for commands  ·  Enter to send")
        } else {
            None
        }
    }

    /// The caret's index into the draft, in chars and never in bytes.
    ///
    /// The renderer turns this into a column with display widths, because
    /// a char index is not a column: one character can be two columns
    /// wide, or none.
    pub fn cursor(&self) -> usize {
        self.cursor
    }
    /// Takes the draft, for submission.
    ///
    /// The caret and the navigation arm go with it. Both belong to the
    /// draft this drains: a caret left at index 3 of an empty composer
    /// is nowhere, and an arm carried over would steal the first letter
    /// of the *next* word — type `k`, press Enter, then type "keep" and
    /// the leading `k` would be taken back as a gesture, scrolling a
    /// row and leaving "eep" in the composer.
    pub fn take_input(&mut self) -> String {
        self.pending = None;
        self.cursor = 0;
        // Submit ends the line's archaeology: undo is per-line, so
        // the stack goes with the draft. The ring survives —
        // killed text stays yankable past a submit, like readline.
        self.undo.clear();
        self.yanked = 0;
        self.last_edit = LastEdit::Other;
        self.draft_changed();
        std::mem::take(&mut self.input)
    }
    /// Inserts a character at the caret.
    ///
    /// Not an append: a caret the keys can move but typing ignores
    /// is decoration, and word motion without this would be a
    /// gesture the next keystroke exposes as a lie. At the end of
    /// the draft this is exactly a push — no rebuild — because a
    /// pasted line arrives here one keystroke at a time and a
    /// rebuild per character turns a 260 KiB line quadratic.
    pub fn insert_char(&mut self, character: char) {
        // One snapshot per typing run: the first keystroke of the
        // run records the draft, the rest extend it. Typing breaks
        // the kill chain, like every non-kill edit.
        if self.last_edit != LastEdit::Type {
            self.snapshot();
        }
        let len = self.input.chars().count();
        let at = self.cursor.min(len);
        if at == len {
            self.input.push(character);
        } else {
            let byte = self
                .input
                .char_indices()
                .nth(at)
                .map_or(self.input.len(), |(index, _)| index);
            self.input.insert(byte, character);
        }
        self.cursor = at + 1;
        self.last_edit = LastEdit::Type;
        self.draft_changed();
    }
    /// Inserts a newline at the caret.
    ///
    /// Not `insert_char('\n')`: the composer holds a caret, and a
    /// line break typed into the middle of a draft belongs where the
    /// caret is, not at the end. A newline is a renderable character
    /// rather than a second mode; each surface decides how it draws
    /// a multi-row draft (the retired fullscreen renderer wrapped
    /// them — its sources live under `archive/tui/retirement-20261029`).
    pub fn insert_newline(&mut self) {
        // Typing-shaped: shares the run's snapshot, breaks the kill
        // chain like any other keystroke.
        if self.last_edit != LastEdit::Type {
            self.snapshot();
        }
        let mut chars: Vec<char> = self.input.chars().collect();
        let at = self.cursor.min(chars.len());
        chars.insert(at, '\n');
        self.input = chars.into_iter().collect();
        self.cursor = at + 1;
        self.pending = None;
        self.last_edit = LastEdit::Type;
        self.draft_changed();
    }

    /// Replace the draft's byte range `start..end` with `text`, and
    /// put the caret after what was inserted.
    ///
    /// This is how a completion is accepted: the span is the token
    /// the operator was typing, and the text is the candidate that
    /// replaces it. The range is given in bytes because the
    /// completer works on the draft as bytes, and the caret is left
    /// in chars because that is what the view counts in.
    ///
    /// `false` when the range does not name a span of the draft: a
    /// stale completion must not rewrite the wrong words.
    pub fn replace_draft_range(&mut self, start: usize, end: usize, text: &str) -> bool {
        if start > end
            || end > self.input.len()
            || !self.input.is_char_boundary(start)
            || !self.input.is_char_boundary(end)
        {
            return false;
        }
        // A structural edit takes its own snapshot, and accepting a
        // completion is not typing: the chain breaks.
        self.snapshot();
        let mut next = String::with_capacity(self.input.len() + text.len());
        next.push_str(&self.input[..start]);
        next.push_str(text);
        next.push_str(&self.input[end..]);
        self.input = next;
        self.cursor = self.input[..start + text.len()].chars().count();
        self.last_edit = LastEdit::Other;
        self.draft_changed();
        true
    }

    /// The draft changed, so whatever the popup said about the old
    /// token is no longer true of the new one.
    ///
    /// The completer puts the fresh candidates back straight after,
    /// but in between the popup has to be empty rather than stale: a
    /// candidate that belongs to a token the operator has already
    /// typed past is a candidate that would rewrite the wrong words.
    fn draft_changed(&mut self) {
        if !self.input.is_empty() {
            self.hero = false;
        }
        self.clear_completion();
    }
    /// Records one submitted line in the composer history.
    ///
    /// The caller is the session's Enter path, which is the only
    /// place a line is known to have been *submitted* rather than
    /// still being typed: this view is handed the key, not the
    /// outcome. Slash commands are filtered out by the caller.
    pub fn push_history(&mut self, line: String) {
        if line.trim().is_empty() {
            return;
        }
        // Bounded, and the oldest goes: an unbounded vector would
        // grow with the session, and a recall that walks past the
        // beginning of the operator's working day is not a recall
        // any more.
        const HISTORY_CAP: usize = 100;
        self.history.push(line);
        if self.history.len() > HISTORY_CAP {
            let drop_to = self.history.len() - HISTORY_CAP;
            self.history.drain(..drop_to);
        }
        self.history_cursor = None;
        self.history_draft = None;
    }
    /// How many lines the composer history holds.
    pub fn history_len(&self) -> usize {
        self.history.len()
    }
    /// Which history entry the composer is showing, if any.
    ///
    /// `None` is "the operator's own draft", which is also the
    /// state a fresh view is in. The testable half of the T05
    /// contract lives here: a key that shows a history entry moves
    /// this, and a key that scrolls the transcript does not.
    pub fn history_index(&self) -> Option<usize> {
        self.history_cursor
    }
    /// Browsing up through history: the composer shows the entry
    /// above the one it currently shows, and the oldest entry sticks.
    ///
    /// The first press stashes whatever the operator had typed, so
    /// browsing down again restores their own draft instead of the
    /// newest entry they merely walked past. Without the stash, a
    /// typo made mid-browse would silently discard a half-written
    /// prompt.
    pub fn recall_up(&mut self) {
        if self.history.is_empty() {
            return;
        }
        // Browsing replaces the draft wholesale: no snapshot (the
        // stash is the way back), and the chain breaks.
        self.last_edit = LastEdit::Other;
        self.draft_changed();
        match self.history_cursor {
            None => {
                self.history_draft = Some(std::mem::take(&mut self.input));
                // The newest entry is the end, and the first press up
                // is the most recent line, not the oldest.
                let newest = self.history.len() - 1;
                self.history_cursor = Some(newest);
                self.input = self.history[newest].clone();
                self.cursor = self.input.chars().count();
            }
            Some(index) => {
                if index > 0 {
                    let index = index - 1;
                    self.history_cursor = Some(index);
                    self.input = self.history[index].clone();
                    self.cursor = self.input.chars().count();
                }
            }
        }
        self.pending = None;
    }
    /// Browsing down through history: the entry below the one shown,
    /// and past the newest the operator's stashed draft comes back.
    ///
    /// The draft is restored rather than cleared: the T05 contract's
    /// "the draft survives" half applies to this direction too.
    pub fn recall_down(&mut self) {
        self.draft_changed();
        let Some(index) = self.history_cursor else {
            return;
        };
        self.last_edit = LastEdit::Other;
        if index + 1 < self.history.len() {
            let index = index + 1;
            self.history_cursor = Some(index);
            self.input = self.history[index].clone();
            self.cursor = self.input.chars().count();
        } else {
            // Past the newest: back to the draft the operator was
            // composing before they browsed up.
            self.history_cursor = None;
            self.input = self.history_draft.take().unwrap_or_default();
            self.cursor = self.input.chars().count();
        }
        self.pending = None;
    }
    /// Deletes the character before the caret; a no-op at the start.
    ///
    /// Not a pop: popping the end of the draft wherever the caret
    /// stands deletes a letter the operator was not looking at. At
    /// the end of the draft this is exactly a pop — no rebuild, for
    /// the same pasted-line reason as [`Self::insert_char`].
    pub fn backspace(&mut self) {
        let len = self.input.chars().count();
        let at = self.cursor.min(len);
        if at == 0 {
            return;
        }
        // A plain deletion takes an undo snapshot but rings
        // nothing — it is not a kill — and it breaks the chain.
        self.snapshot();
        if at == len {
            self.input.pop();
        } else {
            let byte = self
                .input
                .char_indices()
                .nth(at - 1)
                .map_or(self.input.len(), |(index, _)| index);
            self.input.remove(byte);
        }
        self.cursor = at - 1;
        self.last_edit = LastEdit::Other;
        self.draft_changed();
    }
    pub fn move_left(&mut self) {
        self.cursor = self
            .cursor
            .saturating_sub(1)
            .min(self.input.chars().count());
        self.last_edit = LastEdit::Other;
    }
    pub fn move_right(&mut self) {
        self.cursor = (self.cursor + 1).min(self.input.chars().count());
        self.last_edit = LastEdit::Other;
    }

    /// The start of the word before `at`.
    ///
    /// Whitespace first, then the word: readline's rule, and the
    /// same rule the line editor reads — the two surfaces agree on
    /// what a word is, so a motion learned on one lands the same on
    /// the other. A newline is whitespace, so motion stops at line
    /// breaks in a multi-line draft.
    fn word_start(chars: &[char], at: usize) -> usize {
        let mut index = at.min(chars.len());
        while index > 0 && chars[index - 1].is_whitespace() {
            index -= 1;
        }
        while index > 0 && !chars[index - 1].is_whitespace() {
            index -= 1;
        }
        index
    }

    /// The start of the next word after `at`.
    ///
    /// The word first, then the whitespace in front of it, so the
    /// caret lands *on* the next word rather than on the space
    /// before it. Two presses therefore cross two words, not one
    /// word and a gap — the line editor's rule, kept.
    fn word_end(chars: &[char], at: usize) -> usize {
        let mut index = at.min(chars.len());
        while index < chars.len() && !chars[index].is_whitespace() {
            index += 1;
        }
        while index < chars.len() && chars[index].is_whitespace() {
            index += 1;
        }
        index
    }

    /// Move the caret to the start of the previous word.
    pub fn move_word_back(&mut self) {
        let chars: Vec<char> = self.input.chars().collect();
        self.cursor = Self::word_start(&chars, self.cursor);
        self.last_edit = LastEdit::Other;
    }

    /// Move the caret to the start of the next word.
    pub fn move_word_forward(&mut self) {
        let chars: Vec<char> = self.input.chars().collect();
        self.cursor = Self::word_end(&chars, self.cursor);
        self.last_edit = LastEdit::Other;
    }

    /// Records the draft for undo, dropping the oldest past the
    /// cap. Typing calls this once per run; every structural edit
    /// calls it before acting.
    fn snapshot(&mut self) {
        if self.undo.len() >= UNDO_CAP {
            self.undo.remove(0);
        }
        self.undo.push((self.input.clone(), self.cursor));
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
        if self.last_edit == LastEdit::Kill {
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
        self.last_edit = LastEdit::Kill;
    }

    /// Removes char range `start..end` from the draft.
    fn remove_char_range(&mut self, start: usize, end: usize) {
        let chars: Vec<char> = self.input.chars().collect();
        let start = start.min(chars.len());
        let end = end.min(chars.len()).max(start);
        self.input = chars[..start].iter().chain(chars[end..].iter()).collect();
        self.draft_changed();
    }

    /// Removes `start..end` as a kill: snapshot, ring, caret to
    /// `start`, chain continues. Empty ranges do nothing at all —
    /// no snapshot, no ring, no chain.
    fn kill_range(&mut self, start: usize, end: usize, backward: bool) {
        if start >= end {
            return;
        }
        let killed: String = self.input.chars().skip(start).take(end - start).collect();
        self.snapshot();
        self.remove_char_range(start, end);
        self.cursor = start;
        self.ring_push(&killed, backward);
    }

    /// Remove the word before the caret.
    pub fn kill_word_back(&mut self) {
        let chars: Vec<char> = self.input.chars().collect();
        let start = Self::word_start(&chars, self.cursor.min(chars.len()));
        self.kill_range(start, self.cursor.min(chars.len()), true);
    }

    /// Remove the word after the caret.
    pub fn kill_word_forward(&mut self) {
        let chars: Vec<char> = self.input.chars().collect();
        let at = self.cursor.min(chars.len());
        let end = Self::word_end(&chars, at);
        self.kill_range(at, end, false);
    }

    /// The caret row's end index: the next newline, or the draft
    /// end.
    fn row_end(chars: &[char], at: usize) -> usize {
        let at = at.min(chars.len());
        chars[at..]
            .iter()
            .position(|ch| *ch == '\n')
            .map(|found| at + found)
            .unwrap_or(chars.len())
    }

    /// Kill to the row end, eating the newline when the caret sits
    /// on it — the join-lines half of the gesture. On one row it
    /// truncates.
    pub fn kill_to_end(&mut self) {
        let chars: Vec<char> = self.input.chars().collect();
        let at = self.cursor.min(chars.len());
        let end = Self::row_end(&chars, at);
        if at < end {
            self.kill_range(at, end, false);
        } else if chars.get(at) == Some(&'\n') {
            self.kill_range(at, at + 1, false);
        }
    }

    /// Kill the whole draft: Wisp's documented `Ctrl+U`, not
    /// row-start, kept identical on both surfaces.
    pub fn kill_draft(&mut self) {
        let len = self.input.chars().count();
        if len > 0 {
            self.kill_range(0, len, true);
        }
    }

    /// Inserts a whole string at the caret without run tracking:
    /// the caller owns the snapshot and the action. Yank and
    /// yank-pop insert here.
    fn insert_str_at_caret(&mut self, text: &str) {
        let len = self.input.chars().count();
        let at = self.cursor.min(len);
        let byte = self
            .input
            .char_indices()
            .nth(at)
            .map_or(self.input.len(), |(index, _)| index);
        self.input.insert_str(byte, text);
        self.cursor = at + text.chars().count();
        self.draft_changed();
    }

    /// Yank the ring's newest entry at the caret. An empty ring is
    /// a no-op, never an error.
    pub fn yank(&mut self) {
        let Some(entry) = self.kill_ring.last().cloned() else {
            return;
        };
        self.snapshot();
        // Measured, not assumed: yank-pop must delete exactly what
        // landed.
        let from = self.cursor;
        self.insert_str_at_caret(&entry);
        self.yanked = self.cursor - from;
        self.last_edit = LastEdit::Yank;
    }

    /// Replace the last yank with the ring's previous entry. Only
    /// follows a yank or yank-pop with more than one entry; Pi's
    /// rule, which keeps a stray Alt-Y from eating the draft.
    pub fn yank_pop(&mut self) {
        if self.last_edit != LastEdit::Yank || self.kill_ring.len() < 2 {
            return;
        }
        self.snapshot();
        let from = self.cursor.saturating_sub(self.yanked);
        self.remove_char_range(from, self.cursor);
        self.cursor = from;
        if let Some(previous) = self.kill_ring.pop() {
            self.kill_ring.insert(0, previous);
        }
        if let Some(entry) = self.kill_ring.last().cloned() {
            let from = self.cursor;
            self.insert_str_at_caret(&entry);
            self.yanked = self.cursor - from;
        }
        self.last_edit = LastEdit::Yank;
    }

    /// Restore the last undo snapshot. An empty stack is a no-op,
    /// and undoing breaks every chain.
    pub fn undo(&mut self) {
        let Some((buffer, cursor)) = self.undo.pop() else {
            return;
        };
        self.cursor = cursor.min(buffer.chars().count());
        self.input = buffer;
        self.yanked = 0;
        self.last_edit = LastEdit::Other;
        self.draft_changed();
    }
    /// The contract's key path: one transport-neutral key in, the view
    /// actions it takes and whether the frame has to be redrawn out.
    ///
    /// A pending approval owns the keyboard first, the same rule the
    /// terminal session applies before it reaches this view. Without it a
    /// slash typed while an operator must answer `y` or `n` opens the
    /// palette and starts filtering the command being approved. The
    /// meaning of `y`/`n` is the session's business; swallowing the key
    /// is this view's.
    pub fn handle_key(&mut self, key: InputKey) -> bool {
        if self.permission.is_some() {
            return false;
        }
        if self.palette.is_open() {
            let before = (self.palette.query().len(), self.palette.selected_index());
            let _ = self.palette.handle_key(key);
            let after = (self.palette.query().len(), self.palette.selected_index());
            return before != after || !self.palette.is_open();
        }
        // "The frame changed" is the draft's length, the caret, the
        // offset, and whether the palette is open: every editing key
        // moves one of them, and the first character typed after a
        // submit moves the length alone — the caret index is 1 before it
        // and 1 after it, because the draft it is indexing is a
        // different one.
        //
        // The palette's open state is in that tuple because a `/` typed
        // on an empty composer moves none of the other three: it takes
        // the keystroke instead of inserting it, so the draft, the caret
        // and the offset are all exactly as they were. Answering "the
        // frame did not change" there was defensible only while nothing
        // drew the palette — there was no frame to redraw. Once the
        // surface renders it, the palette is most of the screen, and a
        // `/` that reported no change left the operator pressing a key
        // that appeared to do nothing until some unrelated key happened
        // to force a redraw.
        //
        // The completion popup's pick and its size are in the tuple for
        // the same reason: moving the pick changes neither the draft
        // nor the caret, so without them the popup would not redraw
        // and the highlight would stay where it was.
        //
        // The results flag is in the tuple because the chord that
        // flips it changes nothing else about the view — the draft,
        // the caret and the scroll are all exactly as they were — and
        // a frame that did not redraw would leave the operator looking
        // at the collapsed result they just asked to see.
        let before = (
            self.input.len(),
            self.cursor,
            self.scroll,
            self.palette.is_open(),
            self.history_cursor,
            self.completion.selected,
            self.completion.candidates.len(),
            self.results_expanded,
        );
        match key {
            InputKey::Char(character) => {
                // The contract claims `k`, `j`, `g` and `G` as
                // navigation, and those are also the first letters of
                // ordinary words — "git status", "kill the port", "just
                // once". vim tells a gesture from text with modes; this
                // surface has one keyboard and a composer, so a gesture
                // has to be repeated to count: `gg` is the top, `kk` a
                // row up, `jj` a row down, `GG` the newest row. The
                // first press is typed straight away, so the operator
                // sees what they pressed and no word is untypable; the
                // repeat takes the letter back and moves the view.
                if self.pending == Some(character) {
                    self.pending = None;
                    self.backspace();
                    match character {
                        'k' => self.scroll_up(1),
                        'j' => self.scroll_down(1),
                        'g' => self.scroll_to_top(),
                        _ => self.stick_to_bottom(),
                    }
                } else if self.input.is_empty() && matches!(character, 'k' | 'j' | 'g' | 'G') {
                    self.pending = Some(character);
                    self.insert_char(character);
                } else {
                    self.pending = None;
                    // Any non-navigation char leaves history-recall
                    // mode: the operator is now editing, the stashed
                    // draft was an artefact of browsing, and keeping
                    // it around would resurrect a discarded line the
                    // moment Down is pressed. The T05 contract's
                    // "the draft survives" half applies to a draft
                    // the operator kept, not one they replaced.
                    self.history_cursor = None;
                    self.history_draft = None;
                    if self.input.is_empty() && character == '/' && self.palette_on_slash {
                        self.palette.open();
                    } else {
                        self.insert_char(character);
                    }
                }
            }
            InputKey::Backspace => {
                self.pending = None;
                self.history_cursor = None;
                self.history_draft = None;
                self.backspace();
            }
            InputKey::Left => {
                self.pending = None;
                self.move_left();
            }
            InputKey::Right => {
                self.pending = None;
                self.move_right();
            }
            InputKey::WordLeft => {
                self.pending = None;
                self.move_word_back();
            }
            InputKey::WordRight => {
                self.pending = None;
                self.move_word_forward();
            }
            InputKey::KillWordBack => {
                self.pending = None;
                self.history_cursor = None;
                self.history_draft = None;
                self.kill_word_back();
            }
            InputKey::KillWordForward => {
                self.pending = None;
                self.history_cursor = None;
                self.history_draft = None;
                self.kill_word_forward();
            }
            InputKey::KillToEnd => {
                self.pending = None;
                self.history_cursor = None;
                self.history_draft = None;
                self.kill_to_end();
            }
            InputKey::KillDraft => {
                self.pending = None;
                self.history_cursor = None;
                self.history_draft = None;
                self.kill_draft();
            }
            InputKey::Yank => {
                self.pending = None;
                self.history_cursor = None;
                self.history_draft = None;
                self.yank();
            }
            InputKey::YankPop => {
                self.pending = None;
                self.history_cursor = None;
                self.history_draft = None;
                self.yank_pop();
            }
            InputKey::Undo => {
                self.pending = None;
                self.history_cursor = None;
                self.history_draft = None;
                self.undo();
            }
            InputKey::AttachImage => {
                self.pending = None;
                self.history_cursor = None;
                self.history_draft = None;
                self.insert_char('@');
            }
            InputKey::Up => {
                // Up is the history-browse key per the T05 contract;
                // the arrow keys no longer scroll the transcript.
                // PageUp/PageDown/Home/End and the `k`/`j`/`g`/`G`
                // repeat arm keep that side covered.
                //
                // The completion popup takes the arrow keys while it
                // is open: a popup the operator cannot move through
                // is a list they can only take the first row of, and
                // history recall is the wrong answer while a list of
                // candidates is on screen.
                if self.completion_is_open() {
                    self.move_completion_selection(-1);
                } else {
                    self.recall_up();
                }
            }
            InputKey::Down => {
                if self.completion_is_open() {
                    self.move_completion_selection(1);
                } else {
                    self.recall_down();
                }
            }
            InputKey::ShiftEnter => {
                // Composer newline; the session's Enter branch never
                // sees this because it is a distinct variant, and
                // mapping it to `InputKey::Enter` would silently
                // hand a half-written multi-line prompt to the
                // provider. The T05 contract's first clause.
                self.pending = None;
                self.history_cursor = None;
                self.history_draft = None;
                self.insert_newline();
            }
            InputKey::WheelUp => {
                // The wheel is the view's, not the driver's: the browser
                // surface drives this same key through this same path, and
                // a driver that turned it into a scroll of its own would
                // be a second implementation of what is already here.
                self.pending = None;
                self.scroll_up(WHEEL_ROWS);
            }
            InputKey::WheelDown => {
                self.pending = None;
                self.scroll_down(WHEEL_ROWS);
            }
            InputKey::PageUp => {
                self.pending = None;
                self.scroll_up(self.page());
            }
            InputKey::PageDown => {
                self.pending = None;
                self.scroll_down(self.page());
            }
            InputKey::Home => {
                self.pending = None;
                self.scroll_to_top();
            }
            InputKey::End => {
                self.pending = None;
                self.stick_to_bottom();
            }
            // Enter is the session's to submit and Esc its to cancel;
            // either way a letter that was not repeated is text, and it
            // is already in the draft. Enter also ends a history-browse
            // session: the line the operator just submitted is the new
            // top of the history, and showing the stashed draft a step
            // later would confuse the "what is the most recent line"
            // answer.
            InputKey::Enter | InputKey::Esc | InputKey::ControlC | InputKey::ControlD => {
                self.pending = None;
                self.history_cursor = None;
                self.history_draft = None;
            }
            InputKey::Tab => {
                // Tab is the completion key, and the session's to
                // act on: the view holds no candidates and no token
                // span, so accepting one is not the view's to do. The
                // view's share of the key is to clear the half-armed
                // navigation letter — a `k` waiting behind the key
                // would take the next letter typed as a gesture — and
                // to leave the draft alone, because the completion
                // that replaces it is the session's business.
                self.pending = None;
            }
            InputKey::ControlL => {
                // The model picker is the session's to open: the view
                // holds no catalogs and no live provider. The view's
                // share of the key is to stay out of the way — the
                // pending navigation letter is cleared, because a
                // half-armed `k` sitting behind an overlay would take
                // the first letter typed after it closes as a
                // gesture, and the composer itself is left exactly as
                // it is: T05's "the draft survives an overlay cancel"
                // covers this overlay too, so neither the draft nor
                // the recall cursor moves.
                self.pending = None;
            }
            InputKey::ControlO => {
                // Same contract as Ctrl+L for the same reason: the
                // help overlay is the session's to open, and the
                // view's share of the key is to clear the half-armed
                // navigation letter and leave the draft alone.
                self.pending = None;
            }
            InputKey::Search => {
                // The search overlay is the session's to open; the
                // view clears the half-armed navigation letter and
                // leaves the draft alone, exactly as for Ctrl+L.
                self.pending = None;
            }
            InputKey::ControlP => {
                // The command palette is the session's to open; the
                // view clears the half-armed navigation letter and
                // leaves the draft alone, exactly as for Ctrl+L.
                self.pending = None;
            }
            InputKey::ControlT => {
                // The results chord is the view's own: the results
                // live here, and the flag that says whether they are
                // drawn expanded is a fact about this view. The
                // session's share of the key is to redraw.
                //
                // The half-armed navigation letter is cleared for the
                // same reason as everywhere else: a `k` waiting behind
                // the chord would take the next letter typed as a
                // gesture.
                self.pending = None;
                self.toggle_results();
            }
            InputKey::ExternalEdit | InputKey::PasteImage => {}
            InputKey::RecallQueue => {
                // The recall is the session's: the queue is not a
                // fact about this view. The view's share of the key
                // is to leave the draft alone — the session puts the
                // recalled text into the composer itself.
                self.pending = None;
            }
        }
        // The redraw answer is "did the view change", which is what a
        // frame has to be redrawn for. A scroll the history cannot
        // satisfy reports no change: the offset did not move. The
        // history cursor is part of the answer because a recall that
        // replaces the draft with a same-length entry is still a
        // redraw — the content under the caret is different, and
        // the frame must show it.
        before
            != (
                self.input.len(),
                self.cursor,
                self.scroll,
                self.palette.is_open(),
                self.history_cursor,
                self.completion.selected,
                self.completion.candidates.len(),
                self.results_expanded,
            )
    }

    /// Rows one page is, from the last frame's transcript region.
    ///
    /// At least one row: a zero-height window would make a page key a
    /// no-op, and an operator pressing it in a tiny terminal means "go",
    /// not "stay put".
    fn page(&self) -> u16 {
        self.viewport.max(1)
    }

    pub fn set_viewport_height(&mut self, rows: u16) {
        self.viewport = rows;
    }

    pub fn viewport_height(&self) -> u16 {
        self.viewport
    }

    /// The transcript region's width, told by the same frame that tells
    /// the height: the key the row counts are stored under, so a search
    /// hit can be scrolled to without re-asking the renderer.
    pub fn set_viewport_width(&mut self, cols: u16) {
        self.viewport_width = cols;
    }

    /// Whether the transcript search overlay is open.
    pub fn search_is_open(&self) -> bool {
        self.search.open
    }

    /// The search overlay's state, for the renderer and the host.
    pub fn search(&self) -> &SearchState {
        &self.search
    }

    /// Opens the search overlay over whatever is on screen.
    pub fn open_search(&mut self) {
        self.search.open = true;
    }

    /// Closes the search overlay; the query and hits are kept so a
    /// reopen reads where the operator left off.
    pub fn close_search(&mut self) {
        self.search.open = false;
    }

    /// Types a character into the query.
    pub fn search_push_char(&mut self, character: char) {
        self.search.query.push(character);
    }

    /// Deletes the query's last character.
    pub fn search_backspace(&mut self) {
        self.search.query.pop();
    }

    /// Installs the engine's results: the caret resets to the first
    /// hit and the transcript scrolls to it. An empty result is a
    /// valid answer (no matches), not an error.
    pub fn set_search_results(&mut self, hits: Vec<SearchHit>, searched: usize, skipped: usize) {
        self.search.hits = hits;
        self.search.index = 0;
        self.search.searched = searched;
        self.search.skipped = skipped;
        self.search.error = None;
        self.scroll_to_search_hit();
    }

    /// Records a search that could not run (a bad pattern, an empty
    /// query): the overlay says why rather than showing stale hits.
    pub fn set_search_error(&mut self, message: String) {
        self.search.hits.clear();
        self.search.index = 0;
        self.search.error = Some(message);
    }

    /// Steps the caret to the next hit, wrapping, and scrolls to it.
    pub fn search_next(&mut self) {
        if self.search.hits.is_empty() {
            return;
        }
        self.search.index = (self.search.index + 1) % self.search.hits.len();
        self.scroll_to_search_hit();
    }

    /// Steps the caret to the previous hit, wrapping, and scrolls to it.
    pub fn search_prev(&mut self) {
        if self.search.hits.is_empty() {
            return;
        }
        let total = self.search.hits.len();
        self.search.index = (self.search.index + total - 1) % total;
        self.scroll_to_search_hit();
    }

    /// Scrolls the transcript to the caret's hit.
    fn scroll_to_search_hit(&mut self) {
        if let Some(hit) = self.search.hits.get(self.search.index) {
            self.scroll_to_line(hit.row);
        }
    }

    /// Scrolls the transcript so logical line `line` sits at the top of
    /// the window, using the last frame's row counts.
    ///
    /// The window's top row is `max_scroll - scroll` rows down from the
    /// transcript's head; putting line `line` there means scrolling up
    /// by `max_scroll - (rows above line)`. A line near the newest
    /// output clamps to zero (stuck to the bottom), which still shows
    /// it. Without geometry (no frame yet) this is a no-op: a scroll
    /// bound measured against nothing would be a bound that lies.
    pub fn scroll_to_line(&mut self, line: usize) {
        let width = self.viewport_width;
        if width == 0 {
            return;
        }
        let Some((valid, rows, _)) = self.row_counts().for_width(width) else {
            return;
        };
        let above = rows
            .iter()
            .take(line.min(valid))
            .fold(0u16, |acc, &rows| acc.saturating_add(rows));
        self.scroll = self.max_scroll.saturating_sub(above);
    }

    /// How far up the history reaches, in rows.
    ///
    /// Set by the caller that measured the last frame, from the same
    /// wrap engine the renderer draws with. An offset can never exceed
    /// it, so `Home` is a position rather than a request, and a key that
    /// would move past the top or the newest row leaves the offset where
    /// it is — which is what lets the redraw answer be true.
    pub fn set_max_scroll(&mut self, rows: u16) {
        self.max_scroll = rows;
        // The transcript can lose rows under the operator: a narrower
        // window wraps more, a cleared session is shorter. An offset
        // that now points past the history is not a position any more.
        self.scroll = self.scroll.min(rows);
    }

    /// Rows between the newest output and the top of the history.
    pub fn max_scroll(&self) -> u16 {
        self.max_scroll
    }

    /// Rows scrolled up from the bottom; zero means stuck to the newest
    /// output.
    pub fn scroll_offset(&self) -> u16 {
        self.scroll
    }

    /// True while the operator is reading back through the transcript
    /// rather than watching the newest output.
    pub fn is_scrolled(&self) -> bool {
        self.scroll > 0
    }

    pub fn scroll_up(&mut self, rows: u16) {
        self.hero = false;
        self.scroll = self.scroll.saturating_add(rows).min(self.max_scroll);
    }

    pub fn scroll_down(&mut self, rows: u16) {
        self.scroll = self.scroll.saturating_sub(rows);
    }

    /// Back to the newest output.
    pub fn stick_to_bottom(&mut self) {
        self.scroll = 0;
    }

    /// The top of the history: as many rows up as the transcript has
    /// above the window, which is what the last frame measured.
    pub fn scroll_to_top(&mut self) {
        self.hero = false;
        self.scroll = self.max_scroll;
    }

    /// New output wins over scrollback, so anything that adds to the
    /// transcript re-sticks. Without this a reply that lands while the
    /// operator is reading history scrolls past the thing they are
    /// reading.
    fn re_stick(&mut self) {
        self.hero = false;
        self.scroll = 0;
    }

    pub fn apply_event(&mut self, event: &FrontendEvent) {
        self.re_stick();
        let text = String::from_utf8_lossy(&event.payload);
        match event.kind {
            "message" => self.append_chunk(&text),
            "call-admitted" => {
                self.set_tool(event.call.as_deref().unwrap_or("?"), ToolStatus::Running);
            }
            "call-settled" => {
                let status = if event.payload.get(1) == Some(&0) {
                    ToolStatus::Done
                } else {
                    ToolStatus::Failed
                };
                self.set_tool(event.call.as_deref().unwrap_or("?"), status);
            }
            "usage" => self.push_system(&format!("usage: {text}")),
            "custom" => self.push_system(&format!("custom: {text}")),
            "recovered-tail" => self.push_system(&format!("recovered history gap ({text})")),
            other => self.push_system(&format!("unknown kind {other}: {text}")),
        }
    }

    pub fn lines(&self) -> &[ChatLine] {
        &self.lines
    }

    /// The renderer's width-keyed row counts, for reading and writing.
    pub fn row_counts(&self) -> &RowCounts {
        &self.row_counts
    }

    pub fn row_counts_mut(&mut self) -> &mut RowCounts {
        &mut self.row_counts
    }

    /// Records a proposed edit and opens the diff view on it.
    pub fn show_diff(&mut self, path: &str, old: &str, new: &str) {
        self.changes.close();
        self.diff.show(path, old, new);
    }

    /// Opens the working-tree review without overwriting edit previews.
    pub fn show_changes(&mut self, title: &str, patch: &str) {
        self.diff.close();
        self.changes.replace_patch(title, patch);
    }

    pub fn close_diff(&mut self) {
        self.changes.close();
        self.diff.close();
    }

    pub fn diff_is_open(&self) -> bool {
        self.changes.is_open() || self.diff.is_open()
    }

    pub fn diff(&self) -> &DiffView {
        if self.changes.is_open() {
            &self.changes
        } else {
            &self.diff
        }
    }

    pub fn diff_mut(&mut self) -> &mut DiffView {
        if self.changes.is_open() {
            &mut self.changes
        } else {
            &mut self.diff
        }
    }

    /// Opens the help overlay on `entries`, replacing whatever it held.
    ///
    /// The entries arrive already sorted and grouped, because the command
    /// registry is what knows the categories and it is the only thing that
    /// does. The view does not re-sort them: a second ordering here would
    /// be a second answer to "what order are commands in", and the two
    /// would disagree the moment a category was renamed.
    pub fn show_help(&mut self, entries: Vec<HelpEntry>) {
        self.help.show(entries);
    }

    pub fn close_help(&mut self) {
        self.help.close();
    }

    pub fn help_is_open(&self) -> bool {
        self.help.is_open()
    }

    pub fn help(&self) -> &HelpView {
        &self.help
    }

    pub fn help_mut(&mut self) -> &mut HelpView {
        &mut self.help
    }

    pub fn tools(&self) -> &[ToolRow] {
        &self.tools
    }

    /// Keeps only failures in the activity strip after replay.
    pub fn keep_replayed_tool_failures(&mut self) {
        self.tools.retain(|tool| tool.status == ToolStatus::Failed);
    }

    /// The run's live state, if the frame should show it.
    ///
    /// A pending approval prompt is the state: it names the call, the
    /// detail and the two answers, so a second row saying "running
    /// the same call" would be the same fact twice. The prompt wins,
    /// and this returns `None` while one is up.
    pub fn activity(&self) -> Option<&Activity> {
        if self.permission.is_some() {
            return None;
        }
        self.activity.as_ref()
    }

    /// The operator's messages waiting for the running turn.
    ///
    /// Empty when nothing is waiting: the row is the queue, and there
    /// is no queue to show when the queue is empty.
    pub fn queued(&self) -> &[String] {
        &self.queued
    }

    /// Publishes the messages waiting for the running turn.
    ///
    /// The surface owns the queue and tells the view what is in it; the
    /// view does not own the queue and does not decide when it changes.
    pub fn set_queued(&mut self, messages: Vec<String>) {
        self.queued = messages;
    }

    /// The run's live state, whether or not the frame shows it.
    ///
    /// The state itself survives a prompt: the step the operator is
    /// deciding about is still the step the run is on, so the row that
    /// comes back after the answer is the truth about what is running
    /// now.
    pub fn live_activity(&self) -> Option<&Activity> {
        self.activity.as_ref()
    }

    /// Starts a new phase of the run.
    pub fn set_activity(&mut self, phase: ActivityPhase, subject: Option<String>) {
        self.set_activity_with_clock(phase, subject, 0);
    }

    /// Publishes the run's live state with a pinned clock.
    ///
    /// The clock is what a rendered frame reads its live row's marker
    /// from, so a frame rendered from a fixed state has to be able to
    /// pin it — otherwise a golden is a race against the clock.
    pub fn set_activity_with_clock(
        &mut self,
        phase: ActivityPhase,
        subject: Option<String>,
        clock: u64,
    ) {
        self.activity = Some(Activity {
            phase,
            subject,
            clock,
            elapsed: std::time::Duration::ZERO,
        });
    }

    /// Publishes how long the current phase has been running.
    ///
    /// The driver owns the clock and pushes the reading in when it
    /// draws the frame, so the frame carries one reading of the
    /// elapsed time and the renderer never has to reach for a second
    /// one. A phase that is not live has no elapsed time to publish.
    pub fn set_activity_elapsed(&mut self, elapsed: std::time::Duration) {
        if let Some(activity) = self.activity.as_mut() {
            activity.elapsed = elapsed;
        }
    }

    /// Advances the live row's clock.
    ///
    /// The session calls this on every repaint while a run is live, so
    /// the row's marker moves with the frame: a frame that is working
    /// looks alive, and a frame that is stuck stops moving.
    pub fn tick_activity(&mut self) {
        if let Some(activity) = self.activity.as_mut() {
            activity.clock = activity.clock.wrapping_add(1);
        }
    }

    /// Ends the run's live state: the surface is idle again.
    pub fn clear_activity(&mut self) {
        self.activity = None;
    }

    pub fn banner(&self) -> Option<&Banner> {
        self.banner.as_ref()
    }

    pub fn status(&self) -> Option<&StatusSnapshot> {
        self.status.as_ref()
    }

    pub fn permission(&self) -> Option<&PermissionPrompt> {
        self.permission.as_ref()
    }

    /// One parked `ask_question` prompt, when the session is waiting
    /// for a typed answer or an option pick.
    pub fn question(&self) -> Option<&QuestionPrompt> {
        self.question.as_ref()
    }

    pub fn push_system(&mut self, text: &str) {
        self.re_stick();
        self.bump_revision(self.lines.len());
        self.lines.push(ChatLine {
            role: Role::System,
            text: text.to_string(),
        });
    }

    /// Records an attached image, anchored after the transcript's
    /// current last line — call it right after pushing the
    /// `included …` line it belongs to. Returns the placement id.
    /// A replay calls this in journal order, so a resumed session
    /// anchors exactly what the live one anchored.
    pub fn push_image(
        &mut self,
        name: &str,
        stored: std::path::PathBuf,
        media: &str,
        byte_len: usize,
        width: Option<u32>,
        height: Option<u32>,
    ) -> u32 {
        let id = self.next_image_id;
        self.next_image_id = self.next_image_id.saturating_add(1).max(1);
        self.images.push(ViewImage {
            id,
            name: name.to_string(),
            stored,
            media: media.to_string(),
            byte_len,
            width,
            height,
            line: self.lines.len().saturating_sub(1),
        });
        self.bump_revision(self.lines.len());
        id
    }

    /// Attached images, in attach order.
    pub fn images(&self) -> &[ViewImage] {
        &self.images
    }

    /// Whether the terminal draws images inline (the driver's
    /// detection, set once).
    pub fn inline_images(&self) -> bool {
        self.inline_images
    }

    /// Records the driver's inline-image detection.
    pub fn set_inline_images(&mut self, inline: bool) {
        self.inline_images = inline;
    }

    /// Opens a masked secret prompt for `provider`, wiping any
    /// prompt already open: a key half-typed for one provider is
    /// never submitted for another.
    pub fn open_masked(&mut self, provider: &str) {
        self.open_connection_input(provider, false);
    }

    /// Opens a server URL input without modifying the composer.
    pub fn open_endpoint(&mut self, provider: &str) {
        self.open_connection_input(provider, true);
    }

    fn open_connection_input(&mut self, provider: &str, endpoint: bool) {
        self.masked = Some(MaskedPrompt {
            provider: provider.to_string(),
            endpoint,
            buffer: String::new(),
        });
    }

    /// Restores input for a connection attempt that can be corrected.
    pub fn restore_connection_input(&mut self, prompt: MaskedPrompt) {
        self.masked = Some(prompt);
    }

    /// Whether a masked prompt owns the keyboard.
    pub fn masked_active(&self) -> bool {
        self.masked.is_some()
    }

    /// The masked prompt, for the renderer and the session's submit
    /// path.
    pub fn masked_prompt(&self) -> Option<&MaskedPrompt> {
        self.masked.as_ref()
    }

    /// One masked keystroke: appended to the secret buffer, never
    /// to the draft — so no completion, history, undo ring, or
    /// journal ever sees a byte of it.
    pub fn masked_push(&mut self, character: char) {
        if let Some(masked) = self.masked.as_mut() {
            if masked.buffer.len() + character.len_utf8() <= 4096 && !character.is_control() {
                masked.buffer.push(character);
            }
        }
    }

    /// Deletes the last masked keystroke; a no-op when empty.
    pub fn masked_backspace(&mut self) {
        if let Some(masked) = self.masked.as_mut() {
            masked.buffer.pop();
        }
    }

    /// Takes the masked prompt, wiping the buffer from the view:
    /// submit and cancel both go through here, so every exit path
    /// drops the secret.
    pub fn take_masked(&mut self) -> Option<MaskedPrompt> {
        self.masked.take()
    }

    /// Records an approval the gate decided, and draws it.
    ///
    /// The transcript line is the same text the session has always
    /// pushed, so the running surface and the pipe see no change; the
    /// structured fact is what the run report reads. `scope` is the
    /// call the approval was about (the command, the path), and
    /// `decision` is the gate's own word for the verdict
    /// (`AllowedByAsk`, `DeniedByPolicy`).
    pub fn push_approval(&mut self, tool: &str, scope: &str, decision: &str, detail: &str) {
        self.record_approval(tool, scope, decision, detail);
        // A grant the policy or the session gave is a decision nobody
        // made at the keyboard: the fact is kept for the report and the
        // audit, but the transcript does not carry a line per automatic
        // grant — a hundred allowed reads are a hundred lines of noise.
        // A human-decided approval still draws: the operator's own
        // verdict is part of the conversation. Denials draw no line
        // either; the refusal reads as the turn it stopped.
        if decision == "AllowedByAsk" {
            self.push_system(&format!("[approval {tool}: {decision} — {detail}]"));
        }
    }

    /// Records an approval the gate decided, without drawing it.
    ///
    /// A denial is shown as the assistant line the loop journals plus
    /// the error — a second system line saying the same thing would be
    /// the transcript arguing with itself. The report still reads the
    /// fact, because a run that was refused is a run that happened.
    pub fn record_approval(&mut self, tool: &str, scope: &str, decision: &str, detail: &str) {
        self.approvals.push(ApprovalFact {
            tool: tool.to_string(),
            scope: scope.to_string(),
            decision: decision.to_string(),
            detail: detail.to_string(),
        });
    }

    /// The approvals the gate decided, in order.
    pub fn approvals(&self) -> &[ApprovalFact] {
        &self.approvals
    }

    /// The result text as a row draws it when it is **collapsed**: the
    /// preview and, when something is hidden, the marker.
    ///
    /// The report collapses a result by the same rule the row uses, so
    /// it calls this rather than carrying its own copy of the policy:
    /// two copies of a collapse rule are two rules, and the report
    /// would eventually disagree with the screen about what the
    /// operator was shown.
    pub fn collapsed_result_text(header: &str, result: &str) -> String {
        result_row_text(header, result, false, false)
    }

    /// Settles one call the executor ran: its own row, its own
    /// outcome, its own duration.
    ///
    /// The executor's record carries the full facts — the call's own
    /// row is found by matching the call when it has one, and by the
    /// transcript row when it does not. A call the loop never
    /// dispatched (no durable id) still settles its row: the row is
    /// part of the transcript whether or not the journal has a frame
    /// for it.
    pub fn settle_call_record(&mut self, call: &SettleRecord) {
        let found = match call.row {
            Some(row) => self.calls.iter_mut().find(|entry| entry.row == row),
            None => self
                .calls
                .iter_mut()
                .rev()
                .find(|entry| entry.name == call.name),
        };
        let Some(entry) = found else {
            return;
        };
        entry.status = if call.ok {
            ToolStatus::Done
        } else {
            ToolStatus::Failed
        };
        entry.reason = call.reason.clone();
        entry.took = Some(call.took);
    }

    /// The settled results of the calls, in the order the calls
    /// happened.
    ///
    /// The transcript row carries the *drawn* result — the preview and
    /// its marker, or the whole thing — and this carries the whole
    /// result, so the report can say how much there was to say and
    /// apply the same collapse policy the row applies.
    pub fn call_results(&self) -> Vec<ResultFact> {
        self.results
            .iter()
            .filter(|entry| !entry.hidden)
            .map(|entry| ResultFact {
                header: entry.header.clone(),
                bytes: entry.text.len(),
                lines: entry.text.trim_end_matches('\n').lines().count(),
                text: entry.text.clone(),
            })
            .collect()
    }

    /// The greeting the session opened with, if it opened with one.
    pub fn start(&self) -> Option<&StartBlock> {
        self.start.as_ref()
    }

    /// Set the greeting. Called once, when the session opens.
    ///
    /// It is not a transcript line: the greeting is not something the
    /// operator said, and the journal does not carry it.
    /// Show or dismiss the centered start hero. The open path enables
    /// it once the session is at rest; the first input or scroll clears
    /// it.
    pub fn set_hero(&mut self, on: bool) {
        self.hero = on;
    }

    /// Whether the centered start hero should draw this frame.
    pub fn hero(&self) -> bool {
        self.hero
    }

    pub fn set_start(&mut self, block: StartBlock) {
        self.start = Some(block);
    }

    pub fn push_user(&mut self, text: &str) {
        self.re_stick();
        self.bump_revision(self.lines.len());
        // A new turn is a new branch: whatever an undo stashed no
        // longer describes this transcript, so redo dies here.
        self.redo.clear();
        self.lines.push(ChatLine {
            role: Role::User,
            text: text.to_string(),
        });
    }

    /// Records a call in the transcript.
    ///
    /// The name leads and the arguments follow, named: an operator
    /// reading the conversation wants to know *what ran* and *on what*,
    /// in the order it happened. The strip still carries the settled
    /// summary — one row per tool — and this is the record: one row
    /// per call, so two calls to the same tool are two rows.
    ///
    /// The row's index is returned, because the result that settles
    /// the call belongs to this row: the caller holds the index until
    /// the call settles and hands it back with the output
    /// ([`Self::attach_result`]).
    ///
    /// The row is view-local, like the system notes: the journal
    /// carries the call's name but not its arguments, so a resumed
    /// session rebuilds the strip's summary rather than these rows.
    pub fn push_call(&mut self, name: &str, arguments: &str) -> usize {
        self.re_stick();
        self.bump_revision(self.lines.len());
        let text = if arguments.is_empty() {
            name.to_string()
        } else {
            format!("{name}  {arguments}")
        };
        self.lines.push(ChatLine {
            role: Role::Call,
            text,
        });
        let row = self.lines.len() - 1;
        self.calls.push(CallRecord {
            row,
            name: name.to_string(),
            arguments: arguments.to_string(),
            status: ToolStatus::Pending,
            reason: String::new(),
            took: None,
        });
        row
    }

    /// Settles one call row: how it ended, why it failed, and how long
    /// it took.
    ///
    /// The row is the call's own, so two calls to the same tool settle
    /// separately — which is the difference between a record of what
    /// ran and a summary of what was used.
    pub fn settle_call(
        &mut self,
        row: usize,
        status: ToolStatus,
        reason: &str,
        took: Option<Duration>,
    ) {
        let Some(call) = self.calls.iter_mut().find(|call| call.row == row) else {
            return;
        };
        call.status = status;
        call.reason = reason.to_string();
        call.took = took;
    }

    /// Settles one call row from its journaled run fact: the arguments
    /// the journal did not carry at admission, plus the outcome.
    ///
    /// The admission frame carries the tool's name but not its
    /// arguments, so a replayed row starts with an empty argument
    /// string. The run fact carries what the call acted on, and the
    /// row is updated to say it — otherwise a resumed session would
    /// show a transcript of bare tool names where the recorded
    /// session showed what each call did.
    pub fn settle_call_fact(
        &mut self,
        row: usize,
        arguments: &str,
        status: ToolStatus,
        reason: &str,
        took: Option<Duration>,
    ) {
        let Some(call) = self.calls.iter_mut().find(|call| call.row == row) else {
            return;
        };
        if !arguments.is_empty() {
            call.arguments = arguments.to_string();
            // The line draws what the row says: a resumed row that
            // learned its arguments re-renders its own text, so the
            // transcript reads like the recorded session.
            let text = format!("{}  {arguments}", call.name);
            if let Some(line) = self.lines.get_mut(call.row) {
                line.text = text;
            }
        }
        call.status = status;
        call.reason = reason.to_string();
        call.took = took;
    }

    /// The settled calls, in the order they happened.
    pub fn calls(&self) -> &[CallRecord] {
        &self.calls
    }

    /// Attaches a settled result to the call row at `row`.
    ///
    /// The result joins the call's row: the row carries the call's
    /// name and arguments *and* the output that came back, collapsed
    /// behind a marker that names how many lines are hidden and the
    /// key that shows them.
    ///
    /// A row that is not a call row, or a call row that already
    /// carries a result, is refused: the output belongs to one call,
    /// and a second one would be a second answer to the same
    /// question.
    pub fn attach_result(&mut self, row: usize, result: &str) {
        let Some(line) = self.lines.get(row) else {
            return;
        };
        if line.role != Role::Call || self.results.iter().any(|entry| entry.row == row) {
            return;
        }
        let header = line.text.clone();
        self.results.push(CallResult {
            row,
            header,
            text: result.to_string(),
            hidden: false,
        });
        self.draw_result(row);
    }

    /// One provider failure: a single human line, with the raw
    /// provider payload hidden behind the results chord.
    ///
    /// The transcript carries the actionable line only — provider,
    /// status class, the switch/login hint. The raw body (which may be
    /// a wall of provider JSON) is never a chat line and never
    /// previewed: it rides behind [`RESULT_CHORD`] and in the journal.
    /// Expanding the results reveals it; collapsing hides it again.
    pub fn push_provider_error(&mut self, human: &str, raw: &str) {
        self.push_system(human);
        let row = self.lines.len().saturating_sub(1);
        self.results.push(CallResult {
            row,
            header: human.to_string(),
            text: raw.to_string(),
            hidden: true,
        });
        self.draw_result(row);
    }

    /// Draws the result at `row` in the shape the toggle asks for.
    fn draw_result(&mut self, row: usize) {
        let Some(entry) = self.results.iter().find(|entry| entry.row == row) else {
            return;
        };
        let text = result_row_text(
            &entry.header,
            &entry.text,
            self.results_expanded,
            entry.hidden,
        );
        let Some(line) = self.lines.get_mut(row) else {
            return;
        };
        if line.text == text {
            return;
        }
        line.text = text;
        // The row's text changed, so the rows it occupies changed
        // with it: the scroll bound counts drawn rows, and a bound
        // that still counts the collapsed shape would clip the
        // expanded one.
        self.bump_revision(row);
    }

    /// Expands every collapsed result, or collapses them again.
    ///
    /// One flag for every result: the operator reads a turn, and the
    /// collapsed and expanded readings of the same turn differ
    /// everywhere or nowhere.
    pub fn toggle_results(&mut self) {
        self.results_expanded = !self.results_expanded;
        let rows: Vec<usize> = self.results.iter().map(|entry| entry.row).collect();
        for row in rows {
            self.draw_result(row);
        }
    }

    /// Whether the results are drawn expanded.
    pub fn results_expanded(&self) -> bool {
        self.results_expanded
    }

    /// The text of the result that joined the call row at `row`.
    ///
    /// The row draws the result collapsed or expanded; this is the
    /// result itself, whole — what the executor produced. It is what
    /// the journal frames, so it is what the journal is compared
    /// against.
    pub fn result_text_at(&self, row: usize) -> Option<&str> {
        self.results
            .iter()
            .find(|entry| entry.row == row && !entry.hidden)
            .map(|entry| entry.text.as_str())
    }

    /// The text of the most recent settled result, for the reply the
    /// line surface prints.
    ///
    /// `since` is the transcript row the turn started at: a reply
    /// must never echo an earlier turn's result, the same rule the
    /// assistant lines follow.
    ///
    /// The text is the executor's own, whole and untrimmed — the
    /// bytes the pipe has always printed are the bytes the executor
    /// produced.
    pub fn last_result_text(&self, since: usize) -> Option<&str> {
        self.results
            .iter()
            .rev()
            .find(|entry| entry.row >= since && !entry.hidden)
            .map(|entry| entry.text.as_str())
    }

    pub fn call_result_text(&self, row: usize) -> Option<&str> {
        self.results
            .iter()
            .find(|entry| entry.row == row)
            .map(|entry| entry.text.as_str())
    }

    /// The reply a turn that recorded these lines settles with.
    ///
    /// The assistant's own text is the answer. A turn that ended on
    /// a call has no assistant text of its own, and the call's result
    /// is what the operator was shown — so the result answers, in the
    /// order the transcript put it in. A slash read reports through a
    /// system line, and the approval note that trails a call's output
    /// is not an answer at all.
    ///
    /// `since` is the transcript row the turn started at: a reply
    /// must never echo an earlier turn's result, the same rule the
    /// assistant lines follow.
    pub fn settled_reply(&self, since: usize) -> Option<String> {
        let lines = self.lines.get(since..).unwrap_or_default();
        // A round that streamed nothing — a follow-up the model
        // answered with silence after its tool result — still leaves
        // its line behind, empty. The answer is the last thing
        // *said*, not the last line opened, so blank lines do not
        // shadow earlier text. A turn whose every line is blank keeps
        // its blank reply: nothing was said at all.
        let spoken = lines
            .iter()
            .rev()
            .find(|line| line.role == Role::Assistant && !line.text.trim().is_empty());
        let assistant = lines.iter().rev().find(|line| line.role == Role::Assistant);
        spoken
            .or(assistant)
            .map(|line| line.text.clone())
            .or_else(|| self.last_result_text(since).map(str::to_string))
            .or_else(|| {
                lines
                    .iter()
                    .rev()
                    .find(|line| line.role == Role::System && !line.text.starts_with("[approval "))
                    .map(|line| line.text.clone())
            })
    }

    /// Whether the turn that recorded these lines recorded an answer
    /// at all.
    ///
    /// The same three shapes the reply is drawn from: the assistant's
    /// text, a call's result, or a slash read's system line. A turn
    /// that ended on a call recorded an answer — the output the
    /// operator was shown — even though it has no assistant line.
    pub fn recorded_since(&self, since: usize) -> bool {
        let lines = self.lines.get(since..).unwrap_or_default();
        lines.iter().any(|line| {
            line.role == Role::Assistant
                || (line.role == Role::System && !line.text.starts_with("[approval "))
        }) || self.last_result_text(since).is_some()
    }

    pub fn begin_assistant(&mut self) {
        self.re_stick();
        self.bump_revision(self.lines.len());
        self.lines.push(ChatLine {
            role: Role::Assistant,
            text: String::new(),
        });
    }

    pub fn restart_assistant(&mut self) {
        if self
            .lines
            .last()
            .is_some_and(|line| line.role == Role::Assistant)
        {
            if let Some(line) = self.lines.last_mut() {
                line.text.clear();
            }
            self.bump_revision(self.lines.len().saturating_sub(1));
        }
    }

    /// The full text of the most recent assistant line, or `None`
    /// when no assistant turn has streamed yet. This is the
    /// `/copy` source: a slash that wants the last answer the
    /// operator saw.
    ///
    /// The search walks the transcript in reverse because the
    /// assistant is the role that *appends*; the last `Role::Assistant`
    /// line is by construction the most recent answer, even after
    /// several user messages and after a streaming restart that
    /// cleared the partial text in place.
    pub fn last_assistant_text(&self) -> Option<String> {
        self.lines
            .iter()
            .rev()
            .find(|line| line.role == Role::Assistant)
            .map(|line| line.text.clone())
    }

    pub fn append_chunk(&mut self, chunk: &str) {
        self.re_stick();
        if !self
            .lines
            .last()
            .is_some_and(|line| line.role == Role::Assistant)
        {
            self.begin_assistant();
        }
        if let Some(line) = self.lines.last_mut() {
            line.text.push_str(chunk);
            // The row count is keyed on the revision, and a streamed
            // answer changes what its rows wrap to without changing how
            // many lines there are.
            self.bump_revision(self.lines.len().saturating_sub(1));
        }
    }

    /// Records a call's status, and nothing else.
    ///
    /// The subject and the reason are facts the caller that knows them
    /// writes; a later status update — another call of the same tool,
    /// say — must not wipe them.
    pub fn set_tool(&mut self, name: &str, status: ToolStatus) {
        if !self.tools.iter().any(|row| row.name == name) {
            self.tools.push(ToolRow {
                name: name.to_string(),
                status,
                subject: String::new(),
                reason: String::new(),
                took: None,
            });
        }
        if let Some(row) = self.tools.iter_mut().find(|row| row.name == name) {
            row.status = status;
        }
    }

    /// Records a call in the strip: where it stands, what it acted on,
    /// and — when it failed — why.
    ///
    /// The subject is the call's own, so the row says what the call
    /// did rather than only which tool did it. An empty subject is
    /// kept as an empty subject: a row that named a path it does not
    /// have would be worse than a row that names none.
    ///
    /// The reason belongs to a failure. A call that is not failing has
    /// no reason to show, so a row that once failed and then ran again
    /// does not keep the old reason next to the new outcome.
    pub fn set_tool_detail(&mut self, name: &str, status: ToolStatus, subject: &str, reason: &str) {
        if !self.tools.iter().any(|row| row.name == name) {
            self.tools.push(ToolRow {
                name: name.to_string(),
                status,
                subject: String::new(),
                reason: String::new(),
                took: None,
            });
        }
        let Some(row) = self.tools.iter_mut().find(|row| row.name == name) else {
            return;
        };
        row.status = status;
        if !subject.is_empty() {
            row.subject = subject.to_string();
        }
        // A row that is being described again is a call that has not
        // settled: the old duration must not sit next to it.
        row.took = None;
        row.reason = if status == ToolStatus::Failed {
            reason.to_string()
        } else {
            String::new()
        };
    }

    /// Records that the call named settled, and how long it took.
    ///
    /// The duration is a fact at settle time: it needs no clock here,
    /// because the caller measured it. A row that is running again has
    /// no settled duration, so the detail setter clears it and this is
    /// the only place one is written.
    pub fn settle_tool(&mut self, name: &str, status: ToolStatus, took: Duration) {
        if !self.tools.iter().any(|row| row.name == name) {
            self.tools.push(ToolRow {
                name: name.to_string(),
                status,
                subject: String::new(),
                reason: String::new(),
                took: Some(took),
            });
        }
        let Some(row) = self.tools.iter_mut().find(|row| row.name == name) else {
            return;
        };
        row.status = status;
        row.took = Some(took);
    }

    /// Records why a call failed, on the row that call owns.
    ///
    /// The reason arrives after the call settles — the executor
    /// produces it — so it is written onto a row that already exists
    /// rather than creating one.
    pub fn set_tool_reason(&mut self, name: &str, reason: &str) {
        if let Some(row) = self.tools.iter_mut().find(|row| row.name == name) {
            row.reason = reason.to_string();
        }
    }

    pub fn show_error(&mut self, text: &str) {
        self.banner = Some(Banner::Error(text.to_string()));
    }

    pub fn show_cancelled(&mut self, text: &str) {
        self.banner = Some(Banner::Cancelled(text.to_string()));
    }

    pub fn clear_banner(&mut self) {
        self.banner = None;
    }

    pub fn show_permission(
        &mut self,
        tool: &str,
        detail: &str,
        session_grant: bool,
        destructive: bool,
    ) {
        self.permission = Some(PermissionPrompt {
            tool: tool.to_string(),
            detail: detail.to_string(),
            session_grant,
            destructive,
        });
    }

    pub fn clear_permission(&mut self) {
        self.permission = None;
    }

    pub fn show_question(&mut self, question: &str, options: Vec<(String, String)>) {
        self.question = Some(QuestionPrompt {
            question: question.to_string(),
            options,
            draft: String::new(),
        });
    }

    pub fn set_question_draft(&mut self, draft: &str) {
        if let Some(prompt) = self.question.as_mut() {
            prompt.draft = draft.to_string();
        }
    }

    pub fn clear_question(&mut self) {
        self.question = None;
    }

    pub fn set_status(&mut self, status: StatusSnapshot) {
        self.status = Some(status);
    }

    pub fn clear_transcript(&mut self) {
        self.changes = DiffView::default();
        self.re_stick();
        self.lines.clear();
        self.tools.clear();
        // The per-call rows and the approval facts belong to the lines
        // they were recorded with, the same way the results do: a row
        // that outlived its line would be a call the transcript no
        // longer shows, and a replay that rebuilt the lines without
        // clearing these would double every fact.
        self.calls.clear();
        self.approvals.clear();
        // The results belong to the rows they were attached to, and
        // the rows are gone: a result that outlived its row would be
        // a reply the transcript no longer shows.
        self.results.clear();
        self.banner = None;
        self.bump_revision(0);
    }

    pub fn undo_last_exchange(&mut self) -> bool {
        let Some(index) = self.lines.iter().rposition(|line| line.role == Role::User) else {
            return false;
        };
        let tail: Vec<ChatLine> = self.lines.split_off(index);
        // The results of the rows that were cut go with them: a
        // result whose row is gone would answer a question the
        // transcript no longer asks. Both ride the redo stack so a
        // redo restores exactly what the undo took.
        let mut kept = Vec::with_capacity(self.results.len());
        let mut dropped = Vec::new();
        for entry in std::mem::take(&mut self.results) {
            if entry.row < index {
                kept.push(entry);
            } else {
                dropped.push(entry);
            }
        }
        self.results = kept;
        if self.redo.len() >= REDO_CAP {
            self.redo.remove(0);
        }
        self.redo.push(UndoneExchange {
            index,
            lines: tail,
            results: dropped,
        });
        self.bump_revision(index);
        true
    }

    /// Restores the most recently undone exchange, or `false` when
    /// nothing is stashed. The tail splices back at the index it
    /// was cut from with its results, so annotation lines pushed
    /// after the undo keep their relative order; a new user line
    /// clears the stack, so a redo never resurrects a turn the
    /// transcript moved past. Like undo, view-only: the journal
    /// never changed.
    pub fn redo_last_exchange(&mut self) -> bool {
        let Some(undone) = self.redo.pop() else {
            return false;
        };
        let at = undone.index.min(self.lines.len());
        self.lines.splice(at..at, undone.lines);
        self.results.extend(undone.results);
        self.bump_revision(at);
        true
    }

    /// Marks the transcript as changed from `line` onwards, so that a
    /// cached row count is known to be stale below that index.
    ///
    /// The line index is kept rather than only a counter so that a stream
    /// of chunks re-counts one line instead of the session: every chunk
    /// appends to the last assistant line, and a cache that had to drop
    /// to zero on each of them would re-wrap the whole history once per
    /// chunk, which is the cost this cache exists to remove.
    ///
    /// Every cached width is marked, not just one, because the renderer
    /// asks for one width at a time and a width that was not asked for
    /// still has to learn that it went stale.
    fn bump_revision(&mut self, line: usize) {
        self.row_counts.note_changed(line);
    }

    pub fn copy_text(&self) -> String {
        let mut out = String::new();
        // Every fragment goes through `push_plain`, so the export is plain
        // by construction rather than by the good behaviour of whatever
        // happens to be on screen. See `push_plain` for why that is not
        // paranoia.
        for line in &self.lines {
            out.push_str(line.role.tag());
            push_plain(&mut out, &line.text);
            out.push('\n');
        }
        if let Some(status) = &self.status {
            out.push_str("status: ");
            push_plain(&mut out, &status.line());
            out.push('\n');
            // The strip's second line, when it has a fact to say. The
            // export carries what the screen shows, so the three
            // surfaces cannot disagree about where the session is or
            // what it has spent.
            let state = status.state.line();
            if !state.is_empty() {
                out.push_str("state: ");
                push_plain(&mut out, &state);
                out.push('\n');
            }
        }
        if !self.tools.is_empty() {
            out.push_str("tools:\n");
            for row in &self.tools {
                push_plain(&mut out, &row.name);
                out.push(' ');
                out.push_str(row.status.token());
                out.push('\n');
            }
        }
        if let Some(banner) = &self.banner {
            match banner {
                Banner::Error(text) => {
                    out.push_str("error: ");
                    push_plain(&mut out, text);
                    out.push('\n');
                }
                Banner::Cancelled(text) => {
                    out.push_str("cancelled ");
                    push_plain(&mut out, text);
                    out.push('\n');
                }
            }
        }
        if let Some(permission) = &self.permission {
            push_plain(&mut out, &permission.ask());
            out.push('\n');
        }
        out
    }
}

/// One line of a unified diff, as a *kind* rather than as text.
///
/// The kind is the whole point. A surface that has to re-read the first
/// character of a formatted line to decide whether to draw it green or
/// red is parsing a string to recover information the diff already knew
/// and threw away, and the two answers then drift: the formatter's idea of
/// a removal and the renderer's can disagree, and the disagreement is
/// invisible until someone looks at a frame.
///
/// So the structure is produced once and both surfaces read it: the
/// transport-neutral text for the approval prompt and the web projection,
/// and the per-line kind for a terminal that wants to colour them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffLine {
    /// A `---`, `+++` or `@@` header, already formatted.
    Header(String),
    /// An unchanged line, shown for context.
    Context(String),
    /// A line only the old side has.
    Removed(String),
    /// A line only the new side has.
    Added(String),
    /// The bound marker, standing in for the rest of a cut-short diff.
    Truncated,
    /// The inputs were identical, so there is nothing to show.
    NoChanges,
}

impl DiffLine {
    /// The line's text without its marker.
    ///
    /// The marker is not part of the content: a removal of `foo` reads
    /// `-foo` in a unified diff and `foo` everywhere else, and a caller
    /// that wants to show the text without the colour has to strip the
    /// marker exactly once rather than every time it redraws.
    pub fn text(&self) -> &str {
        match self {
            Self::Header(line) | Self::Context(line) | Self::Removed(line) | Self::Added(line) => {
                line
            }
            Self::Truncated => TRUNCATION_MARKER,
            Self::NoChanges => NO_CHANGES,
        }
    }
}

/// The rows a diff view shows, and where it is scrolled to.
///
/// Owned rows rather than the two texts they came from. The rows are
/// computed once when an edit is proposed, because a view that re-diffed
/// on every frame would be doing the most expensive thing in the surface
/// sixty times a second to draw the same twenty lines — and the
/// transcript's own row-count cache exists for exactly that reason.
#[derive(Debug, Default)]
pub struct DiffView {
    title: Option<String>,
    rows: Vec<DiffLine>,
    open: bool,
    scroll: u16,
}

/// The most rows a diff view will hold across every edit proposed in a
/// session.
///
/// A bound because the view accumulates: four files edited in a session
/// is four diffs, and a view that grew without one would eventually be a
/// frame nobody can scroll. The marker says where it stopped rather than
/// the rows simply ending, which is the difference between a reader who
/// knows and a reader who assumes.
pub const MAX_DIFF_ROWS: usize = 800;

impl DiffView {
    /// Two border rows and a position row frame the patch.
    pub const fn page_height(viewport_height: u16) -> u16 {
        viewport_height.saturating_sub(3)
    }

    pub fn title(&self) -> &str {
        self.title.as_deref().unwrap_or("diff")
    }

    fn replace_patch(&mut self, title: &str, patch: &str) {
        self.title = Some(title.to_string());
        self.rows.clear();
        let mut in_hunk = false;
        for line in patch.lines() {
            if self.rows.len() == MAX_DIFF_ROWS {
                self.rows.pop();
                self.rows.push(DiffLine::Truncated);
                break;
            }
            let row = if line.starts_with("diff ") {
                in_hunk = false;
                DiffLine::Header(line.into())
            } else if line.starts_with("@@") {
                in_hunk = true;
                DiffLine::Header(line.into())
            } else if in_hunk {
                match line.as_bytes().first() {
                    Some(b'+') => DiffLine::Added(line[1..].into()),
                    Some(b'-') => DiffLine::Removed(line[1..].into()),
                    Some(b' ') => DiffLine::Context(line[1..].into()),
                    _ => DiffLine::Context(line.into()),
                }
            } else {
                DiffLine::Context(line.into())
            };
            self.rows.push(row);
        }
        self.open = true;
        self.scroll = 0;
    }

    /// Appends one file's diff, opening the view.
    pub fn show(&mut self, path: &str, old: &str, new: &str) {
        for line in diff_lines(path, old, new) {
            if self.rows.len() >= MAX_DIFF_ROWS {
                break;
            }
            self.rows.push(line);
        }
        if self.rows.len() >= MAX_DIFF_ROWS {
            self.rows.truncate(MAX_DIFF_ROWS.saturating_sub(1));
            self.rows.push(DiffLine::Truncated);
        }
        self.open = true;
        self.scroll = 0;
    }

    /// Opens the view on what it already holds.
    ///
    /// Separate from [`Self::show`] because `/diff` is asked for after the
    /// fact: the edits were recorded when they happened, and the command
    /// only decides whether anyone is looking at them now.
    pub fn open(&mut self) {
        if !self.rows.is_empty() {
            self.open = true;
            self.scroll = 0;
        }
    }

    /// Drops rows from `len` on, retracting a rejected proposal: a
    /// declined diff never applied, so `/diff` must not show it later.
    /// The overlay's open state is the caller's (rejection closes,
    /// approval leaves it on the applied change).
    ///
    /// `scroll` is reset to zero alongside the truncation, matching
    /// `show` and `open` — a scroll the caller set against the old,
    /// longer row list now points past the end of the new list, and
    /// `draw_diff`'s `.skip(scroll)` would render a blank body and a
    /// nonsense position label. The cheap, consistent fix is the
    /// same reset the other entry points use, so any caller that
    /// shrinks without closing (today: none in the workspace; the
    /// one caller at `crates/cli/src/session.rs:4170` does close
    /// after) still gets a sane view.
    pub fn truncate_rows(&mut self, len: usize) {
        self.rows.truncate(len);
        self.scroll = 0;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.scroll = 0;
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn rows(&self) -> &[DiffLine] {
        &self.rows
    }

    pub fn scroll(&self) -> u16 {
        self.scroll
    }

    /// Moves the window, clamped to what the rows can actually scroll —
    /// a window that can be pushed past its own end shows blank space,
    /// which reads as an empty diff rather than as the end of one.
    pub fn scroll_by(&mut self, rows: i16, height: u16) {
        let target = i32::from(self.scroll) + i32::from(rows);
        self.scroll = target.clamp(0, i32::from(self.reach(height))) as u16;
    }

    pub fn scroll_to(&mut self, row: u16, height: u16) {
        self.scroll = row.min(self.reach(height));
    }

    fn reach(&self, height: u16) -> u16 {
        u16::try_from(self.rows.len())
            .unwrap_or(u16::MAX)
            .saturating_sub(height)
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
}

/// One command, as the help overlay shows it.
///
/// Data, not text. The registry already knows the category, the surface,
/// the trust marker and whether a command is destructive, and a renderer
/// that had to recover any of that from a formatted line would be parsing
/// a string to recover what was known already — the same trap
/// [`DiffLine`] exists to close on the other side of this view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelpEntry {
    /// The category heading this entry sits under, e.g. `Navigation`.
    pub category: String,
    /// The canonical command name, without its leading slash.
    pub name: String,
    /// The argument hint, or empty for a command that takes none.
    pub argument: String,
    /// One line saying what the command does.
    pub summary: String,
    /// Which surface resolves it: `session` or `argv`.
    pub surface: String,
    /// Its trust marker: `builtin`, `approval`, `project`, …
    pub trust: String,
    /// Whether execution may destroy user or journal state.
    pub destructive: bool,
}

impl HelpEntry {
    /// The discoverability markers, as one string.
    ///
    /// Shared by the overlay and the plain-text `/help` so the two cannot
    /// describe the same command differently — which is exactly the drift
    /// this type is here to prevent, and the one a reader would notice
    /// only by comparing the two.
    pub fn markers(&self) -> String {
        format!(
            "surface={}; trust={}{}",
            self.surface,
            self.trust,
            if self.destructive {
                "; destructive"
            } else {
                ""
            }
        )
    }
}

/// The command reference, and where it is scrolled to.
///
/// Entries rather than rows, because the grouping is already decided: the
/// registry hands them over sorted by category and then by name, and a
/// renderer that re-grouped them would be the second ordering. The panel
/// draws a heading whenever the category changes, which is what the sorted
/// order is for.
#[derive(Debug, Default)]
pub struct HelpView {
    entries: Vec<HelpEntry>,
    open: bool,
    scroll: u16,
}

impl HelpView {
    /// Replaces the entries and opens the view.
    pub fn show(&mut self, entries: Vec<HelpEntry>) {
        self.entries = entries;
        self.open = true;
        self.scroll = 0;
    }

    /// Opens the view on what it already holds, as `/diff` does for the
    /// edits already recorded.
    pub fn open(&mut self) {
        self.open = true;
        self.scroll = 0;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.scroll = 0;
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn entries(&self) -> &[HelpEntry] {
        &self.entries
    }

    pub fn scroll(&self) -> u16 {
        self.scroll
    }

    /// How many rows the overlay will draw.
    ///
    /// Must count **exactly** what the panel draws: one row per command,
    /// one per category heading, and the blank separator the panel puts
    /// before every heading after the first. Counting only the commands
    /// and the headings makes this number smaller than the panel, and
    /// everything derived from it then lies — the position label undercounts
    /// what is on screen and the scroll bound stops one row short of the
    /// bottom. It is the same shape as the transcript's row count drifting
    /// from the rows it draws, which is why it is spelled out here rather
    /// than left to whoever writes the renderer.
    ///
    /// A count rather than a `rows()` accessor, because a row accessor
    /// would build the Vec the renderer is about to build anyway, and the
    /// scroll bound is asked on every keystroke while the rows are needed
    /// on every frame.
    pub fn row_count(&self) -> usize {
        let mut rows = 0usize;
        let mut category: Option<&str> = None;
        for entry in &self.entries {
            if category != Some(entry.category.as_str()) {
                category = Some(entry.category.as_str());
                // The separator is not drawn before the very first
                // heading, so a list that has never scrolled has no blank
                // row at the top of it.
                if rows > 0 {
                    rows += 1;
                }
                rows += 1;
            }
            rows += 1;
        }
        rows
    }

    /// Moves the window, clamped to the rows it can actually scroll, for
    /// the same reason the diff view clamps: a window pushed past its own
    /// end shows blank space that reads as an empty list.
    pub fn scroll_by(&mut self, rows: i16, height: u16) {
        let target = i32::from(self.scroll) + i32::from(rows);
        self.scroll = target.clamp(0, i32::from(self.reach(height))) as u16;
    }

    pub fn scroll_to(&mut self, row: u16, height: u16) {
        self.scroll = row.min(self.reach(height));
    }

    fn reach(&self, height: u16) -> u16 {
        u16::try_from(self.row_count())
            .unwrap_or(u16::MAX)
            .saturating_sub(height)
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// The bound a diff body is cut to.
///
/// Named rather than left as a literal so the limit and the marker that
/// reports it cannot drift apart, and so a surface showing the marker can
/// recognise what it is looking at.
pub const MAX_DIFF_LINES: usize = 200;

/// The marker standing in for the tail of a cut-short diff.
pub const TRUNCATION_MARKER: &str = "[…diff truncated at 200 lines]";

/// What an identical pair of inputs reports instead of a whole-file diff.
pub const NO_CHANGES: &str = "(no changes)";

/// A bounded unified diff of two texts, as structure.
///
/// Bounded at [`MAX_DIFF_LINES`] body lines with three lines of context,
/// and it says so when it is cut short rather than leaving a reader with a
/// silently partial hunk.
///
/// Exact for one contiguous changed region, which is the edit case, and
/// degrading to one wide hunk for changes far apart — stated rather than
/// hidden, and the same behaviour `render_unified_diff` has always had.
/// Line-based, so no newline-at-EOF tracking.
pub fn diff_lines(name: &str, old: &str, new: &str) -> Vec<DiffLine> {
    const CONTEXT: usize = 3;
    let old_lines: Vec<&str> = old.lines().collect();
    let new_lines: Vec<&str> = new.lines().collect();
    let mut prefix = 0;
    while prefix < old_lines.len()
        && prefix < new_lines.len()
        && old_lines[prefix] == new_lines[prefix]
    {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < old_lines.len() - prefix
        && suffix < new_lines.len() - prefix
        && old_lines[old_lines.len() - 1 - suffix] == new_lines[new_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }
    if prefix == old_lines.len() && prefix == new_lines.len() {
        return vec![DiffLine::NoChanges];
    }
    let context_prefix = prefix.min(CONTEXT);
    let context_suffix = suffix.min(CONTEXT);
    let old_start = prefix - context_prefix + 1;
    let new_start = prefix - context_prefix + 1;
    let old_count = context_prefix + (old_lines.len() - prefix - suffix) + context_suffix;
    let new_count = context_prefix + (new_lines.len() - prefix - suffix) + context_suffix;
    let mut out = vec![
        DiffLine::Header(format!("--- {name}")),
        DiffLine::Header(format!("+++ {name}")),
        DiffLine::Header(format!(
            "@@ -{old_start},{old_count} +{new_start},{new_count} @@"
        )),
    ];
    let context_tail = &new_lines[new_lines.len() - suffix..];
    let body = (prefix - context_prefix)
        + (old_lines.len() - prefix - suffix)
        + (new_lines.len() - prefix - suffix)
        + context_tail.len().min(context_suffix);
    // The bound counts body lines only: the three headers are always
    // shown, so a diff cut short still says which file it is about.
    if body > MAX_DIFF_LINES {
        let mut used = 0usize;
        let take = |line: &str,
                    kind: fn(String) -> DiffLine,
                    out: &mut Vec<DiffLine>,
                    used: &mut usize| {
            if *used >= MAX_DIFF_LINES {
                return;
            }
            out.push(kind(line.to_string()));
            *used += 1;
        };
        for line in &old_lines[prefix - context_prefix..prefix] {
            take(line, DiffLine::Context, &mut out, &mut used);
        }
        for line in &old_lines[prefix..old_lines.len() - suffix] {
            take(line, DiffLine::Removed, &mut out, &mut used);
        }
        for line in &new_lines[prefix..new_lines.len() - suffix] {
            take(line, DiffLine::Added, &mut out, &mut used);
        }
        for line in context_tail.iter().take(context_suffix) {
            take(line, DiffLine::Context, &mut out, &mut used);
        }
        out.push(DiffLine::Truncated);
        return out;
    }
    for line in &old_lines[prefix - context_prefix..prefix] {
        out.push(DiffLine::Context((*line).to_string()));
    }
    for line in &old_lines[prefix..old_lines.len() - suffix] {
        out.push(DiffLine::Removed((*line).to_string()));
    }
    for line in &new_lines[prefix..new_lines.len() - suffix] {
        out.push(DiffLine::Added((*line).to_string()));
    }
    for line in context_tail.iter().take(context_suffix) {
        out.push(DiffLine::Context((*line).to_string()));
    }
    out
}

/// Render a bounded, transport-neutral unified diff for approval and
/// transcript projections. The web and CLI surfaces consume the same
/// text; neither owns a terminal renderer.
///
/// Derived from [`diff_lines`] rather than computing its own, so the text a
/// surface pastes and the structure a surface draws are the same diff.
pub fn render_unified_diff(name: &str, old: &str, new: &str) -> String {
    let mut out = String::new();
    for line in diff_lines(name, old, new) {
        match &line {
            DiffLine::Header(text) => out.push_str(text),
            DiffLine::Context(text) => {
                out.push(' ');
                out.push_str(text);
            }
            DiffLine::Removed(text) => {
                out.push('-');
                out.push_str(text);
            }
            DiffLine::Added(text) => {
                out.push('+');
                out.push_str(text);
            }
            // The marker is the last thing in a cut-short diff and the
            // only one without a trailing newline: a reader is looking at
            // it directly, not parsing a file.
            DiffLine::Truncated => {
                out.push_str(TRUNCATION_MARKER);
                continue;
            }
            DiffLine::NoChanges => {
                out.push_str(line.text());
                continue;
            }
        }
        out.push('\n');
    }
    out
}

/// Compatibility name for early adopters; new code should use `SessionView`.
pub type ChatView = SessionView;

#[cfg(test)]
mod export_tests {
    use super::*;

    fn every_section() -> SessionView {
        let mut view = SessionView::new();
        view.push_user("what does the export do?");
        view.begin_assistant();
        view.append_chunk("it gives you the source back.");
        view.set_tool("shell", ToolStatus::Done);
        view.set_tool("read", ToolStatus::Running);
        view.show_error("plugin exited 2");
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
            state: StripState {
                folder: "~/Dev/wisp".into(),
                branch: "main".into(),
                session: "parity".into(),
                tokens_in: 12_300,
                tokens_out: 4_500,
                cost_micro: 12_000,
                context_used: 12_300,
                context_window: Some(200_000),
            },
        });
        view
    }

    /// The export is exactly what it says it is: the tagged transcript,
    /// then the status line, then the strip's state line, then `tools:`,
    /// then the banner, then the permission ask.
    ///
    /// Asserted as one string rather than by `contains`, because a
    /// `contains` test passes for an export that has everything and in the
    /// wrong order, and the order is the whole contract.
    #[test]
    fn the_export_is_exactly_the_transcript_and_the_sections_after_it() {
        assert_eq!(
            every_section().copy_text(),
            "you: what does the export do?\n\
             wisp: it gives you the source back.\n\
             status: loadout default · trust trusted · policy ask · run streaming · local/none\n\
             state: ~/Dev/wisp · (main) · parity · ↑12k ↓4.5k · $0.012 · 6.2%/200k\n\
             tools:\n\
             shell done\n\
             read running\n\
             error: plugin exited 2\n\
             y allow for this session / n deny: allow shell rm -rf /tmp/x? [destructive]\n"
        );
    }

    /// The strip groups with `·` and fuses the live pair and the
    /// phase/state word; empty fields vanish instead of printing bare
    /// labels. One source feeds the strip, `/status`, and the export.
    #[test]
    fn status_line_groups_segments_and_fuses_pairs() {
        let full = StatusSnapshot {
            loadout: "coding".into(),
            provider: "loopback".into(),
            model: "smoke".into(),
            trust: "undecided".into(),
            policy: "ask".into(),
            phase: "run".into(),
            status: "idle".into(),
            hints: "/help".into(),
            ..StatusSnapshot::default()
        };
        assert_eq!(
            full.line(),
            "loadout coding · trust undecided · policy ask · run idle · /help · loopback/smoke"
        );
        let sparse = StatusSnapshot {
            model: "m".into(),
            status: "ready".into(),
            ..StatusSnapshot::default()
        };
        assert_eq!(
            sparse.line(),
            "ready · m",
            "the pair is rightmost even when sparse"
        );
        assert_eq!(StatusSnapshot::default().line(), "");
    }

    /// The approval prompt states the grant scope and marks the risk:
    /// `y` is a session grant for tools, a single answer for imports,
    /// and destructive tools say so at decision time.
    #[test]
    fn approval_prompt_states_grant_scope_and_marks_risk() {
        let session = PermissionPrompt {
            tool: "shell".into(),
            detail: "rm -rf /tmp/x".into(),
            session_grant: true,
            destructive: true,
        };
        assert_eq!(
            session.ask(),
            "y allow for this session / n deny: allow shell rm -rf /tmp/x? [destructive]"
        );
        let calm = PermissionPrompt {
            tool: "read".into(),
            detail: "notes.txt".into(),
            session_grant: true,
            destructive: false,
        };
        assert_eq!(
            calm.ask(),
            "y allow for this session / n deny: allow read notes.txt?"
        );
        let once = PermissionPrompt {
            tool: "import".into(),
            detail: "f (3 line(s), 1 byte(s))".into(),
            session_grant: false,
            destructive: false,
        };
        assert_eq!(
            once.ask(),
            "y allow once / n deny: allow import f (3 line(s), 1 byte(s))?"
        );
    }

    /// An empty view exports as nothing at all.
    ///
    /// Not an empty line, and not a `tools:` heading with no rows: a
    /// section that exists is a section that has something in it.
    #[test]
    fn an_empty_view_exports_as_nothing() {
        assert_eq!(SessionView::new().copy_text(), "");
    }

    /// A long line exports as one line, not wrapped to the window.
    ///
    /// This is the "no wrap artifacts" half, and it is worth stating
    /// exactly what would break it: an export built from the rendered rows
    /// rather than from the source. At 40 columns this line is four rows
    /// on screen and one line here, and a reader pasting it gets the
    /// sentence back rather than the frame it was read in.
    #[test]
    fn a_line_longer_than_the_window_exports_as_one_line() {
        let sentence = "a transcript line that is much wider than any terminal \
                        the export will be pasted into, and which the surface \
                        wraps into several rows on screen";
        let mut view = SessionView::new();
        view.push_user(sentence);

        let exported = view.copy_text();
        assert_eq!(exported, format!("you: {sentence}\n"));
        assert_eq!(
            exported.lines().count(),
            1,
            "one source line is one exported line: {exported:?}"
        );
    }

    /// The markdown source comes back as written, not as the surface drew
    /// it.
    ///
    /// The markers are the model's. An answer that said `**bold**` said
    /// `**bold**`, and a reader who copies it to search for, quote, or run
    /// wants those characters back — not a cleaned string they cannot
    /// match against the original.
    #[test]
    fn the_markdown_source_exports_as_written() {
        let mut view = SessionView::new();
        view.begin_assistant();
        view.append_chunk("## Title\n**bold** and `code` and snake_case\n- a bullet");
        assert_eq!(
            view.copy_text(),
            "wisp: ## Title\n**bold** and `code` and snake_case\n- a bullet\n"
        );
    }

    /// No escape byte survives, whatever the source carried.
    ///
    /// Each case carries the export it should produce, so this asserts
    /// exact text and absence of escapes together: the text that was
    /// *around* an escape has to survive, and the escape has to go
    /// entirely — parameters and all, since dropping only the `ESC` would
    /// leave `[2J` behind as four visible characters.
    ///
    /// The inputs are real, not theoretical: a plugin runs with the
    /// user's authority and writes to a pipe, so escapes reach the view as
    /// ordinary characters in `push_user` and `append_chunk`.
    #[test]
    fn no_escape_byte_survives_into_the_export() {
        let cases = [
            ("\u{1b}[2Jcleared", "you: cleared\n"),
            ("\u{1b}[31mred\u{1b}[0m", "you: red\n"),
            ("\u{1b}]0;title\u{7}set the title", "you: set the title\n"),
            (
                "\u{1b}]8;;https://example.com\u{7}a link\u{1b}]8;;\u{7}",
                "you: a link\n",
            ),
            // A device control string is one string end to end: `payload`
            // is inside it, so it goes with it rather than surviving as
            // text the reader never meant to see.
            ("\u{1b}P1;2qpayload\u{1b}\\", "you: \n"),
            // An unterminated string runs to the end rather than being
            // half-removed, so nothing after it leaks out as text.
            ("\u{1b}]0;unterminated", "you: \n"),
            ("\u{1b}(Bplain", "you: plain\n"),
            // ESC followed by a final byte is itself a complete escape, so
            // that byte is part of the sequence rather than the start of
            // the word. Reading it as text would put a raw ESC in the paste
            // target, which is the one outcome this exists to prevent.
            ("\u{1b}alone", "you: lone\n"),
            ("\u{7}deleted", "you: deleted\n"),
            ("\u{0}nul", "you: nul\n"),
            ("bell\u{7}", "you: bell\n"),
            ("back\u{8}space", "you: backspace\n"),
            ("vertical\u{b}tab", "you: verticaltab\n"),
            // A CR is how a terminal wraps; in exported text it is noise.
            ("\r\ncrlf", "you: \ncrlf\n"),
            ("a\u{1b}[1;31;40mb\u{1b}[0mc", "you: abc\n"),
            // An escape is a 7-bit sequence, so a UTF-8 lead byte after
            // one is the start of a character the model wrote, not a
            // sequence parameter. Both arms of the scanner can otherwise
            // land mid-character and, with a fallback that returned the
            // empty string, silently delete everything after it — an
            // exported transcript that ends mid-sentence.
            ("\u{1b}\u{e9} rest", "you: \u{e9} rest\n"),
            ("\u{1b}\u{20ac} euro", "you: \u{20ac} euro\n"),
            ("\u{1b}\u{1f600} rest", "you: \u{1f600} rest\n"),
            // The two-byte arm: `ESC` plus one ASCII byte is a complete
            // escape, so the `7` goes with it, and the character starting
            // the next byte survives whole.
            ("\u{1b}7\u{e9}clair", "you: \u{e9}clair\n"),
            ("ok\u{1b}nai\u{308}ve tail", "you: okai\u{308}ve tail\n"),
            // A multi-byte character inside a real sequence, which must
            // not shift where the sequence ends.
            ("\u{1b}[1;31m\u{e9}\u{1b}[0mb", "you: \u{e9}b\n"),
        ];
        for (source, expected) in cases {
            let mut view = SessionView::new();
            view.push_user(source);
            // The same source through every section that carries text, so
            // one untaken path cannot hide behind another.
            view.begin_assistant();
            view.append_chunk(source);
            view.set_tool(source, ToolStatus::Done);
            view.show_error(source);
            view.show_permission(source, source, false, false);
            // The status line is a sixth text-carrying section and it
            // goes through the same scanner; putting an escape in one of
            // its fields is what makes that a checked claim rather than an
            // assumed one.
            view.set_status(StatusSnapshot {
                loadout: source.into(),
                provider: String::new(),
                model: String::new(),
                thinking: source.into(),
                trust: String::new(),
                policy: String::new(),
                phase: String::new(),
                status: String::new(),
                hints: String::new(),
                // The state line is a seventh text-carrying section and
                // it goes through the same scanner.
                state: StripState {
                    folder: source.into(),
                    branch: source.into(),
                    session: source.into(),
                    ..StripState::default()
                },
            });

            let exported = view.copy_text();
            assert!(
                !exported.chars().any(|character| {
                    character.is_control() && !matches!(character, '\n' | '\t')
                }),
                "{source:?} exported with a control byte left in it: {exported:?}"
            );
            assert!(
                !exported.contains('\u{1b}'),
                "{source:?} exported an escape byte: {exported:?}"
            );
            assert!(
                exported.starts_with(expected),
                "{source:?} should export {expected:?}, not {:?}",
                exported.lines().next().unwrap_or_default()
            );
            // The permission line carries the source as its tool and
            // detail, so it is checked by its fixed prefix rather than by
            // the shape it takes when both fields are empty.
            for section in [
                "wisp: ",
                "status: loadout ",
                " done",
                "error: ",
                "y allow once / n deny: allow ",
            ] {
                assert!(
                    exported.contains(section),
                    "{source:?} lost a section: {exported:?}"
                );
            }
        }
    }

    /// Tab and newline are the export's own structure and are kept.
    ///
    /// They are the two control characters a model can legitimately mean,
    /// and a "strip all control bytes" implementation would silently
    /// delete them: a tab-aligned table pasted without its tabs, and a
    /// multi-line answer pasted as one run-on line.
    #[test]
    fn tab_and_newline_survive_the_export() {
        let mut view = SessionView::new();
        view.push_user("name\tvalue\nsecond line");
        assert_eq!(view.copy_text(), "you: name\tvalue\nsecond line\n");
    }

    /// An empty picker's Enter must not fall into the command arm.
    /// Reachable through `open_resume_picker` when `list_saved_sessions`
    /// yields no rows: the typed text would dispatch as an unknown
    /// slash line (e.g. `/resume foo` -> `/foo`, or empty -> `/help`)
    /// instead of the picker's own nothing. `saved_commands.is_some()`
    /// is the fact that a picker is open, so the guard in `enter_action`
    /// returns `PaletteAction::Updated` -- no dispatch, no slash line.
    #[test]
    fn an_empty_pickers_enter_does_not_dispatch_a_slash_line() {
        let mut palette = CommandPalette::new(Vec::new());
        // Open a session picker with zero rows: the resume modal
        // when there are no saved sessions to list.
        palette.open_models(Vec::new());
        assert!(
            palette.is_model_picker(),
            "a picker is open, so the palette knows it"
        );
        // Simulate the operator typing a query that the picker
        // has no rows to match -- the same shape `list_saved_sessions`
        // producing zero entries produces.
        palette.query = "anything".to_string();
        let action = palette.enter_action();
        assert_eq!(
            action,
            PaletteAction::Updated,
            "an empty picker Enter is the picker's own no-op, not a command dispatch: {action:?}"
        );
        // Empty query too: the previous code dispatched `/help` here.
        palette.query.clear();
        let action = palette.enter_action();
        assert_eq!(
            action,
            PaletteAction::Updated,
            "an empty picker with no query is the picker's own no-op: {action:?}"
        );
    }
}

#[cfg(test)]
mod line_fit_tests {
    use super::{display_width, StatusSnapshot};

    /// The strip's fit check is the only path between the snapshot's
    /// fitted wording and the renderer's `Paragraph` clip, and the
    /// rest of the surface measures width in display columns. The
    /// old `line.chars().count()` agreed with a terminal only when
    /// every glyph was narrow; one wide ideograph was worth 1 char
    /// and 2 columns, so a strip the old check said fit could be up
    /// to N columns wider than the terminal — and the `Paragraph`
    /// clip at the last cell then removed the tail of the live
    /// `provider/model` pair, the one field the drop order exists
    /// to keep standing. This test pins the contract: a provider
    /// name with a CJK ideograph makes the strip one column too
    /// narrow, and the fit check now sees that and drops the cap
    /// fields that don't fit, leaving the pair.
    #[test]
    fn a_wide_glyph_in_a_provider_name_makes_the_strip_drop_a_field() {
        // `ranked_fields` formats each field as `"<label> <value>"`
        // so the values are just the names and the labels come
        // from the formatter. The pair is `"<provider>/<model>"`
        // with no spaces, so a CJK provider + CJK model is 4
        // ideographs + 1 slash = 5 chars / 2*4 + 1 = 9 cols.
        let wide = StatusSnapshot {
            provider: "中文".into(),
            model: "模型".into(),
            policy: "ask".into(),
            trust: "trusted".into(),
            ..StatusSnapshot::default()
        };
        // Cap fields in display order (`is_cap_field`):
        //   "trust trusted"   — 13 chars / 13 cols
        //   "policy ask"      — 10 chars / 10 cols
        //   "中文/模型"        —  5 chars /  9 cols
        // Joined: "trust trusted · policy ask · 中文/模型"
        //   chars: 13 + 3 + 10 + 3 + 5        = 34
        //   cols:  13 + 3 + 10 + 3 + 9        = 38
        // At width 35 the old check (chars) said the full strip
        // fit; the new check (cols) sees 38 > 35 and drops cap
        // fields until the survivors fit. The drop order is trust,
        // then policy, then the live pair.
        let full = wide
            .ranked_fields()
            .iter()
            .map(|(_, text)| text.clone())
            .collect::<Vec<_>>()
            .join(" · ");
        assert!(
            full.chars().count() <= 35,
            "fixture sanity: chars().count() must be <= 35 so the old              code returned the full strip; got chars={} cols={}: {full:?}",
            full.chars().count(),
            display_width(&full)
        );
        assert!(
            display_width(&full) > 35,
            "fixture sanity: display_width must be > 35 so the new code              drops a field; got chars={} cols={}: {full:?}",
            full.chars().count(),
            display_width(&full)
        );

        // The fix: at width 35, the cap fields (13 + 10 cols) plus
        // the live pair (9 cols) plus separators (6 cols) is 38
        // cols > 35, so the fit drops trust, then policy, keeping
        // the live pair. The renderer no longer clips.
        let fitted = wide.line_fit(35);
        assert!(
            fitted.contains("中文/模型"),
            "the live pair must survive the fit: {fitted:?}"
        );
        assert!(
            !fitted.contains("trust trusted"),
            "the fit must drop trust before the live pair: {fitted:?}"
        );
        assert!(
            display_width(&fitted) <= 35,
            "the fitted line must fit in 35 display columns, not 35              chars: got cols={} for {fitted:?}",
            display_width(&fitted)
        );
    }

    /// ASCII-only setups are unaffected by the fix: char count and
    /// display width agree, so the drop decisions are identical
    /// to the old code.
    #[test]
    fn ascii_only_strips_are_unaffected_by_the_column_aware_fit() {
        let snap = StatusSnapshot {
            loadout: "coding".into(),
            provider: "loopback".into(),
            model: "gpt-x".into(),
            policy: "policy ask".into(),
            trust: "trust trusted".into(),
            ..StatusSnapshot::default()
        };
        for width in [20, 40, 80] {
            let fitted = snap.line_fit(width);
            let cols = display_width(&fitted);
            // For ASCII, display_width equals char count, so a
            // strip that fits in `width` chars by definition fits
            // in `width` columns too. Width 10 is skipped because
            // it is narrower than the live pair itself (14 cols),
            // and `line_fit` correctly returns the pair even when
            // it does not fit (the single-kept-field guard).
            assert!(
                cols <= width,
                "ASCII strip must fit in {width} cols: got {cols} for {fitted:?}"
            );
            assert!(
                fitted.chars().count() <= width,
                "ASCII strip must also fit in {width} chars: {} for {fitted:?}",
                fitted.chars().count()
            );
        }
    }

    /// The display_width helper itself, pinned for the wide set the
    /// audit names. This is what a future audit hits first if a
    /// regression creeps in through a `char` literal change or a
    /// dropped range. The values are exactly the UAX-11 column
    /// counts for the listed code points.
    #[test]
    fn display_width_counts_wide_and_narrow_code_points_per_uax_11() {
        // Narrow: 1 column each.
        assert_eq!(display_width("a"), 1);
        assert_eq!(display_width("Z"), 1);
        assert_eq!(display_width(" "), 1);
        assert_eq!(display_width("\"hi\""), 4);
        // Wide: 2 columns each — the audit's reachable trigger.
        assert_eq!(display_width("中"), 2);
        assert_eq!(display_width("あ"), 2);
        assert_eq!(display_width("한"), 2);
        assert_eq!(display_width("한글"), 4);
        // CJK main block: U+4E00..=U+9FFF.
        assert_eq!(display_width("\u{4e00}"), 2);
        assert_eq!(display_width("\u{9fff}"), 2);
        // Fullwidth ASCII: U+FF01..=U+FF5E.
        assert_eq!(display_width("\u{ff21}"), 2);
        assert_eq!(display_width("\u{ff5e}"), 2);
        // Emoji blocks.
        assert_eq!(display_width("\u{1f600}"), 2);
        // Mixed: 2 + 1 + 2 = 5.
        assert_eq!(display_width("中aあ"), 5);
        // Empty: 0.
        assert_eq!(display_width(""), 0);
    }
}

#[cfg(test)]
mod strip_state_tests {
    use super::{display_width, StripState};

    /// Every fact the state line can carry, all of them present.
    fn full() -> StripState {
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

    /// The state line says every fact it knows, in the reference
    /// implementation's shapes: the branch in parentheses, the tokens
    /// with their arrows, the cost in dollars, and the context as a
    /// percentage of the window it fills.
    #[test]
    fn the_state_line_carries_every_fact_it_knows() {
        assert_eq!(
            full().line(),
            "~/Dev/wisp · (main) · parity · ↑12k ↓4.5k · $0.012 · 6.2%/200k"
        );
    }

    /// An unknown fact leaves no label behind: the strip's rule for
    /// the identity line is the strip's rule for the state line.
    #[test]
    fn an_unknown_fact_leaves_no_label_behind() {
        let empty = StripState::default();
        assert_eq!(empty.line(), "");
        assert!(empty.is_empty());

        // One fact at a time: each is the whole line when it is the
        // only one there is.
        let folder = StripState {
            folder: "~/Dev/wisp".into(),
            ..StripState::default()
        };
        assert_eq!(folder.line(), "~/Dev/wisp");
        let branch = StripState {
            branch: "main".into(),
            ..StripState::default()
        };
        assert_eq!(branch.line(), "(main)");
        let tokens = StripState {
            tokens_in: 900,
            ..StripState::default()
        };
        assert_eq!(tokens.line(), "↑900");
        let cost = StripState {
            cost_micro: 12_000,
            ..StripState::default()
        };
        assert_eq!(cost.line(), "$0.012");
    }

    /// The gauge needs both halves: a context with no window to fill
    /// says nothing, so it drops out rather than print a bare
    /// percentage.
    #[test]
    fn the_gauge_needs_both_halves() {
        let no_window = StripState {
            context_used: 12_300,
            ..StripState::default()
        };
        assert_eq!(
            no_window.line(),
            "",
            "a context with no window says nothing"
        );

        let zero_window = StripState {
            context_used: 12_300,
            context_window: Some(0),
            ..StripState::default()
        };
        assert_eq!(zero_window.line(), "", "a zero window is not a window");

        let full_context = StripState {
            context_used: 200_000,
            context_window: Some(200_000),
            ..StripState::default()
        };
        assert_eq!(full_context.line(), "100.0%/200k");
    }

    /// A narrow strip keeps the place and drops the spend: the
    /// reference implementation's footer keeps the folder and the
    /// branch on its own line and truncates the stats.
    #[test]
    fn the_state_line_drops_the_spend_before_the_place() {
        let state = full();
        // The whole line is 62 columns.
        assert_eq!(display_width(&state.line()), 62);
        // At 60 the gauge goes first.
        assert_eq!(
            state.line_fit(60),
            "~/Dev/wisp · (main) · parity · ↑12k ↓4.5k · $0.012"
        );
        // At 48 the cost goes with it.
        assert_eq!(
            state.line_fit(48),
            "~/Dev/wisp · (main) · parity · ↑12k ↓4.5k"
        );
        // At 39 the tokens go next.
        assert_eq!(state.line_fit(39), "~/Dev/wisp · (main) · parity");
        // At 26 the session name goes, and the branch stays.
        assert_eq!(state.line_fit(26), "~/Dev/wisp · (main)");
        // At 17 the branch goes and the folder is alone.
        assert_eq!(state.line_fit(17), "~/Dev/wisp");
    }

    /// A field is dropped whole: the state line never clips a word.
    #[test]
    fn the_state_line_drops_whole_fields() {
        const FIELDS: [&str; 6] = [
            "~/Dev/wisp",
            "(main)",
            "parity",
            "↑12k ↓4.5k",
            "$0.012",
            "6.2%/200k",
        ];
        let state = full();
        for width in 0..=80 {
            let fitted = state.line_fit(width);
            for part in fitted.split(" · ") {
                assert!(
                    FIELDS.contains(&part) || part == "…/wisp" || part == "wisp",
                    "at width {width} a field was clipped: {part:?} in {fitted:?}"
                );
            }
            if width >= 4 {
                assert!(
                    display_width(&fitted) <= width,
                    "at width {width} the line does not fit: {fitted:?}"
                );
            }
        }
    }

    /// The folder is the last field to go, and when it is alone it
    /// shortens from the head: a path's tail names the project.
    #[test]
    fn the_folder_shortens_from_the_head_when_it_is_alone() {
        let state = StripState {
            folder: "~/Dev/wisp".into(),
            ..StripState::default()
        };
        assert_eq!(state.line_fit(8), "…/wisp");
        assert_eq!(state.line_fit(3), "wisp");
    }

    /// The token counts are written in the reference implementation's
    /// shapes: whole numbers below a thousand, one decimal below ten
    /// thousand, whole thousands below a million.
    #[test]
    fn the_token_counts_are_written_in_the_reference_shapes() {
        let tokens = |in_: u64, out: u64| {
            StripState {
                tokens_in: in_,
                tokens_out: out,
                ..StripState::default()
            }
            .line()
        };
        assert_eq!(tokens(999, 0), "↑999");
        assert_eq!(tokens(1_000, 0), "↑1.0k");
        assert_eq!(tokens(9_999, 0), "↑10.0k");
        assert_eq!(tokens(12_300, 4_500), "↑12k ↓4.5k");
        assert_eq!(tokens(123_400, 0), "↑123k");
        assert_eq!(tokens(1_234_000, 0), "↑1.2M");
        assert_eq!(tokens(12_340_000, 0), "↑12M");
        // One side billing nothing leaves no arrow for it.
        assert_eq!(tokens(0, 42), "↓42");
    }
}

#[cfg(test)]
mod diff_view_tests {
    use super::DiffView;

    /// `truncate_rows` shrinks the row list, but the audit found it
    /// left `scroll` untouched. A scroll the caller set against the
    /// old, longer row list now points past the end of the new list,
    /// and `draw_diff`'s `.skip(scroll)` (retired renderer, now at
    /// `archive/tui/retirement-20261029/crates/tuilib/src/render.rs:91`)
    /// turns the stale offset into a blank body and a nonsense
    /// position label. The fix resets `scroll` to 0 alongside the
    /// truncation, matching `show` and `open` (`view.rs:2214, 2231`).
    /// This test pins the contract end-to-end.
    #[test]
    fn truncate_rows_resets_a_stale_scroll_so_the_render_window_still_fits() {
        let mut diff = DiffView::default();
        // Build a multi-row diff. `show` resets scroll to 0.
        diff.show(
            "a.txt",
            "old1\nold2\nold3\nold4\n",
            "new1\nnew2\nnew3\nnew4\n",
        );
        // Push the scroll past row 0 using `scroll_to(row, height)`
        // with `height = 1`, which gives `reach = rows.len() - 0`,
        // so the clamp upper is the row count and the target is
        // accepted. With `scroll_by(3, 100)`, `reach(100)` is
        // `rows.len() - 99` which saturates to 0 and clamps the
        // target to 0, so `scroll_by` is a no-op — `scroll_to`
        // is the right tool here.
        diff.scroll_to(2, 1);
        let before = diff.scroll();
        assert!(before > 0, "fixture sanity: scroll must move: {before}");

        // Now shrink the row list without closing. The fix resets
        // scroll to 0; the old code left it at the stale value, so
        // `draw_diff`'s `.skip(scroll)` would render a blank body.
        // Truncate to 0 rows: a scroll that was 2 is now stale
        // because there are zero rows, and `.skip(2)` on an empty
        // iterator is a blank body with the audit's "nonsense
        // position label".
        diff.truncate_rows(0);
        assert_eq!(
            diff.scroll(),
            0,
            "truncate_rows must reset a now-stale scroll: got {}",
            diff.scroll()
        );
        assert_eq!(diff.rows().len(), 0, "rows were truncated to 0");
    }

    /// The reset is symmetric: `truncate_rows` from a scroll=0 view
    /// is a no-op for scroll, and truncating to the current length
    /// is a no-op for rows.
    #[test]
    fn truncate_rows_is_a_noop_for_scroll_when_scroll_was_already_zero() {
        let mut diff = DiffView::default();
        diff.show("a.txt", "x\ny\nz\n", "1\n2\n3\n");
        assert_eq!(diff.scroll(), 0, "fixture sanity: show resets scroll");
        diff.truncate_rows(2);
        assert_eq!(diff.scroll(), 0, "scroll stays 0 when it was already 0");
    }
}

#[cfg(test)]
mod completion_rows_tests {
    use super::{
        clamp_completion_rows, SessionView, DEFAULT_COMPLETION_ROWS, MAX_COMPLETION_ROWS,
        MIN_COMPLETION_ROWS,
    };

    /// The list's height is a setting, and the default is the height
    /// the surface has always drawn.
    #[test]
    fn the_default_height_is_the_one_the_surface_always_drew() {
        let view = SessionView::new();
        assert_eq!(view.completion_rows(), DEFAULT_COMPLETION_ROWS);
        assert_eq!(view.completion_rows(), 8);
    }

    /// The setting is a wish; the surface has the last word.
    ///
    /// Fewer than three rows is a sliver, and more than twenty is more
    /// than a small terminal has — a list that promises rows it cannot
    /// draw covers the transcript instead.
    #[test]
    fn a_height_outside_the_range_is_clamped() {
        let mut view = SessionView::new();
        view.set_completion_rows(4);
        assert_eq!(view.completion_rows(), 4, "a height in range is kept");
        view.set_completion_rows(0);
        assert_eq!(view.completion_rows(), MIN_COMPLETION_ROWS);
        view.set_completion_rows(1);
        assert_eq!(view.completion_rows(), MIN_COMPLETION_ROWS);
        view.set_completion_rows(100);
        assert_eq!(view.completion_rows(), MAX_COMPLETION_ROWS);
        assert_eq!(clamp_completion_rows(usize::MAX), MAX_COMPLETION_ROWS);
    }
}
