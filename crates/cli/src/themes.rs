//! Named theme files: a directory of `.toml` files under
//! `~/.config/wisp/themes/` where each file is a complete set of role
//! overrides. The current theme is the one written to
//! `~/.config/wisp/styles.toml`; switching copies a theme file there and
//! reloads.
//!
//! The built-in themes are shipped in `dist/themes/` and embedded via
//! `include_str!` so `cargo install` and offline builds work without a
//! network fetch. On first run, the loader seeds the user's themes
//! directory with copies of the built-ins; subsequent runs leave the
//! directory alone so user edits survive.

use std::path::{Path, PathBuf};

/// One built-in theme: its on-disk filename (without `.toml`) and the
/// file content. The filename is the name the operator types at
/// `/styles <name>`.
struct BuiltinTheme {
    name: &'static str,
    body: &'static str,
}

/// The five themes every Wisp install ships with.
const BUILTIN_THEMES: &[BuiltinTheme] = &[
    BuiltinTheme {
        name: "default",
        body: include_str!("../../../dist/themes/default.toml"),
    },
    BuiltinTheme {
        name: "solarized",
        body: include_str!("../../../dist/themes/solarized.toml"),
    },
    BuiltinTheme {
        name: "github-dark",
        body: include_str!("../../../dist/themes/github-dark.toml"),
    },
    BuiltinTheme {
        name: "high-contrast",
        body: include_str!("../../../dist/themes/high-contrast.toml"),
    },
    BuiltinTheme {
        name: "mono",
        body: include_str!("../../../dist/themes/mono.toml"),
    },
];

/// The active theme file (`styles.toml`), sibling of the themes
/// directory: what the line session's print layer paints from.
pub fn styles_path() -> Option<PathBuf> {
    themes_dir().and_then(|dir| dir.parent().map(|parent| parent.join("styles.toml")))
}

/// A built-in theme's file body, by name.
///
/// The plain surface needs the *shipped default* rather than the
/// operator's active file: its compiled-in fallback paints the
/// default theme, and the default theme is where the card's own roles
/// are declared. Reading it here keeps that declaration in one place
/// (`dist/themes/default.toml`) instead of restating it in Rust.
pub fn builtin_body(name: &str) -> Option<&'static str> {
    BUILTIN_THEMES
        .iter()
        .find(|theme| theme.name == name)
        .map(|theme| theme.body)
}

/// Where named themes live. Sibling of `styles.toml` so a user who
/// edits one file never accidentally rewrites another.
pub fn themes_dir() -> Option<PathBuf> {
    config::credentials::default_path()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("themes")))
}

/// Seed the themes directory with the built-in themes. Idempotent:
/// a directory that already exists is left alone, and individual
/// files that already exist are not overwritten. The user owns their
/// themes directory once it exists, and overwriting their edits on
/// every startup would be the wrong default.
pub fn seed_themes_dir(dir: &Path) -> std::io::Result<()> {
    if !dir.exists() {
        std::fs::create_dir_all(dir)?;
    }
    for theme in BUILTIN_THEMES {
        let path = dir.join(format!("{}.toml", theme.name));
        if !path.exists() {
            std::fs::write(&path, theme.body)?;
        }
    }
    Ok(())
}

/// List the names of every theme file in the directory, sorted. The
/// extension is stripped; the name is what `/styles <name>` accepts.
pub fn list_themes(dir: &Path) -> std::io::Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if let Some(stem) = name.strip_suffix(".toml") {
            names.push(stem.to_string());
        }
    }
    names.sort();
    Ok(names)
}

/// Resolve a theme name to its file path. The name must match a file
/// in the themes directory; `/styles` usage errors are clearer when
/// the driver returns the candidate list rather than guessing.
///
/// Symlinks in the themes directory are refused: a hardlink or
/// symlink that points outside the dir could leak the contents of an
/// arbitrary readable file into `styles.toml` via `write_active_theme`.
/// The user owns the dir today, so the cost is hardening, not
/// privilege — and the path the operator typed is still a valid
/// theme by name even if the on-disk file is a real file.
pub fn theme_path(dir: &Path, name: &str) -> Option<PathBuf> {
    // Reject path traversal early: a name like `../foo` must not
    // escape the themes directory, even if the file happens to exist.
    if name.is_empty()
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
        || name.contains('\0')
    {
        return None;
    }
    let path = dir.join(format!("{name}.toml"));
    if !path.starts_with(dir) || !path.is_file() {
        return None;
    }
    // Refuse any symlink component: a regular file is the only
    // shape the rest of the loader can trust to be a theme by
    // intent. `symlink_metadata` does not follow the link, so its
    // file_type reports the link itself.
    if std::fs::symlink_metadata(&path)
        .ok()
        .map(|meta| meta.file_type().is_symlink())
        .unwrap_or(true)
    {
        return None;
    }
    Some(path)
}

