//! Print-layer painting for the interactive prompt loop.
//!
//! The theme grammar already exists (`dist/themes/*.toml`, the
//! active file at `~/.config/wisp/styles.toml`); the full parser
//! lives in the TUI crate; the line binary keeps this small reader so
//! it can paint without linking the terminal renderer. This is the line
//! session's reader for the same files: it pulls the four transcript roles the plain surface
//! paints with (user, assistant, system, error) plus the start
//! card's own four (card_title, card_border, card_label,
//! card_value) and turns each into an ANSI prefix. Painting happens
//! only where bytes are written to a real terminal — pipes and
//! scripts never see an escape, because callers pass no palette
//! there.

use frontend::view::{start_card_rows, StartBlock};

/// One role's ANSI codes (e.g. `1;91`), empty for "plain".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Role {
    /// The codes that style the text: the weight, then the colour.
    codes: Vec<String>,
    /// The background code, kept apart from the rest.
    background: Option<String>,
}

impl Role {
    /// Wrap text in this role's styling, resetting afterwards.
    /// A plain role returns the text untouched.
    pub(crate) fn wrap(&self, text: &str) -> String {
        if self.codes.is_empty() && self.background.is_none() {
            return text.to_string();
        }
        let mut codes = self.codes.join(";");
        if let Some(background) = &self.background {
            if !codes.is_empty() {
                codes.push(';');
            }
            codes.push_str(background);
        }
        format!("\u{1b}[{codes}m{text}\u{1b}[0m")
    }

    /// The same role without its background.
    ///
    /// A background fills a *region*: it is the field the fullscreen
    /// surface paints the operator's message on. The line surface has
    /// no region to fill — the operator's role paints the prompt label
    /// there, and a prompt is a label, not a message — so the role
    /// keeps its weight and its colour and drops the field.
    pub(crate) fn without_background(&self) -> Role {
        Role {
            codes: self.codes.clone(),
            background: None,
        }
    }
}

/// The roles the plain surface paints with.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Palette {
    pub user: Role,
    pub assistant: Role,
    pub system: Role,
    pub error: Role,
    /// The start card's own roles, derived from the transcript roles
    /// so a theme that names none of them keeps its look.
    ///
    /// The derivation is the contract, not the four colours: every
    /// shipped theme predates these roles, and `mono` promises no
    /// colour at all. A hardcoded default would repaint five shipped
    /// themes the day the knobs arrived — the card would become the
    /// one place a monochrome theme had hue. So each card role starts
    /// as the transcript role it replaces (title/border/label from
    /// `system`, value from `assistant`) and a theme that wants more
    /// hierarchy names the role itself.
    pub card_title: Role,
    pub card_border: Role,
    pub card_label: Role,
    pub card_value: Role,
}

impl Palette {
    /// Fill the card's roles from the transcript roles they stand in
    /// for, and leave any the theme already named alone.
    ///
    /// Called after the theme is applied, because only then is it
    /// known which card roles the theme named: an unset `card_label`
    /// must follow the theme's `system` (including `mono`'s
    /// `fg = "reset"`), not the compiled-in fallback.
    fn derive_card_roles(&mut self, named: &std::collections::BTreeSet<String>) {
        if !named.contains("card_title") {
            self.card_title = self.system.clone();
        }
        if !named.contains("card_border") {
            self.card_border = self.system.clone();
        }
        if !named.contains("card_label") {
            self.card_label = self.system.clone();
        }
        if !named.contains("card_value") {
            self.card_value = self.assistant.clone();
        }
    }
    /// Load the active theme: the shipped default's roles,
    /// overlaid with whatever `styles.toml` redefines. A missing
    /// or unreadable file paints with the default alone.
    pub(crate) fn load() -> Self {
        let mut palette = Self::defaults();
        if let Some(path) = cli::themes::styles_path() {
            if let Ok(text) = std::fs::read_to_string(path) {
                let roles = parse_roles(&text);
                let named: std::collections::BTreeSet<String> =
                    roles.iter().map(|(name, _)| name.clone()).collect();
                palette.apply(&roles);
                // Only after the theme lands can the card's unset roles
                // follow it: `mono` has `system = fg reset`, and a card
                // role derived before that would hold the default's
                // colour in a theme that promises none.
                palette.derive_card_roles(&named);
            }
        }
        palette
    }

