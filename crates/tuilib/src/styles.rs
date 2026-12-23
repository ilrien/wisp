//! Semantic role styles for the terminal surface.
//!
//! Every line on the screen belongs to one of a fixed set of *roles*
//! (assistant text, an error banner, a tool status row, ...). Each
//! role has one `StyleSpec` the renderer consults, and the spec lives
//! in a single `Roles` struct the operator can override from a file.
//! The renderer never asks for color or modifier names directly; it
//! only names a role.
//!
//! Naming follows Pi's `themes.md` convention — each role is a top
//! level field on `Roles`. Unknown roles in the user's TOML are
//! rejected with a name, not a number, and `defaults()` is the source
//! of truth for what the operator is allowed to name. The file is
//! a *partial* overlay: only the fields present in the file change,
//! everything else stays at its default. This is what makes a
//! malformed file recoverable: a typo in one role does not wipe
//! the other thirteen.
//!
//! The host machine owns the spec; providers return plain text. The
//! spec is loaded once at startup and reloaded by `/styles reload`.

use ratatui::style::{Color, Modifier, Style};

/// One role's drawing instructions. The fields are the orthogonal
/// things every caller wants: bold, italic, dim, underline, reverse,
/// foreground color, background color. Each is `None` by default and
/// `None` means "inherit from the line's own style" — so a role can
/// set only foreground without forcing bold on every line it draws.
#[derive(Debug, Clone, PartialEq)]
pub struct StyleSpec {
    pub bold: Option<bool>,
    pub italic: Option<bool>,
    pub dim: Option<bool>,
    pub underline: Option<bool>,
    pub reverse: Option<bool>,
    pub fg: Option<NamedColor>,
    pub bg: Option<NamedColor>,
}

impl StyleSpec {
    /// A blank spec that defers to the line's own style. Used for
    /// roles whose visible difference is none (`palette_foreign`
    /// before the operator customizes it).
    pub const fn blank() -> Self {
        Self {
            bold: None,
            italic: None,
            dim: None,
            underline: None,
            reverse: None,
            fg: None,
            bg: None,
        }
    }

    /// One line for `/styles show`: the set fields in file spelling
    /// (`bold fg=red`), or `default` when the spec sets nothing. An
    /// explicit `false` prints as `no-bold` and friends, so a table
    /// row the operator wrote stays visible as written.
    pub fn describe(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        for (name, flag) in [
            ("bold", self.bold),
            ("italic", self.italic),
            ("dim", self.dim),
            ("underline", self.underline),
            ("reverse", self.reverse),
        ] {
            match flag {
                Some(true) => parts.push(name.to_string()),
                Some(false) => parts.push(format!("no-{name}")),
                None => {}
            }
        }
        if let Some(fg) = self.fg {
            parts.push(format!("fg={}", fg.describe()));
        }
        if let Some(bg) = self.bg {
            parts.push(format!("bg={}", bg.describe()));
        }
        if parts.is_empty() {
            return "default".to_string();
        }
        parts.join(" ")
    }

    /// Resolve this spec over a base style: every `Some` field wins,
    /// every `None` falls through. The base is the line's own style
    /// (typically `Style::default()` for new lines).
    pub fn resolve(&self, base: Style) -> Style {
        let mut style = base;
        if self.bold == Some(true) {
            style = style.add_modifier(Modifier::BOLD);
        }
        if self.italic == Some(true) {
            style = style.add_modifier(Modifier::ITALIC);
        }
        if self.dim == Some(true) {
            style = style.add_modifier(Modifier::DIM);
        }
        if self.underline == Some(true) {
            style = style.add_modifier(Modifier::UNDERLINED);
        }
        if self.reverse == Some(true) {
            style = style.add_modifier(Modifier::REVERSED);
        }
        if let Some(fg) = self.fg {
            style = style.fg(fg.into());
        }
        if let Some(bg) = self.bg {
            style = style.bg(bg.into());
        }
        style
    }
}

/// The fifteen named colors ratatui's palette distinguishes from
/// `Rgb`, plus the `Reset` escape that forces the terminal's own
/// default and the `Rgb` variant that carries an exact
/// `#rrggbb` triplet.
///
/// The set is closed: a name that is not one of these is not a
/// colour, and the parser refuses it and keeps the default. New
/// variants here need a matching TOML spelling.
///
/// [`NamedColor::Reset`] is not a palette color; it is the only
/// spelling for "no color at all". A theme that wants to be
/// monochrome needs it, because the grammar's `None` means
/// "inherit whatever the default table set", which is how a
/// monochrome theme otherwise picks up the default `Cyan`/
/// `Green`/`DarkGray` and stops being monochrome.
///
/// [`NamedColor::Rgb`] exists because the theme files are shared
/// with the line surface, whose grammar already paints a `#rrggbb`
/// colour exactly rather than as the nearest of the terminal's
/// sixteen. A theme that asks for teal has to get teal on both
/// surfaces, or the same file means two different things.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NamedColor {
    /// The terminal's own default for the slot: the escape hatch a
    /// monochrome theme uses to paint no color at all.
    Reset,
    /// An exact 24-bit colour, spelled `#rrggbb` in a theme file.
    Rgb(u8, u8, u8),
    Black,
    Red,
    Green,
    Yellow,
    Blue,
    Magenta,
    Cyan,
    White,
    Gray,
    DarkGray,
    LightRed,
    LightGreen,
    LightYellow,
    LightBlue,
    LightMagenta,
    LightCyan,
}