/// Read the `# theme: <name>` header from a styles file. The header
/// is a comment line the switcher writes so a file is self-describing;
/// files written by hand without the header are reported as
/// `(custom)`.
pub fn detect_theme_name(text: &str) -> String {
    for line in text.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("#") else {
            // First non-comment line: the file has no header.
            return "(custom)".to_string();
        };
        let rest = rest.trim();
        let Some(name) = rest.strip_prefix("theme:") else {
            continue;
        };
        return name.trim().to_string();
    }
    "(custom)".to_string()
}

/// Build the palette entries the theme picker shows. The current
/// theme carries a `current` tag and `active` trust so it stands out
/// from the rest; unknown names get a generic `custom theme`
/// description so a hand-written file in the directory still renders
/// something useful.
pub fn build_theme_palette(names: &[String], current: &str) -> Vec<frontend::view::PaletteCommand> {
    use frontend::view::PaletteCommand;
    const DESCRIPTIONS: &[(&str, &str)] = &[
        ("default", "dark semantic theme with a teal primary accent"),
        ("solarized", "warm, muted colors for dim rooms"),
        (
            "github-dark",
            "GitHub-inspired dark, blue accent, high contrast",
        ),
        ("high-contrast", "bold, bright, accessibility-first"),
        ("mono", "no color, just bold/italic/reverse"),
    ];
    names
        .iter()
        .map(|name| {
            let (tag, summary) = if name == current {
                ("current", "currently active")
            } else {
                let summary = DESCRIPTIONS
                    .iter()
                    .find(|(known, _)| *known == name)
                    .map(|(_, summary)| *summary)
                    .unwrap_or("custom theme");
                ("theme", summary)
            };
            PaletteCommand::new(
                name,
                "",
                summary,
                tag,
                "theme",
                if name == current { "active" } else { "builtin" },
                false,
            )
        })
        .collect()
}