    /// The shipped default theme's roles (`dist/themes/default.toml`),
    /// with the operator's background dropped: the line surface paints
    /// the prompt with that role, and the prompt is a label rather
    /// than a message region.
    ///
    /// The card's four roles are deliberately left empty here: they
    /// are derived from `system`/`assistant` by [`Self::derive_card_roles`],
    /// so the default card inherits the default theme instead of
    /// carrying colours no theme asked for.
    pub(crate) fn defaults() -> Self {
        let mut palette = Self {
            user: role_from(&[("bold", "true"), ("fg", "#2dd4bf")]),
            assistant: role_from(&[("fg", "white")]),
            system: role_from(&[("italic", "true"), ("fg", "gray")]),
            error: role_from(&[("bold", "true"), ("fg", "lightred")]),
            card_title: Role::default(),
            card_border: Role::default(),
            card_label: Role::default(),
            card_value: Role::default(),
        };
        // The default theme declares the card's roles in
        // `dist/themes/default.toml`, so the compiled-in fallback
        // reads them from there rather than restating the colours
        // here — one place to change what the default card looks
        // like.
        if let Some(body) = cli::themes::builtin_body("default") {
            let roles = parse_roles(body);
            let named: std::collections::BTreeSet<String> =
                roles.iter().map(|(name, _)| name.clone()).collect();
            palette.apply(&roles);
            palette.derive_card_roles(&named);
        } else {
            palette.derive_card_roles(&std::collections::BTreeSet::new());
        }
        palette
    }

    fn apply(&mut self, roles: &[(String, Role)]) {
        for (name, role) in roles {
            match name.as_str() {
                // The operator's role paints the prompt here, so its
                // background — the field the fullscreen surface paints
                // the message on — is dropped. Every other role paints
                // settled text and keeps the whole theme.
                "user" => self.user = role.clone().without_background(),
                "assistant" => self.assistant = role.clone(),
                "system" => self.system = role.clone(),
                "error" => self.error = role.clone(),
                "card_title" => self.card_title = role.clone(),
                "card_border" => self.card_border = role.clone(),
                "card_label" => self.card_label = role.clone(),
                "card_value" => self.card_value = role.clone(),
                _ => {}
            }
        }
    }
}

/// Parse `role = { key = value, ... }` lines. Comments, blank
/// lines, unknown roles and unknown keys are skipped: a hand-edited
/// theme must never break the prompt loop, only restyle it.
pub(crate) fn parse_roles(text: &str) -> Vec<(String, Role)> {
    let mut roles = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((name, rest)) = line.split_once('=') else {
            continue;
        };
        let Some(body) = rest
            .trim()
            .strip_prefix('{')
            .and_then(|b| b.strip_suffix('}'))
        else {
            continue;
        };
        let mut pairs: Vec<(&str, &str)> = Vec::new();
        for part in body.split(',') {
            if let Some((key, value)) = part.split_once('=') {
                pairs.push((key.trim(), value.trim().trim_matches('"')));
            }
        }
        roles.push((name.trim().to_string(), role_from(&pairs)));
    }
    roles
}

fn role_from(pairs: &[(&str, &str)]) -> Role {
    let mut codes: Vec<String> = Vec::new();
    let mut background: Option<String> = None;
    for (key, value) in pairs {
        match *key {
            "bold" if *value == "true" => codes.push("1".to_string()),
            "dim" if *value == "true" => codes.push("2".to_string()),
            "italic" if *value == "true" => codes.push("3".to_string()),
            "underline" if *value == "true" => codes.push("4".to_string()),
            "reverse" if *value == "true" => codes.push("7".to_string()),
            "fg" => {
                if let Some(mut found) = foreground_codes(value) {
                    codes.append(&mut found);
                }
            }
            "bg" => {
                if let Some(found) = background_codes(value) {
                    background = Some(found.join(";"));
                }
            }
            _ => {}
        }
    }
    Role { codes, background }
}