impl NamedColor {
    /// Parse one of the sixteen colors, the `reset` escape, or a
    /// `#rrggbb` triplet (case-insensitive, dash or underscore
    /// between words).
    /// `None` means the user typed something else; the caller keeps
    /// the default color for the field.
    fn parse(name: &str) -> Option<Self> {
        use NamedColor::*;
        // An exact colour is a triplet and nothing else, so it is
        // read before the name table: `#2dd4bf` is not a word with
        // separators in it.
        if let Some(triplet) = hex_triplet(name) {
            return Some(Rgb(triplet[0], triplet[1], triplet[2]));
        }
        // Lowercase, then drop every separator the doc advertises:
        // dash, underscore, and space. The shipped theme files use
        // the no-separator form ("lightyellow"); the doc and the
        // `light_blue`/`DARK_GRAY`/`dark gray` spellings the operator
        // types both have to resolve to the same color.
        let normalized = name.to_ascii_lowercase().replace(['-', '_', ' '], "");
        Some(match normalized.as_str() {
            // The "no color at all" escape. A monochrome theme
            // cannot be written without it: the overlay's `None`
            // inherits the default table's color, so suppressing
            // that color needs a value the parse can carry.
            "reset" => Reset,
            "black" => Black,
            "red" => Red,
            "green" => Green,
            "yellow" => Yellow,
            "blue" => Blue,
            "magenta" => Magenta,
            "cyan" => Cyan,
            "white" => White,
            "gray" | "grey" => Gray,
            "darkgray" | "darkgrey" => DarkGray,
            "lightred" => LightRed,
            "lightgreen" => LightGreen,
            "lightyellow" => LightYellow,
            "lightblue" => LightBlue,
            "lightmagenta" => LightMagenta,
            "lightcyan" => LightCyan,
            _ => return None,
        })
    }
}

/// A `#rrggbb` colour as its three bytes.
///
/// A value that is not exactly six hex digits is not a colour, and
/// the named-colour path is tried instead.
fn hex_triplet(value: &str) -> Option<[u8; 3]> {
    let hex = value.trim().strip_prefix('#')?;
    if hex.len() != 6 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u8; 3];
    for (index, chunk) in hex.as_bytes().chunks(2).enumerate() {
        let text = std::str::from_utf8(chunk).ok()?;
        out[index] = u8::from_str_radix(text, 16).ok()?;
    }
    Some(out)
}

impl NamedColor {
    /// The colour in the spelling a theme file uses: a named colour
    /// by its name, an exact colour as `#rrggbb`.
    ///
    /// `/styles show` prints what the operator wrote, so an exact
    /// colour has to print as the triplet it was written as rather
    /// than as a debug rendering of the variant.
    fn describe(&self) -> String {
        match self {
            NamedColor::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
            other => format!("{other:?}").to_ascii_lowercase(),
        }
    }
}

impl From<NamedColor> for Color {
    fn from(color: NamedColor) -> Self {
        use Color::*;
        match color {
            NamedColor::Reset => Reset,
            NamedColor::Rgb(r, g, b) => Rgb(r, g, b),
            NamedColor::Black => Black,
            NamedColor::Red => Red,
            NamedColor::Green => Green,
            NamedColor::Yellow => Yellow,
            NamedColor::Blue => Blue,
            NamedColor::Magenta => Magenta,
            NamedColor::Cyan => Cyan,
            NamedColor::White => White,
            NamedColor::Gray => Gray,
            NamedColor::DarkGray => DarkGray,
            NamedColor::LightRed => LightRed,
            NamedColor::LightGreen => LightGreen,
            NamedColor::LightYellow => LightYellow,
            NamedColor::LightBlue => LightBlue,
            NamedColor::LightMagenta => LightMagenta,
            NamedColor::LightCyan => LightCyan,
        }
    }
}

/// One spec per role. The renderer pulls a role's spec by name
/// (`roles.tool_running`, `roles.banner`, ...); the user overrides
/// any of these in the styles file.
#[derive(Debug, Clone, PartialEq)]
pub struct Roles {
    pub assistant: StyleSpec,
    pub user: StyleSpec,
    pub system: StyleSpec,
    pub error: StyleSpec,
    pub cancelled: StyleSpec,
    pub tool_running: StyleSpec,
    pub tool_done: StyleSpec,
    pub tool_failed: StyleSpec,
    /// A call's row in the transcript: the tool's name and its
    /// arguments, in the conversation rather than in the strip.
    pub call: StyleSpec,
    pub approval_prompt: StyleSpec,
    pub status_strip: StyleSpec,
    pub palette_current: StyleSpec,
    pub palette_destructive: StyleSpec,
    pub palette_foreign: StyleSpec,
    pub banner: StyleSpec,
}

impl Roles {
    /// The default spec table. Every field is set, so the renderer
    /// never sees a `None`-riddled spec. Hardcoded, not parsed: there
    /// is no theme file to fail on here, so this constructor cannot
    /// panic — a future file-backed default must fail soft through
    /// the overlay loader instead of adding a parse to this path.
    pub fn defaults() -> Self {
        let fg = |color: NamedColor| StyleSpec {
            fg: Some(color),
            ..StyleSpec::blank()
        };
        // The operator's message is an accented block on an inset dark
        // field; the remaining colors carry the theme's semantic roles.
        //
        // The accent is the exact teal `dist/themes/default.toml` uses
        // (`#2dd4bf`), not the nearest of the terminal's sixteen named
        // colors: this table is the no-config fallback for the shipped
        // theme, and a fallback that renders a different color makes
        // the same theme mean two things depending on whether a file
        // was found.
        const ACCENT: NamedColor = NamedColor::Rgb(0x2d, 0xd4, 0xbf);
        let user = StyleSpec {
            bold: Some(true),
            fg: Some(ACCENT),
            bg: Some(NamedColor::Black),
            ..StyleSpec::blank()
        };
        Self {
            assistant: fg(NamedColor::White),
            user,
            system: StyleSpec {
                italic: Some(true),
                fg: Some(NamedColor::Gray),
                ..StyleSpec::blank()
            },
            error: StyleSpec {
                bold: Some(true),
                fg: Some(NamedColor::LightRed),
                ..StyleSpec::blank()
            },
            cancelled: StyleSpec {
                bold: Some(true),
                italic: Some(true),
                fg: Some(NamedColor::Yellow),
                ..StyleSpec::blank()
            },
            tool_running: StyleSpec {
                bold: Some(true),
                fg: Some(ACCENT),
                ..StyleSpec::blank()
            },
            tool_done: fg(NamedColor::LightGreen),
            tool_failed: StyleSpec {
                bold: Some(true),
                fg: Some(NamedColor::LightRed),
                ..StyleSpec::blank()
            },
            call: fg(ACCENT),
            approval_prompt: StyleSpec {
                reverse: Some(false),
                bold: Some(true),
                fg: Some(NamedColor::Black),
                bg: Some(NamedColor::LightYellow),
                ..StyleSpec::blank()
            },
            status_strip: fg(NamedColor::Gray),
            palette_current: StyleSpec {
                reverse: Some(false),
                bold: Some(true),
                fg: Some(NamedColor::Black),
                bg: Some(ACCENT),
                ..StyleSpec::blank()
            },
            palette_destructive: StyleSpec {
                reverse: Some(false),
                bold: Some(true),
                fg: Some(NamedColor::Black),
                bg: Some(NamedColor::LightRed),
                ..StyleSpec::blank()
            },
            palette_foreign: fg(NamedColor::Gray),
            banner: StyleSpec {
                bold: Some(true),
                fg: Some(NamedColor::White),
                bg: Some(NamedColor::Black),
                ..StyleSpec::blank()
            },
        }
    }