/// Switch to a named theme: copy the theme file's body into
/// `styles.toml` with a `# theme: <name>` header so the active file
/// is self-describing. Returns the body that was written.
pub fn write_active_theme(
    styles_path: &Path,
    theme_path: &Path,
    theme_name: &str,
) -> std::io::Result<String> {
    let body = std::fs::read_to_string(theme_path)?;
    let header = format!(
        "# theme: {theme_name}\n# Generated by `/styles {theme_name}`. \
         Edit freely, or switch with `/styles <name>`.\n\n"
    );
    let combined = format!("{header}{body}");
    std::fs::write(styles_path, &combined)?;
    Ok(combined)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A per-test scratch directory, unique by counter and stamp.
    ///
    /// The pid-keyed form this replaces (`wisp-themes-<pid>`) is shared
    /// by every test in the binary: two threads seeding and editing
    /// `default.toml` in the same directory would race, and the
    /// second seed would then "clobber" an edit a sibling test had
    /// already made its own. Observed as an intermittent
    /// `user edits survive` failure once the workspace run's timing
    /// shifted. `testsupport::scratch::scratch` is the same
    /// helper the session fixtures use, so one isolation contract
    /// covers the crate.
    fn temp_dir() -> std::path::PathBuf {
        testsupport::scratch::scratch("wisp-themes").into_path()
    }

    #[test]
    fn seed_writes_builtins_only_when_missing() {
        let dir = temp_dir();
        seed_themes_dir(&dir).unwrap();
        let names = list_themes(&dir).unwrap();
        assert!(names.contains(&"default".to_string()));
        assert!(names.contains(&"solarized".to_string()));
        assert!(names.contains(&"github-dark".to_string()));
        assert!(names.contains(&"high-contrast".to_string()));
        assert!(names.contains(&"mono".to_string()));

        // User edits a file; a second seed must not clobber it.
        let edited = dir.join("default.toml");
        std::fs::write(&edited, "user = { bold = true }").unwrap();
        seed_themes_dir(&dir).unwrap();
        let body = std::fs::read_to_string(&edited).unwrap();
        assert_eq!(body, "user = { bold = true }", "user edits survive");
    }

    #[test]
    fn path_traversal_is_rejected() {
        let dir = temp_dir();
        seed_themes_dir(&dir).unwrap();
        assert!(theme_path(&dir, "../default").is_none());
        assert!(theme_path(&dir, "default/../foo").is_none());
        assert!(theme_path(&dir, "").is_none());
        assert!(theme_path(&dir, "default\0").is_none());
        assert!(theme_path(&dir, "nope").is_none());
        assert!(theme_path(&dir, "default").is_some());
        // A symlink in the themes dir is refused, even when the target
        // is a real file: the loader cannot prove the symlink is a
        // theme by intent, and `write_active_theme` would copy its
        // contents into styles.toml verbatim.
        let link = dir.join("escape.toml");
        std::os::unix::fs::symlink("/etc/hostname", &link).expect("symlink");
        assert!(
            theme_path(&dir, "escape").is_none(),
            "a symlink is not a theme: {link:?}"
        );
        std::fs::remove_file(&link).expect("remove symlink");
    }

    #[test]
    fn header_round_trips() {
        let text = "# theme: solarized\n# comment\nuser = { bold = true }\n";
        assert_eq!(detect_theme_name(text), "solarized");
        let text = "user = { bold = true }\n";
        assert_eq!(detect_theme_name(text), "(custom)");
    }

    #[test]
    fn picker_marks_the_current_theme() {
        let names = vec![
            "default".to_string(),
            "solarized".to_string(),
            "github-dark".to_string(),
            "high-contrast".to_string(),
            "mono".to_string(),
        ];
        let entries = build_theme_palette(&names, "solarized");
        let solarized = entries
            .iter()
            .find(|e| e.name == "solarized")
            .expect("solarized in palette");
        assert_eq!(solarized.category, "current");
        assert_eq!(solarized.summary, "currently active");
        assert_eq!(solarized.trust, "active");
        let default = entries
            .iter()
            .find(|e| e.name == "default")
            .expect("default in palette");
        assert_eq!(default.category, "theme");
        assert_eq!(default.surface, "theme");
        // The current theme is not destructive; the picker never shows
        // a red marker on a theme row.
        assert!(!default.destructive);
    }

    #[test]
    fn picker_handles_a_custom_theme() {
        let names = vec!["default".to_string(), "midnight".to_string()];
        let entries = build_theme_palette(&names, "default");
        let midnight = entries
            .iter()
            .find(|e| e.name == "midnight")
            .expect("custom theme in palette");
        assert_eq!(midnight.summary, "custom theme");
    }

    /// Every shipped theme names at least one of the documented
    /// roles, and no theme file is empty. A theme that fails to name
    /// a role is a parse error somewhere in the pipeline; this gate
    /// stands in for the deeper parse check the retired renderer
    /// ran (its fixtures live under `archive/tui/retirement-20261029`)
    /// so a shipped file with no role entries cannot slip past on
    /// the CLI side.
    #[test]
    fn every_builtin_theme_names_a_known_role() {
        for theme in BUILTIN_THEMES {
            let (roles, problems) = parse_role_overlay(theme.body);
            assert!(
                problems.is_empty(),
                "builtin theme {:?} has parse problems: {problems:?}",
                theme.name
            );
            assert!(
                roles.iter().any(|(name, _)| *name == "user"),
                "builtin theme {:?} names the `user` role: {roles:?}",
                theme.name
            );
        }
    }

    /// The GitHub-inspired dark theme names every role the renderer
    /// knows, so no role inherits a colour the theme did not choose.
    /// The count is the renderer role table's: fifteen.
    #[test]
    fn the_github_dark_theme_names_every_role() {
        let theme = BUILTIN_THEMES
            .iter()
            .find(|theme| theme.name == "github-dark")
            .expect("github-dark ships");
        let (roles, problems) = parse_role_overlay(theme.body);
        assert!(
            problems.is_empty(),
            "github-dark has parse problems: {problems:?}"
        );
        assert_eq!(
            roles.len(),
            15,
            "github-dark names all fifteen roles: {roles:?}"
        );
    }

    /// The picker says what each shipped theme is, so the row is more
    /// than a name.
    #[test]
    fn the_picker_describes_the_shipped_themes() {
        let names: Vec<String> = BUILTIN_THEMES
            .iter()
            .map(|theme| theme.name.to_string())
            .collect();
        let entries = build_theme_palette(&names, "github-dark");
        let github = entries
            .iter()
            .find(|entry| entry.name == "github-dark")
            .expect("github-dark in palette");
        assert_eq!(github.category, "current");
        assert_eq!(github.summary, "currently active");
        let other = entries
            .iter()
            .find(|entry| entry.name == "default")
            .expect("default in palette");
        assert_eq!(
            other.summary, "dark semantic theme with a teal primary accent",
            "a shipped theme says what it is"
        );
    }

    /// The high-contrast theme keeps its warning states legible:
    /// black-on-yellow for `cancelled`, black-on-cyan for
    /// `tool_running`, white-on-red for `error` / `tool_failed` /
    /// `palette_destructive`, and white-on-green for `tool_done`.
    /// The pair is what the file promises — bright-on-bright pairs
    /// are a real bug the dark-on-cyan or dark-on-yellow text
    /// rewrites; this gate stands in for the renderer's merge, so
    /// a future edit that drops a color would fail here before it
    /// could ship a `cancelled` row that disappeared into its
    /// background.
    #[test]
    fn high_contrast_warning_states_stay_legible() {
        let theme = BUILTIN_THEMES
            .iter()
            .find(|theme| theme.name == "high-contrast")
            .expect("high-contrast ships");
        let (roles, problems) = parse_role_overlay(theme.body);
        assert!(problems.is_empty(), "{problems:?}");
        let pairs: &[(&str, &str, &str)] = &[
            ("cancelled", "black", "yellow"),
            ("tool_running", "black", "cyan"),
            ("tool_done", "white", "green"),
            ("tool_failed", "white", "red"),
            ("error", "white", "red"),
            ("palette_destructive", "white", "red"),
            ("banner", "white", "darkgray"),
            ("approval_prompt", "white", "magenta"),
            ("palette_current", "black", "white"),
        ];
        for (role, fg, bg) in pairs {
            let entry = roles
                .iter()
                .find(|(name, _)| name == role)
                .unwrap_or_else(|| panic!("{role:?} missing in high-contrast: {roles:?}"));
            assert_eq!(entry.1.fg.as_deref(), Some(*fg), "{role} fg");
            assert_eq!(entry.1.bg.as_deref(), Some(*bg), "{role} bg");
        }
    }

    /// The monochrome theme must actually be monochrome. Its file
    /// header promises "no color at all", and `fg = "reset"` is the
    /// only way to carry that through the merge — an omitted `fg`
    /// inherits the default table's color. The retired renderer
    /// asserted its own merge; here we pin the file the loader
    /// ships, so a future `fg = "reset"` dropped from any one role
    /// fails here before it can ship a `mono` that is no longer
    /// monochrome.
    ///
    /// The count is the loader's own: every role the theme format
    /// knows is named, and each one resets both of its colours. The
    /// stronger half — that the file names *every* role the renderer
    /// knows, so an unnamed role cannot inherit a colour — belonged
    /// to the retired renderer, where the role table lived
    /// (`archive/tui/retirement-20261029/crates/tuilib/src/styles.rs`).
    #[test]
    fn the_mono_theme_names_reset_on_every_role() {
        let theme = BUILTIN_THEMES
            .iter()
            .find(|theme| theme.name == "mono")
            .expect("mono ships");
        let (roles, problems) = parse_role_overlay(theme.body);
        assert!(problems.is_empty(), "mono has parse problems: {problems:?}");
        assert_eq!(roles.len(), 15, "mono names all fifteen roles: {roles:?}");
        for (role, entry) in &roles {
            assert_eq!(
                entry.fg.as_deref(),
                Some("reset"),
                "mono {role} lost its fg reset: {entry:?}"
            );
            assert_eq!(
                entry.bg.as_deref(),
                Some("reset"),
                "mono {role} lost its bg reset: {entry:?}"
            );
        }
    }

    /// The switch a `/styles <name>` performs, end to end.
    ///
    /// Each piece here was already tested; what was missing is any
    /// caller. `cmd_styles` answered every argument with "theme switch
    /// is recorded for renderable surfaces" and never touched these
    /// functions, so the theme picker in the view was a silent no-op
    /// that claimed success. This drives the same four calls the
    /// command now makes — seed, resolve, write, re-detect — and
    /// asserts the active file names the theme the operator asked for,
    /// which is what "switched" has to mean.
    #[test]
    fn a_named_switch_writes_an_active_file_that_names_that_theme() {
        let scratch = testsupport::scratch::scratch("named-switch");
        let dir = scratch.join("themes");
        let styles = scratch.join("styles.toml");
        seed_themes_dir(&dir).expect("seeds the shipped themes");
        for name in ["mono", "github-dark", "solarized"] {
            let theme_file = theme_path(&dir, name).expect("the shipped theme resolves");
            write_active_theme(&styles, &theme_file, name).expect("the switch writes");
            let text = std::fs::read_to_string(&styles).expect("the active file is readable");
            assert_eq!(
                detect_theme_name(&text),
                name,
                "the active file names the theme the operator switched to"
            );
        }
        // A name that is not a theme is refused by the same traversal
        // guard the command relies on, so `/styles ../etc/passwd`
        // cannot copy an arbitrary file into styles.toml.
        assert!(
            theme_path(&dir, "../etc/passwd").is_none(),
            "traversal refused"
        );
        assert!(
            theme_path(&dir, "nope").is_none(),
            "an unknown name refused"
        );
    }

    /// `fg = "reset"` survives the round trip through the file the
    /// loader actually writes. `write_active_theme` copies the
    /// built-in body into `styles.toml`, `/styles <name>` reloads
    /// through `apply_styles_text`, and the two are separate parses
    /// — so a body that only parsed once would ship a theme that
    /// colors itself on the second read. Parsing the emitted file
    /// is the assertion.
    #[test]
    fn the_mono_theme_survives_a_write_and_reparse_round_trip() {
        let scratch = testsupport::scratch::scratch("mono-theme-round-trip");
        seed_themes_dir(&scratch).expect("seed is idempotent");
        let theme_path = scratch.join("mono.toml");
        let styles = scratch.join("styles.toml");
        let written = write_active_theme(&styles, &theme_path, "mono")
            .expect("mono is written to styles.toml");
        let (roles, problems) = parse_role_overlay(&written);
        assert!(
            problems.is_empty(),
            "re-parsed mono has problems: {problems:?}"
        );
        let still_colored: Vec<&str> = roles
            .iter()
            .filter(|(_, entry)| entry.fg.as_deref() != Some("reset"))
            .map(|(name, _)| name.as_str())
            .collect();
        assert!(
            still_colored.is_empty(),
            "roles that lost their reset after the round trip: {still_colored:?}"
        );
    }

    /// Parse the role overlay the theme file actually uses. The
    /// grammar is a single line per role: `role = { key = value, ... }`
    /// with values for color keys as quoted strings. This parser keeps
    /// the active line CLI independent of the archived TUI renderer.
    fn parse_role_overlay(body: &str) -> (Vec<(String, ParsedRole)>, Vec<String>) {
        let mut out = Vec::new();
        let mut problems = Vec::new();
        for (index, line) in body.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let Some((name, rest)) = trimmed.split_once('=') else {
                continue;
            };
            let name = name.trim();
            let rest = rest.trim();
            if !rest.starts_with('{') || !rest.ends_with('}') {
                problems.push(format!(
                    "line {}: not a `{{ ... }}` entry: {line}",
                    index + 1
                ));
                continue;
            }
            let body = &rest[1..rest.len() - 1];
            let mut fg = None;
            let mut bg = None;
            for part in split_kv(body) {
                let Some((key, value)) = part.split_once('=') else {
                    problems.push(format!("line {}: bad field {part:?}", index + 1));
                    continue;
                };
                let key = key.trim();
                let value = value.trim().trim_matches('"');
                match key {
                    "fg" => fg = Some(value.to_string()),
                    "bg" => bg = Some(value.to_string()),
                    _ => {}
                }
            }
            out.push((
                name.to_string(),
                ParsedRole {
                    fg: fg.map(|v| v.to_string()),
                    bg: bg.map(|v| v.to_string()),
                },
            ));
        }
        (out, problems)
    }

    fn split_kv(body: &str) -> Vec<String> {
        let mut parts = Vec::new();
        let mut depth = 0;
        let mut current = String::new();
        for ch in body.chars() {
            match ch {
                '{' => {
                    depth += 1;
                    current.push(ch);
                }
                '}' => {
                    depth -= 1;
                    current.push(ch);
                }
                ',' if depth == 0 => {
                    parts.push(std::mem::take(&mut current));
                }
                other => current.push(other),
            }
        }
        if !current.trim().is_empty() {
            parts.push(current);
        }
        parts
    }

    #[derive(Debug)]
    struct ParsedRole {
        fg: Option<String>,
        bg: Option<String>,
    }
}