/// A theme colour as the SGR parameters that paint it.
///
/// A `#rrggbb` colour is painted exactly, as a 24-bit foreground, so
/// a theme states the colour it means and the terminal shows that
/// colour rather than the nearest of its sixteen. The named colours
/// are the palette slots, and a terminal's palette is the terminal's
/// own business: on the Rose Pine ground the cyan slot is a rose, so
/// a theme that asked for "cyan" got a rose. The exact colour is the
/// only way to ask for teal and get teal.
fn foreground_codes(value: &str) -> Option<Vec<String>> {
    if let Some(rgb) = hex_triplet(value) {
        return Some(vec![
            "38".to_string(),
            "2".to_string(),
            rgb[0].to_string(),
            rgb[1].to_string(),
            rgb[2].to_string(),
        ]);
    }
    color_code(value, false).map(|code| vec![code])
}

/// The same, for a background: a `#rrggbb` colour is painted exactly,
/// and a named colour is the palette slot plus ten.
fn background_codes(value: &str) -> Option<Vec<String>> {
    if let Some(rgb) = hex_triplet(value) {
        return Some(vec![
            "48".to_string(),
            "2".to_string(),
            rgb[0].to_string(),
            rgb[1].to_string(),
            rgb[2].to_string(),
        ]);
    }
    color_code(value, true).map(|code| vec![code])
}

/// A `#rrggbb` colour as its three decimal components. A value that is
/// not exactly six hex digits is not a colour, and the named-colour
/// path is tried instead.
fn hex_triplet(value: &str) -> Option<[u32; 3]> {
    let hex = value.strip_prefix('#')?;
    if hex.len() != 6 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u32; 3];
    for (index, chunk) in hex.as_bytes().chunks(2).enumerate() {
        let text = std::str::from_utf8(chunk).ok()?;
        out[index] = u32::from_str_radix(text, 16).ok()?;
    }
    Some(out)
}

/// Named theme color to its ANSI code; `reset` is the terminal
/// default. Names fold case and separators, as the grammar allows.
///
/// `teal` and `lightteal` are the palette slots a dark theme's primary
/// accent uses: a terminal has sixteen named colours, and on the dark
/// grounds these themes are for, the cyan slot is the one that renders
/// as teal. They are names for the cyan codes, not extra colours — the
/// bright slot in particular is whatever the terminal's palette makes
/// of it, so a theme that wants a stable teal asks for the standard
/// one.
fn color_code(name: &str, background: bool) -> Option<String> {
    let normalized = name.to_ascii_lowercase().replace(['-', '_', ' '], "");
    let foreground: u32 = match normalized.as_str() {
        "reset" => 39,
        "black" => 30,
        "red" => 31,
        "green" => 32,
        "yellow" => 33,
        "blue" => 34,
        "magenta" => 35,
        "cyan" | "teal" => 36,
        "white" => 37,
        "gray" | "grey" | "darkgray" | "darkgrey" => 90,
        "lightred" => 91,
        "lightgreen" => 92,
        "lightyellow" => 93,
        "lightblue" => 94,
        "lightmagenta" => 95,
        "lightcyan" | "lightteal" => 96,
        _ => return None,
    };
    let code = if background && foreground != 39 {
        foreground + 10
    } else if background {
        49
    } else {
        foreground
    };
    Some(code.to_string())
}