    /// One `name: spec` line per role, in contract order, for
    /// `/styles show`. The table is the operator's proof of what is
    /// loaded: defaults print as `default`, overrides as their fields.
    pub fn describe(&self) -> Vec<String> {
        self.iter()
            .map(|(name, spec)| format!("{name}: {}", spec.describe()))
            .collect()
    }

    /// Read every field, returning a `(name, spec)` iterator in the
    /// order the contract table lists them.
    pub fn iter(&self) -> impl Iterator<Item = (&'static str, &StyleSpec)> {
        [
            ("assistant", &self.assistant),
            ("user", &self.user),
            ("system", &self.system),
            ("error", &self.error),
            ("cancelled", &self.cancelled),
            ("tool_running", &self.tool_running),
            ("tool_done", &self.tool_done),
            ("tool_failed", &self.tool_failed),
            ("call", &self.call),
            ("approval_prompt", &self.approval_prompt),
            ("status_strip", &self.status_strip),
            ("palette_current", &self.palette_current),
            ("palette_destructive", &self.palette_destructive),
            ("palette_foreign", &self.palette_foreign),
            ("banner", &self.banner),
        ]
        .into_iter()
    }

    /// Apply a parsed overlay: every `Some` from `overlay` wins, the
    /// rest stays at the default for that field.
    pub fn merged_with_overlay(&self, overlay: RolesOverlay) -> Self {
        Roles {
            assistant: merge_field(&self.assistant, overlay.assistant),
            user: merge_field(&self.user, overlay.user),
            system: merge_field(&self.system, overlay.system),
            error: merge_field(&self.error, overlay.error),
            cancelled: merge_field(&self.cancelled, overlay.cancelled),
            tool_running: merge_field(&self.tool_running, overlay.tool_running),
            tool_done: merge_field(&self.tool_done, overlay.tool_done),
            tool_failed: merge_field(&self.tool_failed, overlay.tool_failed),
            call: merge_field(&self.call, overlay.call),
            approval_prompt: merge_field(&self.approval_prompt, overlay.approval_prompt),
            status_strip: merge_field(&self.status_strip, overlay.status_strip),
            palette_current: merge_field(&self.palette_current, overlay.palette_current),
            palette_destructive: merge_field(
                &self.palette_destructive,
                overlay.palette_destructive,
            ),
            palette_foreign: merge_field(&self.palette_foreign, overlay.palette_foreign),
            banner: merge_field(&self.banner, overlay.banner),
        }
    }
}

fn merge_field(base: &StyleSpec, overlay: Option<StyleSpec>) -> StyleSpec {
    let Some(overlay) = overlay else {
        return base.clone();
    };
    StyleSpec {
        bold: overlay.bold.or(base.bold),
        italic: overlay.italic.or(base.italic),
        dim: overlay.dim.or(base.dim),
        underline: overlay.underline.or(base.underline),
        reverse: overlay.reverse.or(base.reverse),
        fg: overlay.fg.or(base.fg),
        bg: overlay.bg.or(base.bg),
    }
}

/// A user-provided override. Every field is `Option<StyleSpec>` so a
/// partial file is a valid overlay. Parsed from `~/.config/wisp/styles.toml`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RolesOverlay {
    pub assistant: Option<StyleSpec>,
    pub user: Option<StyleSpec>,
    pub system: Option<StyleSpec>,
    pub error: Option<StyleSpec>,
    pub cancelled: Option<StyleSpec>,
    pub tool_running: Option<StyleSpec>,
    pub tool_done: Option<StyleSpec>,
    pub tool_failed: Option<StyleSpec>,
    pub call: Option<StyleSpec>,
    pub approval_prompt: Option<StyleSpec>,
    pub status_strip: Option<StyleSpec>,
    pub palette_current: Option<StyleSpec>,
    pub palette_destructive: Option<StyleSpec>,
    pub palette_foreign: Option<StyleSpec>,
    pub banner: Option<StyleSpec>,
    /// Card roles: the line surface's, carried here only so a theme
    /// file that names them parses. This surface draws no card.
    pub card_title: Option<StyleSpec>,
    pub card_border: Option<StyleSpec>,
    pub card_label: Option<StyleSpec>,
    pub card_value: Option<StyleSpec>,
}

impl RolesOverlay {
    /// One `(name, spec)` pair per role THIS SURFACE PAINTS, in
    /// contract order. A role the file did not name is `None`: an
    /// inherited colour is a colour the theme did not choose, and a
    /// theme that names every role is the only way to be sure of what
    /// it chose.
    ///
    /// The `card_*` fields are deliberately absent: they exist so a
    /// shared theme file still parses, not because this renderer
    /// draws them. Listing them here would make "names every role the
    /// renderer knows" demand a colour for a row no frame contains —
    /// the opposite of the check's point.
    pub fn iter(&self) -> impl Iterator<Item = (&'static str, &Option<StyleSpec>)> {
        [
            ("assistant", &self.assistant),
            ("user", &self.user),
            ("system", &self.system),
            ("error", &self.error),
            ("cancelled", &self.cancelled),
            ("tool_running", &self.tool_running),
            ("tool_done", &self.tool_done),
            ("tool_failed", &self.tool_failed),
            ("call", &self.call),
            ("approval_prompt", &self.approval_prompt),
            ("status_strip", &self.status_strip),
            ("palette_current", &self.palette_current),
            ("palette_destructive", &self.palette_destructive),
            ("palette_foreign", &self.palette_foreign),
            ("banner", &self.banner),
        ]
        .into_iter()
    }
}

fn parse_bool(role: &str, field: &str, raw: &str) -> Result<bool, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" => Ok(true),
        "false" => Ok(false),
        other => Err(format!(
            "role {role:?}: {field}={other:?} must be true or false"
        )),
    }
}

fn parse_color(role: &str, field: &str, raw: &str) -> Result<NamedColor, String> {
    let raw = raw.trim().trim_matches('"').trim_matches('\'');
    NamedColor::parse(raw)
        .ok_or_else(|| format!("role {role:?}: {field}={raw:?} is not a known color"))
}

/// One role entry: the role name and its parsed spec.
fn parse_role_entry(name: &str, body: &str) -> Result<StyleSpec, String> {
    let mut spec = StyleSpec::blank();
    // Walk `key = value, key = value, ...` skipping whitespace and one
    // optional layer of `{ ... }` around the body. The expected format
    // is `role_name = { key = value, ... }`.
    let body = body
        .strip_prefix('{')
        .and_then(|rest| rest.strip_suffix('}'))
        .unwrap_or(body)
        .trim();
    let mut depth = 0i32;
    let mut start = 0usize;
    let bytes = body.as_bytes();
    for (index, ch) in body.char_indices() {
        match ch {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            ',' if depth == 0 => {
                parse_one_field(name, &body[start..index], &mut spec)?;
                start = index + 1;
            }
            _ => {}
        }
        // The `index` capture is needed for `start = index + 1` when
        // depth is 0; the marker below keeps the lint happy without
        // changing behaviour when we ignore the char.
        let _ = index;
        let _ = bytes;
    }
    if start < body.len() {
        parse_one_field(name, &body[start..], &mut spec)?;
    }
    Ok(spec)
}

fn parse_one_field(role: &str, fragment: &str, spec: &mut StyleSpec) -> Result<(), String> {
    let fragment = fragment.trim();
    if fragment.is_empty() {
        return Ok(());
    }
    let Some(eq) = fragment.find('=') else {
        return Err(format!(
            "role {role:?}: expected `key = value`, got {fragment:?}"
        ));
    };
    let (key, value) = fragment.split_at(eq);
    let key = key.trim();
    let value = value[1..].trim();
    match key {
        "bold" => spec.bold = Some(parse_bool(role, "bold", value)?),
        "italic" => spec.italic = Some(parse_bool(role, "italic", value)?),
        "dim" => spec.dim = Some(parse_bool(role, "dim", value)?),
        "underline" => spec.underline = Some(parse_bool(role, "underline", value)?),
        "reverse" => spec.reverse = Some(parse_bool(role, "reverse", value)?),
        "fg" => spec.fg = Some(parse_color(role, "fg", value)?),
        "bg" => spec.bg = Some(parse_color(role, "bg", value)?),
        // Unknown role field: ignored. The user's file might carry
        // forward old fields across versions and silently dropping
        // them is the right behavior.
        _ => {}
    }
    Ok(())
}

/// The known role names, in the order the contract table lists them.
/// Used by the parser to validate and by `iter` to label every spec.
const ROLES: &[(&str, &str)] = &[
    ("assistant", "style applied to assistant text"),
    ("user", "style applied to user text"),
    ("system", "style applied to system messages"),
    ("error", "style applied to an error banner"),
    ("cancelled", "style applied to a cancelled banner"),
    ("tool_running", "style applied to a tool running status"),
    ("tool_done", "style applied to a tool done status"),
    ("tool_failed", "style applied to a tool failed status"),
    ("call", "style applied to a call's row in the transcript"),
    (
        "approval_prompt",
        "style applied to the approval prompt body",
    ),
    ("status_strip", "style applied to the status strip"),
    (
        "palette_current",
        "style applied to the current palette row",
    ),
    ("palette_destructive", "style applied to a destructive row"),
    ("palette_foreign", "style applied to a foreign-provider row"),
    ("banner", "style applied to banner rows"),
    // The plain line surface's card roles. This surface draws no
    // card, so it neither paints nor defaults them — but the theme
    // FILES are shared, and the grammar is one grammar. Rejecting
    // these names here made a single `card_*` line fail the whole
    // overlay, so `dist/themes/default.toml` stopped loading and an
    // operator who retuned a card role silently lost every other
    // role on the fullscreen surface. Accepting a role a surface does
    // not draw is not the same as pretending to paint it; the
    // loader still refuses a genuine typo by name.
    (
        "card_title",
        "style applied to the line surface's card title",
    ),
    (
        "card_border",
        "style applied to the line surface's card frame",
    ),
    (
        "card_label",
        "style applied to the line surface's card labels",
    ),
    (
        "card_value",
        "style applied to the line surface's card values",
    ),
];

/// Parse a full styles file body. The grammar is one line per role:
///
/// ```text
/// role_name = { bold = true, fg = "red" }
/// ```
///
/// Unknown roles (typos) are rejected with the offending name and the
/// list of known roles. Only lines without `=` are skipped past; a
/// bad value or an unknown role is an error, and `parse_overlay`
/// discards the whole overlay on the first one — a typo in one role
/// does not silently wipe the others, it loudly refuses the file.
/// Lines that fail to parse are reported via [`parse_overlay_with_errors`].
pub fn parse_overlay(text: &str) -> Result<RolesOverlay, String> {
    let (overlay, errors) = parse_overlay_with_errors(text);
    if let Some(error) = errors.into_iter().next() {
        return Err(error);
    }
    Ok(overlay)
}