/// Render the start card as a bordered board.
///
/// The brand is the title, set into the top border, and the card's
/// rows follow it. The rows are wrapped, not cut: a board whose row
/// ends in an ellipsis reads as a board that ran out of room, and the
/// facts it dropped are the facts a new operator needs.
///
/// A hairline rule separates the tagline from the facts. Without it
/// the greeting and the inventory run together as one list, and the
/// operator has to read a row to learn whether it is prose or a fact;
/// the rule is what says "the advertisement stops here, the facts
/// start". It is drawn in the frame's own role, so it costs no new
/// theme color and cannot out-shout the values it separates.
pub(crate) fn board(block: &StartBlock, width: usize, palette: &Palette) -> String {
    if block.brand.is_empty() {
        return String::new();
    }
    // One column of padding inside each border — the inset the card
    // has always had. It is deliberately NOT widened to two: the row
    // is one border, the padding, the text column and the same again,
    // so every column spent on inset is a column taken from the facts,
    // and the facts are the thing this restyle must not disturb. Two
    // columns of padding made the text budget one column too narrow at
    // 80 columns, which pushed `approves` onto a third `keys` line:
    // the wording changed, not just the paint. The card reads as a
    // designed box from its roles, its title row and its hairline
    // rule; it does not need to cost the operator a reflow to do it.
    const PAD: &str = " ";
    // The whole row's width: both borders, both paddings, the text.
    let outer = width.max(12);
    // Derived FROM `outer` rather than from `width`, so the frame and
    // its rows can never disagree. A card one column too wide is the
    // same defect as a card one row too tall — a terminal hard-wraps
    // it and it stops being a card.
    let inner = outer.saturating_sub(2 + 2 * PAD.len()).max(8);
    let mut out = String::new();
    // The brand is truncated by DISPLAY COLUMNS for the same reason
    // the body rows are padded by them: a wide glyph in the title
    // would otherwise shift the fill and widen the top border.
    let mut title = String::new();
    let mut title_columns = 0;
    for ch in block.brand.chars() {
        if title_columns + frontend::view::display_width(&ch.to_string()) > inner.saturating_sub(2)
        {
            break;
        }
        title_columns += frontend::view::display_width(&ch.to_string());
        title.push(ch);
    }
    // `╭─ ` (3) + title + ` ` + fill + `╮` (1): the title row has five
    // columns that are not the fill.
    let fill = outer.saturating_sub(title_columns + 5);
    out.push_str(
        &palette
            .card_title
            .wrap(&format!("╭─ {title} {}╮", "─".repeat(fill))),
    );
    out.push('\n');
    let rows = start_card_rows(block, inner);
    // The tagline rows lead, and they are the ones with no label: an
    // empty label means "this row continues the sentence above it",
    // and the only labelled rows after it are the facts.
    let tagline_rows = rows.iter().take_while(|row| row.label.is_empty()).count();
    for (index, row) in rows.iter().enumerate() {
        if index == tagline_rows {
            out.push_str(&rule_row(inner, PAD, palette));
        }

        out.push_str(&body_row(row, inner, PAD, palette));
    }
    out.push_str(
        &palette
            .card_border
            .wrap(&format!("╰{}╯", "─".repeat(outer - 2))),
    );
    out.push('\n');
    out
}

/// One row of the box: the padding, the label in its own column, the
/// value beside it, and the padding that closes the row.
///
/// The label and the value are painted separately on purpose: the
/// label names a field and the value is the fact, so one role for
/// both would make the card a wall of one color.
fn body_row(
    row: &frontend::view::StartCardRow,
    inner: usize,
    pad: &str,
    palette: &Palette,
) -> String {
    // Measured in DISPLAY COLUMNS, not chars. `start_card_rows` wraps
    // every value to a column budget (`wrap_text`/`display_width`), so
    // a wide glyph already costs two of those columns; charging it one
    // fill column as well (as `chars().count()` does) makes the row
    // wider than the frame it is drawn in, and a terminal hard-wraps
    // the card — the one thing this renderer's own comment forbids.
    let used =
        frontend::view::display_width(&row.label) + frontend::view::display_width(&row.value);
    let fill = " ".repeat(inner.saturating_sub(used));
    let mut out = String::new();
    out.push_str(&palette.card_border.wrap("│"));
    out.push_str(pad);
    out.push_str(&palette.card_label.wrap(&row.label));
    out.push_str(&palette.card_value.wrap(&row.value));
    out.push_str(&fill);
    out.push_str(pad);
    out.push_str(&palette.card_border.wrap("│"));
    out.push('\n');
    out
}