/// Same as [`parse_overlay`] but never fails on a single bad line:
/// the caller collects the errors and reports them. Used by the
/// loader, which applies a file atomically — any bad line discards
/// the whole overlay and the loader reports exactly one line — so
/// the partial overlay here is only ever applied when `errors` is
/// empty.
/// Drops a trailing `# ...` comment, leaving a `#` inside quotes alone.
fn strip_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut quote: Option<u8> = None;
    for (index, byte) in bytes.iter().enumerate() {
        match *byte {
            b'"' | b'\'' => {
                if quote == Some(*byte) {
                    quote = None;
                } else if quote.is_none() {
                    quote = Some(*byte);
                }
            }
            b'#' if quote.is_none() => return &line[..index],
            _ => {}
        }
    }
    line
}

pub fn parse_overlay_with_errors(text: &str) -> (RolesOverlay, Vec<String>) {
    let mut overlay = RolesOverlay::default();
    let mut errors = Vec::new();
    for (line_no, line) in text.lines().enumerate() {
        // Strip a trailing `# comment` only outside quotes: a `#rrggbb`
        // colour is a legitimate value, and cutting the line at the `#`
        // turned `user = { fg = "#ff0000" }` into the unknown key
        // `{ fg`, which was dropped with no diagnostic at all.
        let line = strip_comment(line).trim();
        if line.is_empty() {
            continue;
        }
        let Some(eq) = line.find('=') else {
            continue;
        };
        let (name, body) = line.split_at(eq);
        let name = name.trim();
        let body = body[1..].trim();
        if !ROLES.iter().any(|(known, _)| *known == name) {
            errors.push(format!(
                "styles:{}: unknown role {name:?}; expected one of: {}",
                line_no + 1,
                ROLES
                    .iter()
                    .map(|(name, _)| *name)
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
            continue;
        }
        match parse_role_entry(name, body) {
            Ok(spec) => overlay_assign(&mut overlay, name, spec),
            Err(error) => errors.push(format!("styles:{}: {error}", line_no + 1)),
        }
    }
    (overlay, errors)
}

fn overlay_assign(overlay: &mut RolesOverlay, name: &str, spec: StyleSpec) {
    match name {
        "assistant" => overlay.assistant = Some(spec),
        "user" => overlay.user = Some(spec),
        "system" => overlay.system = Some(spec),
        "error" => overlay.error = Some(spec),
        "cancelled" => overlay.cancelled = Some(spec),
        "tool_running" => overlay.tool_running = Some(spec),
        "tool_done" => overlay.tool_done = Some(spec),
        "tool_failed" => overlay.tool_failed = Some(spec),
        "call" => overlay.call = Some(spec),
        "approval_prompt" => overlay.approval_prompt = Some(spec),
        "status_strip" => overlay.status_strip = Some(spec),
        "palette_current" => overlay.palette_current = Some(spec),
        "palette_destructive" => overlay.palette_destructive = Some(spec),
        "palette_foreign" => overlay.palette_foreign = Some(spec),
        "banner" => overlay.banner = Some(spec),
        "card_title" => overlay.card_title = Some(spec),
        "card_border" => overlay.card_border = Some(spec),
        "card_label" => overlay.card_label = Some(spec),
        "card_value" => overlay.card_value = Some(spec),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// Round-trip: every separator the doc advertises and every case
    /// the operator types resolves to one of the sixteen colors. The
    /// shipped theme files use the no-separator form; the doc promises
    /// underscore / dash / space as alternative spellings, and the
    /// implementation only handled dash and space. Pin every form here
    /// so a future parser regression fails the gate.
    #[test]
    fn parse_accepts_every_separator_and_case() {
        // The doc means separators *between* compound words, not
        // inside single words, so the spellings are the obvious
        // ones the operator types (`light-blue` / `light_blue` / etc.)
        // and uppercase. Every variant must resolve to the same
        // color the bare form does.
        let cases: &[(&str, &[&str])] = &[
            ("gray", &["gray", "GRAY"]),
            ("grey", &["grey", "GREY"]),
            (
                "darkgray",
                &["darkgray", "dark-gray", "dark_gray", "DARKGRAY"],
            ),
            (
                "darkgrey",
                &["darkgrey", "dark-grey", "dark_grey", "DARKGREY"],
            ),
            (
                "lightred",
                &["lightred", "light-red", "light_red", "LIGHTRED"],
            ),
            (
                "lightgreen",
                &["lightgreen", "light-green", "light_green", "LIGHTGREEN"],
            ),
            (
                "lightyellow",
                &["lightyellow", "light-yellow", "light_yellow", "LIGHTYELLOW"],
            ),
            (
                "lightblue",
                &["lightblue", "light-blue", "light_blue", "LIGHTBLUE"],
            ),
            (
                "lightmagenta",
                &[
                    "lightmagenta",
                    "light-magenta",
                    "light_magenta",
                    "LIGHTMAGENTA",
                ],
            ),
            (
                "lightcyan",
                &["lightcyan", "light-cyan", "light_cyan", "LIGHTCYAN"],
            ),
        ];
        for (variant, spellings) in cases {
            let p0 = NamedColor::parse(variant).unwrap_or_else(|| panic!("{variant}"));
            for spelling in spellings.iter() {
                assert!(
                    NamedColor::parse(spelling).is_some(),
                    "the doc promises {spelling:?} (variant {variant}) parses"
                );
                assert_eq!(
                    NamedColor::parse(spelling).unwrap(),
                    p0,
                    "spelling {spelling:?} matched wrong color (variant {variant})"
                );
            }
        }
        // The single-word colors are trivially sep-free; pin a
        // case-insensitive sample.
        for variant in [
            "black", "red", "green", "yellow", "blue", "magenta", "cyan", "white",
        ] {
            assert_eq!(
                NamedColor::parse(variant).unwrap(),
                NamedColor::parse(&variant.to_uppercase()).unwrap(),
                "{variant} is case-insensitive"
            );
        }
    }

    /// The corrected contract: only `=`-less lines are skipped; an
    /// unknown role or bad value is an error that discards the whole
    /// overlay, loudly naming the offender.
    #[test]
    fn overlay_refuses_loudly_except_for_equals_less_lines() {
        let error = parse_overlay("user = { bold = true }\ntypo_role = { bold = true }\n")
            .expect_err("unknown role refuses the file");
        assert!(
            error.contains("typo_role"),
            "the refusal names the offender: {error}"
        );
        let (overlay, errors) =
            parse_overlay_with_errors("user = { bold = true }\nthis line has no equals\n");
        assert!(
            errors.is_empty(),
            "an equals-less line is skipped: {errors:?}"
        );
        assert_eq!(
            overlay.user,
            Some(StyleSpec {
                bold: Some(true),
                ..StyleSpec::blank()
            }),
            "the good line still applies"
        );
    }

    #[test]
    fn defaults_name_every_role() {
        let defaults = Roles::defaults();
        let names: Vec<&str> = defaults.iter().map(|(name, _)| name).collect();
        for role in [
            "assistant",
            "user",
            "system",
            "error",
            "cancelled",
            "tool_running",
            "tool_done",
            "tool_failed",
            "call",
            "approval_prompt",
            "status_strip",
            "palette_current",
            "palette_destructive",
            "palette_foreign",
            "banner",
        ] {
            assert!(names.contains(&role), "defaults() lacks {role}");
        }
    }

    #[test]
    fn defaults_use_the_shipped_theme_semantic_pairs() {
        const ACCENT: NamedColor = NamedColor::Rgb(0x2d, 0xd4, 0xbf);
        let defaults = Roles::defaults();
        let pairs: &[(&str, NamedColor, Option<NamedColor>)] = &[
            ("user", ACCENT, Some(NamedColor::Black)),
            ("assistant", NamedColor::White, None),
            ("system", NamedColor::Gray, None),
            ("call", ACCENT, None),
            ("error", NamedColor::LightRed, None),
            ("cancelled", NamedColor::Yellow, None),
            ("tool_running", ACCENT, None),
            ("tool_done", NamedColor::LightGreen, None),
            ("tool_failed", NamedColor::LightRed, None),
            (
                "approval_prompt",
                NamedColor::Black,
                Some(NamedColor::LightYellow),
            ),
            ("status_strip", NamedColor::Gray, None),
            ("palette_current", NamedColor::Black, Some(ACCENT)),
            (
                "palette_destructive",
                NamedColor::Black,
                Some(NamedColor::LightRed),
            ),
            ("palette_foreign", NamedColor::Gray, None),
            ("banner", NamedColor::White, Some(NamedColor::Black)),
        ];
        for (role, fg, bg) in pairs {
            let spec = defaults
                .iter()
                .find(|(name, _)| name == role)
                .map(|(_, spec)| spec)
                .unwrap_or_else(|| panic!("default role {role} is missing"));
            assert_eq!(spec.fg, Some(*fg), "{role} foreground");
            assert_eq!(spec.bg, *bg, "{role} background");
        }
        assert_eq!(defaults.approval_prompt.reverse, Some(false));
        assert_eq!(defaults.palette_current.reverse, Some(false));
        assert_eq!(defaults.palette_destructive.reverse, Some(false));
        assert_eq!(defaults.user.bold, Some(true));
        assert_eq!(defaults.tool_done.fg, Some(NamedColor::LightGreen));
    }

    #[test]
    fn shipped_default_theme_matches_renderer_defaults() {
        let (overlay, errors) = parse_overlay_with_errors(&shipped_theme("default"));
        assert!(errors.is_empty(), "default theme parses: {errors:?}");
        for (name, spec) in overlay.iter() {
            assert!(spec.is_some(), "default theme does not name {name}");
        }
        assert_eq!(
            Roles::defaults().merged_with_overlay(overlay),
            Roles::defaults(),
            "the file-loaded default and the no-config fallback stay uniform"
        );
    }

    /// `reset` is the grammar's only spelling for "no color at
    /// all", and a monochrome theme cannot be written without it.
    /// Pinned here so a future refactor that drops the variant —
    /// or that maps it to a real palette entry instead of ratatui's
    /// `Color::Reset` — fails the gate instead of silently
    /// repainting `/styles mono` with the default table's colors.
    #[test]
    fn reset_parses_and_resolves_to_the_terminal_default() {
        assert_eq!(NamedColor::parse("reset"), Some(NamedColor::Reset));
        assert_eq!(NamedColor::parse("RESET"), Some(NamedColor::Reset));
        assert_eq!(NamedColor::parse("re-set"), Some(NamedColor::Reset));
        assert_eq!(NamedColor::parse("re_set"), Some(NamedColor::Reset));
        // The ratatui mapping is the point: `Color::Reset` means
        // "the terminal's own default", not a named palette slot.
        let resolved: Color = NamedColor::Reset.into();
        assert_eq!(
            resolved,
            Color::Reset,
            "reset must resolve to ratatui's Reset (the terminal default), not a color"
        );
        // `/styles show` prints the file spelling so the operator
        // sees it written as they would type it.
        let spec = StyleSpec {
            fg: Some(NamedColor::Reset),
            ..StyleSpec::blank()
        };
        assert_eq!(spec.describe(), "fg=reset");
    }

    /// The mechanism `/styles mono` depends on: an overlay that
    /// names `fg = "reset"` must *replace* the default table's
    /// color, not lose to it. The overlay's `None` inherits — which
    /// is exactly how mono silently picked up the default
    /// `Cyan`/`Green`/`DarkGray` — so only a `Some` can clear it.
    /// This is the assertion that fails on the pre-fix grammar,
    /// where no spelling could carry "no color" at all.
    #[test]
    fn an_overlay_reset_clears_the_default_color_instead_of_inheriting_it() {
        let defaults = Roles::defaults();
        // `tool_done` is colored by default (`Green`), so it is a
        // witness that the overlay won rather than that nothing
        // was set.
        assert_eq!(
            defaults.tool_done.fg,
            Some(NamedColor::LightGreen),
            "the default table colors tool_done, so it can witness the override"
        );
        let (overlay, errors) = parse_overlay_with_errors(
            "tool_done = { fg = \"reset\" }\ntool_running = { fg = \"reset\", bg = \"reset\" }\n",
        );
        assert!(errors.is_empty(), "{errors:?}");
        let merged = defaults.merged_with_overlay(overlay);
        assert_eq!(
            merged.tool_done.fg,
            Some(NamedColor::Reset),
            "reset overrides the default color rather than inheriting Green"
        );
        assert_eq!(merged.tool_running.fg, Some(NamedColor::Reset));
        assert_eq!(merged.tool_running.bg, Some(NamedColor::Reset));
        // A role the overlay never named keeps its default color:
        // the overlay is still partial.
        assert_eq!(merged.tool_failed.fg, defaults.tool_failed.fg);
        // And the resolved style really carries no palette color.
        let style = merged.tool_done.resolve(Style::default());
        assert_eq!(
            style.fg,
            Some(Color::Reset),
            "the resolved style paints the terminal default"
        );
    }

    #[test]
    fn overlay_only_changes_named_fields() {
        let defaults = Roles::defaults();
        let before_italic = defaults.user.italic;
        let overlay = RolesOverlay {
            user: Some(StyleSpec {
                bold: Some(false),
                ..StyleSpec::blank()
            }),
            ..RolesOverlay::default()
        };
        let merged = defaults.merged_with_overlay(overlay);
        assert!(merged.user.bold == Some(false));
        // Every other field on `user` keeps its default value.
        assert_eq!(merged.user.italic, before_italic);
        // Unrelated roles are untouched.
        assert_eq!(merged.assistant, defaults.assistant);
    }

    #[test]
    fn malformed_role_reports_the_role_name() {
        let parsed = parse_overlay("user = \"oops\"");
        assert!(parsed.is_err());
        let error = parsed.unwrap_err();
        assert!(error.contains("user"), "{error}");
    }

    #[test]
    fn malformed_color_reports_field_and_name() {
        let parsed = parse_overlay("error = { fg = \"fuchsia\" }");
        assert!(parsed.is_err());
        let error = parsed.unwrap_err();
        assert!(
            error.contains("error") && error.contains("fuchsia"),
            "{error}"
        );
    }

    #[test]
    fn unknown_role_rejects_with_a_name_list() {
        let parsed = parse_overlay("bogus = { bold = true }");
        assert!(parsed.is_err());
        let error = parsed.unwrap_err();
        assert!(error.contains("bogus"), "{error}");
        assert!(
            error.contains("assistant") && error.contains("banner"),
            "{error}"
        );
    }

    #[test]
    fn partial_file_keeps_unmentioned_fields_at_default() {
        let defaults = Roles::defaults();
        let merged = defaults
            .clone()
            .merged_with_overlay(parse_overlay("user = { fg = \"red\" }").unwrap());
        assert_eq!(merged.user.fg, Some(NamedColor::Red));
        assert_eq!(merged.user.bold, defaults.user.bold);
    }

    #[test]
    fn malformed_field_is_skipped_but_others_apply() {
        let defaults = Roles::defaults();
        let (overlay, errors) = parse_overlay_with_errors(
            "user = { fg = \"red\" }\nerror = { fg = \"fuchsia\" }\nbanner = { fg = \"blue\" }\n",
        );
        assert_eq!(errors.len(), 1);
        assert!(errors[0].contains("fuchsia"), "{errors:?}");
        let merged = defaults.merged_with_overlay(overlay);
        assert_eq!(merged.user.fg, Some(NamedColor::Red));
        assert_eq!(merged.banner.fg, Some(NamedColor::Blue));
        // `error` stayed at its default because the malformed line was
        // skipped, not silently absorbed.
        assert_eq!(merged.error, defaults.error);
    }

    /// A shipped theme file, read from the workspace rather than
    /// restated here, so the check pins the file that ships.
    fn shipped_theme(name: &str) -> String {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("dist")
            .join("themes")
            .join(format!("{name}.toml"));
        std::fs::read_to_string(&path).expect("the shipped theme is readable")
    }

    /// The shipped monochrome theme.
    fn shipped_mono_theme() -> String {
        shipped_theme("mono")
    }

    /// The monochrome theme leaves no colour anywhere, and it does that
    /// by naming *every* role the renderer knows.
    ///
    /// A role the theme does not name inherits the default table's
    /// colours, and an inherited colour is a coloured row in a
    /// monochrome session — the `call` row was exactly that, invisible
    /// to a check that only looked at the roles the file did name. So
    /// the check goes through the merge, the same path the renderer
    /// takes, and asks every role of the merged table to hold no
    /// colour: a role added to the renderer fails here until the theme
    /// names it too.
    #[test]
    fn the_mono_theme_leaves_no_colour_anywhere() {
        let (overlay, errors) = parse_overlay_with_errors(&shipped_mono_theme());
        assert!(errors.is_empty(), "the mono theme parses: {errors:?}");
        let merged = Roles::defaults().merged_with_overlay(overlay);
        for (name, spec) in merged.iter() {
            assert_eq!(
                spec.fg,
                Some(NamedColor::Reset),
                "mono {name} kept a colour: {spec:?}"
            );
            assert_eq!(
                spec.bg,
                Some(NamedColor::Reset),
                "mono {name} kept a background: {spec:?}"
            );
        }
    }

    /// The shipped GitHub-inspired theme, read from the workspace
    /// rather than restated here, so the check pins the file that
    /// ships.
    fn shipped_github_dark_theme() -> String {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("dist")
            .join("themes")
            .join("github-dark.toml");
        std::fs::read_to_string(&path).expect("the shipped github-dark theme is readable")
    }

    /// The GitHub-inspired dark theme names every role the renderer
    /// knows.
    ///
    /// A role the file does not mention inherits the default table's
    /// colour, and an inherited colour is a colour the theme did not
    /// choose — the same failure the monochrome theme's check found on
    /// the `call` row. The check asks the *overlay* rather than the
    /// merged table: a merged role always has a colour, and the
    /// question is which file it came from.
    #[test]
    fn the_github_dark_theme_names_every_role_the_renderer_knows() {
        let (overlay, errors) = parse_overlay_with_errors(&shipped_github_dark_theme());
        assert!(
            errors.is_empty(),
            "the github-dark theme parses: {errors:?}"
        );
        for (name, spec) in overlay.iter() {
            assert!(
                spec.is_some(),
                "github-dark does not name {name}, so it would inherit the default table's colour"
            );
        }
    }

    /// Every theme Wisp SHIPS parses with no errors.
    ///
    /// The theme files are shared: the plain line surface reads them
    /// to paint its card, and this renderer reads them for the
    /// transcript. The card added four `card_*` roles to
    /// `dist/themes/default.toml`, this grammar had no such names,
    /// and the loader discards the whole overlay on any error — so
    /// the shipped default theme stopped loading here and every role
    /// silently fell back to the compiled-in table. The golden
    /// fixture pinned only `mono` and `github-dark`, which is exactly
    /// how `default` slipped through. This pins every theme the
    /// install ships, which is the property that matters: a theme
    /// Wisp ships must load.
    #[test]
    fn every_shipped_theme_parses() {
        for (name, body) in [
            ("mono", shipped_mono_theme()),
            ("github-dark", shipped_github_dark_theme()),
            ("default", shipped_theme("default")),
            ("solarized", shipped_theme("solarized")),
            ("high-contrast", shipped_theme("high-contrast")),
        ] {
            let (_, errors) = parse_overlay_with_errors(&body);
            assert!(
                errors.is_empty(),
                "the shipped {name} theme must load: {errors:?}"
            );
        }
    }

    /// The grammar still refuses a name nobody knows.
    ///
    /// Accepting roles one surface does not paint must not turn the
    /// overlay into "anything goes": a misspelled role has to be
    /// reported by name, because a theme that silently ignores a typo
    /// paints something the operator did not choose.
    #[test]
    fn an_unknown_role_is_still_reported_by_name() {
        let (_, errors) = parse_overlay_with_errors("card_lable = { fg = \"red\" }\n");
        assert_eq!(errors.len(), 1, "one unknown role is one error: {errors:?}");
        assert!(
            errors[0].contains("card_lable"),
            "the error names the offending role: {errors:?}"
        );
    }

    /// The GitHub-inspired theme's own pairs: dark text on the bright
    /// fields, bright text on the raised ones. The pairs are what the
    /// file promises — a bright field with bright text is the trap the
    /// high-contrast theme already documents — so a future edit that
    /// dropped a colour would fail here before it could ship an
    /// approval prompt that disappeared into its background.
    #[test]
    fn the_github_dark_theme_keeps_its_pairs_legible() {
        let (overlay, errors) = parse_overlay_with_errors(&shipped_github_dark_theme());
        assert!(
            errors.is_empty(),
            "the github-dark theme parses: {errors:?}"
        );
        let merged = Roles::defaults().merged_with_overlay(overlay);
        // A role that names no background has none: the default
        // table gives most roles no background either, and the
        // banner's own field is applied when the banner is painted,
        // not here.
        let pairs: &[(&str, NamedColor, Option<NamedColor>)] = &[
            ("user", NamedColor::LightBlue, Some(NamedColor::Black)),
            ("assistant", NamedColor::White, None),
            ("system", NamedColor::Gray, None),
            ("call", NamedColor::LightBlue, None),
            ("error", NamedColor::LightRed, None),
            ("cancelled", NamedColor::Yellow, None),
            ("tool_running", NamedColor::LightBlue, None),
            ("tool_done", NamedColor::LightGreen, None),
            ("tool_failed", NamedColor::LightRed, None),
            (
                "approval_prompt",
                NamedColor::Black,
                Some(NamedColor::LightYellow),
            ),
            ("status_strip", NamedColor::Gray, None),
            (
                "palette_current",
                NamedColor::Black,
                Some(NamedColor::LightBlue),
            ),
            (
                "palette_destructive",
                NamedColor::Black,
                Some(NamedColor::LightRed),
            ),
            ("palette_foreign", NamedColor::Gray, None),
            ("banner", NamedColor::White, Some(NamedColor::Black)),
        ];
        for (role, fg, bg) in pairs {
            let spec = merged
                .iter()
                .find(|(name, _)| name == role)
                .map(|(_, spec)| spec.clone())
                .unwrap_or_else(|| panic!("{role} is missing from the merged table"));
            assert_eq!(spec.fg, Some(*fg), "{role} fg: {spec:?}");
            assert_eq!(spec.bg, *bg, "{role} bg: {spec:?}");
        }
    }

    /// The two roles that must clear the default table's `reverse`
    /// really do: the overlay merges per-field, so an omitted key
    /// inherits the default's `reverse` and the row comes out
    /// swapped.
    #[test]
    fn the_github_dark_theme_clears_the_inherited_reversal() {
        let (overlay, errors) = parse_overlay_with_errors(&shipped_github_dark_theme());
        assert!(
            errors.is_empty(),
            "the github-dark theme parses: {errors:?}"
        );
        let merged = Roles::defaults().merged_with_overlay(overlay);
        assert_eq!(
            merged.approval_prompt.reverse,
            Some(false),
            "the approval prompt is a field, not a swapped row: {:?}",
            merged.approval_prompt
        );
        assert_eq!(
            merged.palette_current.reverse,
            Some(false),
            "the selected palette row is a field, not a swapped row: {:?}",
            merged.palette_current
        );
        assert_eq!(
            merged.palette_destructive.reverse,
            Some(false),
            "the destructive row is a field too: {:?}",
            merged.palette_destructive
        );
    }

    /// The monochrome theme still tells the two speakers apart, and it
    /// does it with an attribute rather than a colour.
    ///
    /// A background is a colour: at a terminal with no colour, a
    /// background says nothing. The one thing that still says
    /// something is a reversal, because the terminal swaps the two and
    /// the operator's message becomes a filled block.
    #[test]
    fn the_mono_theme_tells_the_operator_from_the_assistant_by_attribute() {
        let (overlay, errors) = parse_overlay_with_errors(&shipped_mono_theme());
        assert!(errors.is_empty(), "the mono theme parses: {errors:?}");
        let merged = Roles::defaults().merged_with_overlay(overlay);
        assert_eq!(
            merged.user.reverse,
            Some(true),
            "the operator's row is the block: {merged:?}"
        );
        assert_eq!(
            merged.user.bold,
            Some(true),
            "and keeps its weight: {merged:?}"
        );
        assert_eq!(
            merged.assistant.reverse, None,
            "the assistant's row is not a block: {merged:?}"
        );
    }
}