/// The hairline rule between the tagline and the facts.
///
/// Drawn in the frame's role and inset by the same padding as the
/// rows, so it reads as part of the box rather than as a divider
/// someone dropped in: a rule in the values' role would be the
/// brightest line on the card and would split it in two.
fn rule_row(inner: usize, pad: &str, palette: &Palette) -> String {
    let mut out = String::new();
    out.push_str(&palette.card_border.wrap("│"));
    out.push_str(pad);
    out.push_str(&palette.card_border.wrap(&"─".repeat(inner)));
    out.push_str(pad);
    out.push_str(&palette.card_border.wrap("│"));
    out.push('\n');
    out
}

/// Render one settled reply for the terminal: slash-command
/// answers become a `▌` board in the system role (machine text,
/// visibly not a reply), ordinary replies wear the assistant
/// role whole.
pub(crate) fn render_reply(palette: &Palette, command: bool, text: &str) -> String {
    if !command {
        return palette.assistant.wrap(text);
    }
    let mut out = String::new();
    for (index, line) in text.lines().enumerate() {
        if index > 0 {
            out.push('\n');
        }
        out.push_str(&palette.system.wrap(&format!("▌ {line}")));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use frontend::view::StartFact;

    #[test]
    fn parses_theme_roles_into_ansi() {
        let roles = parse_roles(
            "# theme: test\nuser = { bold = true, fg = \"lightyellow\" }\nerror = { bold = true, fg = \"lightred\", bg = \"red\" }\nsystem = { italic = true, fg = \"gray\" }\n",
        );
        let mut palette = Palette::defaults();
        palette.apply(&roles);
        assert_eq!(palette.user.wrap("x"), "\u{1b}[1;93mx\u{1b}[0m");
        assert_eq!(palette.error.wrap("x"), "\u{1b}[1;91;41mx\u{1b}[0m");
        assert_eq!(palette.system.wrap("x"), "\u{1b}[3;90mx\u{1b}[0m");
    }

    #[test]
    fn the_fresh_default_is_dark_semantic_with_a_teal_accent() {
        let palette = Palette::defaults();
        assert_eq!(
            palette.user.wrap("you"),
            "\u{1b}[1;38;2;45;212;191myou\u{1b}[0m"
        );
        assert_eq!(palette.assistant.wrap("wisp"), "\u{1b}[37mwisp\u{1b}[0m");
        assert_eq!(palette.system.wrap("notice"), "\u{1b}[3;90mnotice\u{1b}[0m");
        assert_eq!(
            palette.card_title.wrap("wisp 0.1.0"),
            "\u{1b}[1;38;2;45;212;191mwisp 0.1.0\u{1b}[0m"
        );
        assert_eq!(
            palette.card_label.wrap("model"),
            "\u{1b}[38;2;45;212;191mmodel\u{1b}[0m"
        );
        assert_eq!(
            palette.card_value.wrap("local"),
            "\u{1b}[1;37mlocal\u{1b}[0m"
        );
    }

    /// The teal names are the cyan slot and its bright twin, so a
    /// theme can say what it means and get the code it expects.
    #[test]
    fn the_teal_names_are_the_cyan_slot() {
        let roles = parse_roles(
            "user = { fg = \"teal\" }\nassistant = { fg = \"lightteal\" }\nerror = { fg = \"teal\", bg = \"teal\" }\n",
        );
        let mut palette = Palette::defaults();
        palette.apply(&roles);
        assert_eq!(palette.user.wrap("x"), "\u{1b}[36mx\u{1b}[0m");
        assert_eq!(palette.assistant.wrap("x"), "\u{1b}[96mx\u{1b}[0m");
        assert_eq!(palette.error.wrap("x"), "\u{1b}[36;46mx\u{1b}[0m");
    }

    /// An exact colour is painted exactly: a theme that asks for a
    /// hex triplet gets that colour, not the terminal's nearest
    /// palette slot. On a ground whose cyan slot is a rose, that is
    /// the difference between asking for teal and getting teal.
    #[test]
    fn a_hex_colour_is_painted_exactly() {
        let roles = parse_roles(
            "user = { bold = true, fg = \"#2dd4bf\" }\nerror = { fg = \"#112233\", bg = \"#445566\" }\n",
        );
        let mut palette = Palette::defaults();
        palette.apply(&roles);
        assert_eq!(
            palette.user.wrap("x"),
            "\u{1b}[1;38;2;45;212;191mx\u{1b}[0m",
            "the foreground is the exact colour"
        );
        assert_eq!(
            palette.error.wrap("x"),
            "\u{1b}[38;2;17;34;51;48;2;68;85;102mx\u{1b}[0m",
            "the background is the exact colour too"
        );
        // A value that only looks like a colour is not one: it falls
        // back to the named-colour path, which refuses it, so the
        // role carries no colour rather than a wrong one.
        let roles = parse_roles("user = { fg = \"#12345\" }\n");
        let mut palette = Palette::defaults();
        palette.apply(&roles);
        assert_eq!(palette.user.wrap("x"), "x");
    }

    #[test]
    fn reset_and_mono_roles_stay_quiet() {
        let roles = parse_roles("assistant = { fg = \"reset\" }\n");
        let mut palette = Palette::defaults();
        palette.apply(&roles);
        // fg=reset is a real code (terminal default), not "plain":
        // a mono theme must be able to *remove* the default white.
        assert_eq!(palette.assistant.wrap("x"), "\u{1b}[39mx\u{1b}[0m");
        let plain = Role::default();
        assert_eq!(plain.wrap("x"), "x", "a plain role adds no escapes");
    }

    #[test]
    fn malformed_theme_lines_never_break_parsing() {
        let roles = parse_roles("nonsense\nassistant = nope\nweird = { fg = \"red\" }\n");
        assert_eq!(roles.len(), 1, "only the braced role parses: {roles:?}");
    }

    /// The line surface has no region to fill. The operator's role
    /// paints the prompt here, and a prompt is a label rather than a
    /// message, so the theme's background — the field the fullscreen
    /// surface paints the operator's message on — is dropped and the
    /// prompt keeps the weight and the colour it always had.
    #[test]
    fn the_operator_role_drops_the_background_the_theme_gives_it() {
        let roles =
            parse_roles("user = { bold = true, fg = \"lightyellow\", bg = \"darkgray\" }\n");
        let mut palette = Palette::defaults();
        palette.apply(&roles);
        assert_eq!(
            palette.user.wrap("x"),
            "\u{1b}[1;93mx\u{1b}[0m",
            "the prompt keeps its weight and its colour and drops the field"
        );
        // Another role's background is the theme's own business and is
        // kept: the error banner is a field the operator reads.
        let roles = parse_roles("error = { bold = true, fg = \"lightred\", bg = \"red\" }\n");
        let mut palette = Palette::defaults();
        palette.apply(&roles);
        assert_eq!(
            palette.error.wrap("x"),
            "\u{1b}[1;91;41mx\u{1b}[0m",
            "another role keeps the whole theme"
        );
    }

    #[test]
    fn board_boxes_the_start_card_to_one_width() {
        let palette = Palette::default();
        let block = StartBlock {
            brand: "wisp 0.1.0".to_string(),
            tagline: "ask how to use or extend Wisp".to_string(),
            facts: vec![StartFact {
                label: "model".to_string(),
                value: "no provider yet".to_string(),
            }],
        };
        let out = board(&block, 40, &palette);
        let rows: Vec<&str> = out.lines().collect();
        // Title, tagline, the rule, the fact, the foot.
        assert_eq!(rows.len(), 5);
        assert!(
            rows[0].starts_with("╭─ wisp 0.1.0"),
            "title in border: {}",
            rows[0]
        );
        assert!(rows[1].starts_with("│ ask how"), "tagline: {}", rows[1]);
        // The rule is what tells a greeting from a fact.
        assert!(
            rows[2].starts_with("│ ──"),
            "a hairline rule separates the tagline from the facts: {}",
            rows[2]
        );
        assert!(rows[3].starts_with("│ model"), "fact row: {}", rows[3]);
        assert!(rows[4].starts_with('╰'), "bottom: {}", rows[4]);
        assert!(
            rows.iter()
                .all(|row| frontend::view::display_width(row)
                    == frontend::view::display_width(rows[0])),
            "every row is the same width in COLUMNS (chars is what hid the \
             wide-glyph defect): {rows:?}"
        );
    }

    /// A wide glyph does not widen the card.
    ///
    /// The values are wrapped to a COLUMN budget upstream
    /// (`wrap_text`/`display_width`), so a CJK character already costs
    /// two of those columns. Padding the row by `chars().count()` then
    /// charged it a fill column as well, and the row came out wider
    /// than the frame: a 64-column value of U+4E2D inside `inner` 76
    /// rendered 114 columns against an 80-column card, which a
    /// terminal hard-wraps. The width assertion above could not catch
    /// it because it also counted chars.
    #[test]
    fn a_wide_glyph_does_not_widen_the_card() {
        let palette = Palette::default();
        let block = StartBlock {
            brand: "wisp 0.1.0".to_string(),
            tagline: "ask how to use or extend Wisp".to_string(),
            facts: vec![
                StartFact {
                    label: "model".to_string(),
                    value: "\u{4E2D}".repeat(20),
                },
                StartFact {
                    label: "context".to_string(),
                    value: "AGENTS.md".to_string(),
                },
            ],
        };
        let out = board(&block, 80, &palette);
        let rows: Vec<&str> = out.lines().collect();
        let widths: Vec<usize> = rows
            .iter()
            .map(|row| frontend::view::display_width(row))
            .collect();
        let first = widths[0];
        assert!(
            first <= 80,
            "the card fits the terminal it is drawn in: {first} > 80 in {rows:?}"
        );
        assert!(
            widths.iter().all(|w| *w == first),
            "every row measures the same in columns, wide glyphs included: \
             {widths:?} in {rows:?}"
        );
    }

    /// A theme can retune the card's labels without touching anything
    /// else on the card.
    ///
    /// The four `card_*` roles exist so a terminal that washes out one
    /// part of the card can fix that part: the colors that read on one
    /// ground do not read on another, and the operator is the only one
    /// who can see the difference. A knob that quietly moved a
    /// neighbour would be worse than no knob — the operator would
    /// retune the labels and find the values changed underneath.
    #[test]
    fn a_card_role_override_moves_only_its_own_part() {
        let block = StartBlock {
            brand: "wisp 0.1.0".to_string(),
            tagline: "ask how to use or extend Wisp".to_string(),
            facts: vec![StartFact {
                label: "model".to_string(),
                value: "no provider yet".to_string(),
            }],
        };
        let base = Palette::defaults();
        let styled = board(&block, 60, &base);

        let mut retuned = base.clone();
        retuned.card_label = role_from(&[("fg", "lightmagenta")]);
        let out = board(&block, 60, &retuned);

        assert_ne!(out, styled, "the label override reaches the card");
        // The magenta label is present; everything else is unchanged.
        // The label column is padded by the shared layout, so the
        // assertion asks for the wrapped label text rather than
        // guessing the padding width.
        assert!(
            out.contains("\u{1b}[95mmodel"),
            "the labels wear the override: {out:?}"
        );
        assert!(
            out.contains(&retuned.card_value.wrap("no provider yet")),
            "the values keep their own role: {out:?}"
        );
        // Nothing else moved: strip the label role from both and the
        // remaining cards are identical. Both label renderings are
        // removed — the default's and the override's — so the
        // comparison is about what the retune touched, not about
        // which bytes the labels happened to be.
        // Prove the rest of the card is untouched WITHOUT deleting the
        // border: the border is `ESC[90m│ESC[0m`, and a comparison that
        // strips every `ESC[9` span deletes the very thing it claims to
        // rule out. Instead, substitute only the two known label spans
        // (default and override) with a marker, and require the whole
        // card — border, rule, title, values — to be byte-identical.
        // Two spans carry the label role: the padded label cell, and
        // the empty cell a tagline row has where a label would be. Both
        // are the role's, so both are substituted.
        let normalize = |text: &str, label: &Role| {
            text.replace(&label.wrap("model  "), "<LABEL>")
                .replace(&label.wrap(""), "<EMPTY-LABEL>")
        };
        let base_norm = normalize(&styled, &base.card_label);
        let out_norm = normalize(&out, &retuned.card_label);
        assert_eq!(
            base_norm, out_norm,
            "only the label span differs; border, rule, title and values are byte-identical"
        );
        // The border and the rule are still there, in the frame's role,
        // on both sides — the assertion above would pass if both cards
        // had lost their frame.
        let frame = &base.card_border;
        for (name, text) in [("default", &base_norm), ("overridden", &out_norm)] {
            assert!(
                text.contains(&frame.wrap("│")),
                "{name}: the frame's side glyphs survive"
            );
            assert!(text.contains("───"), "{name}: the hairline rule survives");
        }
        assert!(
            !out.contains(&role_from(&[("fg", "lightmagenta")]).wrap("no provider yet")),
            "and it never repaints a value: {out:?}"
        );
    }

    /// A theme that names no `card_*` role keeps that theme's own look.
    ///
    /// This is the whole promise of deriving instead of hardcoding:
    /// `mono` says "no colour at all", and `high-contrast` says
    /// "every role is visible". A card with compiled-in colours would
    /// repaint both — `mono` would gain a gold title, which is the one
    /// thing its file forbids. So each shipped theme is loaded and the
    /// card is required to be made of *that theme's* roles, which is
    /// checkable without knowing any of the colours.
    #[test]
    fn a_theme_without_card_roles_keeps_that_themes_look() {
        for theme in [
            "mono",
            "high-contrast",
            "solarized",
            "github-dark",
            "default",
        ] {
            let body = cli::themes::builtin_body(theme).expect("a shipped theme");
            let roles = parse_roles(body);
            let named: std::collections::BTreeSet<String> =
                roles.iter().map(|(name, _)| name.clone()).collect();
            let mut palette = Palette::defaults();
            palette.apply(&roles);
            palette.derive_card_roles(&named);

            // The derivation, stated as the property: an unnamed card
            // role is the transcript role it stands in for.
            for (card, transcript) in [
                ("card_title", "system"),
                ("card_border", "system"),
                ("card_label", "system"),
                ("card_value", "assistant"),
            ] {
                if named.contains(card) {
                    continue;
                }
                let card_role = match card {
                    "card_title" => &palette.card_title,
                    "card_border" => &palette.card_border,
                    "card_label" => &palette.card_label,
                    _ => &palette.card_value,
                };
                let transcript_role = if transcript == "system" {
                    &palette.system
                } else {
                    &palette.assistant
                };
                assert_eq!(
                    card_role, transcript_role,
                    "{theme}: an unnamed {card} must be the theme's {transcript}"
                );
            }
        }

        // And the one theme that forbids colour stays colourless: its
        // card roles may only carry attributes, never a colour code.
        let body = cli::themes::builtin_body("mono").expect("mono ships");
        let roles = parse_roles(body);
        let named: std::collections::BTreeSet<String> =
            roles.iter().map(|(name, _)| name.clone()).collect();
        let mut mono = Palette::defaults();
        mono.apply(&roles);
        mono.derive_card_roles(&named);
        for (name, role) in [
            ("title", &mono.card_title),
            ("border", &mono.card_border),
            ("label", &mono.card_label),
            ("value", &mono.card_value),
        ] {
            let codes = role.codes.join(";");
            assert!(
                !codes.contains("3") || codes.contains("39"),
                "mono's card {name} keeps the reset foreground, not a colour: {codes:?}"
            );
        }
    }

    #[test]
    fn slash_replies_render_as_a_system_board() {
        let palette = Palette::defaults();
        let out = render_reply(&palette, true, "posture: tools run\nsecond line");
        assert!(out.contains("▌ posture: tools run"), "boarded: {out:?}");
        assert!(out.contains("▌ second line"), "every line boarded: {out:?}");
        let reply = render_reply(&palette, false, "hello there");
        assert_eq!(reply, palette.assistant.wrap("hello there"));
    }
}
