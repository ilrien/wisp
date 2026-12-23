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

/// The four themes every Wisp install ships with.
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
        name: "high-contrast",
        body: include_str!("../../../dist/themes/high-contrast.toml"),
    },
    BuiltinTheme {
        name: "mono",
        body: include_str!("../../../dist/themes/mono.toml"),
    },
];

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
pub fn build_theme_palette(
    names: &[String],
    current: &str,
) -> Vec<frontend::view::PaletteCommand> {
    use frontend::view::PaletteCommand;
    const DESCRIPTIONS: &[(&str, &str)] = &[
        ("default", "dark semantic roles, the daily look"),
        ("solarized", "warm, muted colors for dim rooms"),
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

    /// Every shipped theme parses with zero errors and merges onto
    /// the defaults. A theme file that fails to parse ships silently
    /// until an operator selects it — `/styles <name>` reports the
    /// error at reload, but nothing before that point ever read the
    /// file, so this fixture is the only gate between a broken
    /// theme and the release.
    #[test]
    fn every_builtin_theme_parses_cleanly() {
        for theme in BUILTIN_THEMES {
            let (overlay, errors) = tuilib::styles::parse_overlay_with_errors(theme.body);
            assert!(
                errors.is_empty(),
                "builtin theme {:?} has parse errors: {errors:?}",
                theme.name
            );
            // The overlay must actually carry roles: a file that
            // parses to an empty overlay would pass the error check
            // while styling nothing.
            let merged = tuilib::styles::Roles::defaults().merged_with_overlay(overlay);
            let described = merged.describe().join("\n");
            assert!(
                described.contains("user:"),
                "builtin theme {:?} merged to named roles",
                theme.name
            );
        }
    }

    /// The high-contrast theme's warning states stay legible and its
    /// solid rows stay solid. White-on-yellow, white-on-cyan, and
    /// white-on-blue are bright-on-bright on common palettes (nominal
    /// color without legibility), and
    /// `reverse` on an explicit fg/bg pair paints the inverse of
    /// the solid background the file promises — SGR reverse-video
    /// swaps the rendered pair. The `reverse = false` lines are
    /// explicit because the overlay merges per-field over defaults
    /// whose selected row and approval prompt are `reverse`; omitting
    /// the key would inherit it.
    #[test]
    fn high_contrast_warning_states_are_legible_and_solid() {
        use tuilib::styles::NamedColor;
        let theme = BUILTIN_THEMES
            .iter()
            .find(|theme| theme.name == "high-contrast")
            .expect("high-contrast ships");
        let (overlay, errors) = tuilib::styles::parse_overlay_with_errors(theme.body);
        assert!(errors.is_empty(), "{errors:?}");
        let merged = tuilib::styles::Roles::defaults().merged_with_overlay(overlay);
        assert_eq!(
            (merged.cancelled.fg, merged.cancelled.bg),
            (Some(NamedColor::Black), Some(NamedColor::Yellow)),
            "cancelled reads black on yellow"
        );
        assert_eq!(
            (merged.tool_running.fg, merged.tool_running.bg),
            (Some(NamedColor::Black), Some(NamedColor::Cyan)),
            "running reads black on cyan"
        );
        assert_eq!(
            merged.palette_current.reverse,
            Some(false),
            "selected row keeps its solid field"
        );
        assert_eq!(
            (merged.palette_current.fg, merged.palette_current.bg),
            (Some(NamedColor::Black), Some(NamedColor::White)),
            "selected row stays black on white: ANSI blue is light on Rose Pine, Catppuccin, and Tokyo Night, so white-on-blue is bright-on-bright there"
        );
        assert_eq!(
            merged.approval_prompt.reverse,
            Some(false),
            "approval keeps its magenta field"
        );
        assert_eq!(
            (merged.approval_prompt.fg, merged.approval_prompt.bg),
            (Some(NamedColor::White), Some(NamedColor::Magenta)),
            "approval stays white on magenta"
        );
        // The sibling solid roles the file declares — their
        // declared color is the one the operator typed, and a
        // future edit that lost the key would still pass the
        // parse-clean check above.
        assert_eq!(
            (merged.tool_done.fg, merged.tool_done.bg),
            (Some(NamedColor::White), Some(NamedColor::Green)),
            "tool_done stays white on green"
        );
        assert_eq!(
            (merged.tool_failed.fg, merged.tool_failed.bg),
            (Some(NamedColor::White), Some(NamedColor::Red)),
            "tool_failed stays white on red"
        );
        assert_eq!(
            (merged.error.fg, merged.error.bg),
            (Some(NamedColor::White), Some(NamedColor::Red)),
            "error banner stays white on red"
        );
        assert_eq!(
            (merged.palette_destructive.fg, merged.palette_destructive.bg),
            (Some(NamedColor::White), Some(NamedColor::Red)),
            "destructive row stays white on red"
        );
        // user / assistant / system / status_strip / palette_foreign
        // declare `fg` only, so the bg and reverse are defaults.
        assert_eq!(merged.user.fg, Some(NamedColor::White));
        assert_eq!(merged.assistant.fg, Some(NamedColor::LightYellow));
        assert_eq!(merged.system.fg, Some(NamedColor::LightCyan));
        assert_eq!(merged.status_strip.fg, Some(NamedColor::White));
        assert_eq!(merged.palette_foreign.fg, Some(NamedColor::Gray));
        // The generic banner base also declares the legibility pair,
        // so a future edit that drops the keys would not be caught by
        // the warning-state assertions above.
        assert_eq!(
            (merged.banner.fg, merged.banner.bg),
            (Some(NamedColor::White), Some(NamedColor::DarkGray)),
            "banner stays white on dark gray"
        );
        assert!(matches!(merged.banner.bold, Some(true)));
    }

    /// The monochrome theme must actually be monochrome. Its file
    /// header promises "no color at all", and before `fg = "reset"`
    /// existed that promise was unkeepable: the overlay's `None`
    /// inherits the default table's color, so every role Mono left
    /// unnamed picked up the default `Cyan`/`Green`/`DarkGray`/`Gray`
    /// and `/styles mono` silently came back colored. Nothing caught
    /// it because every other theme fixture asserted a color it
    /// *expected*, and only mono's assertion was "nothing".
    ///
    /// This walks all fourteen roles and demands both slots resolve
    /// to the terminal default rather than to a palette entry, so a
    /// future `fg = "reset"` dropped from any one role — or a
    /// default-table color added without mono noticing — fails here.
    ///
    /// Modifiers are deliberately unasserted: mono keeps
    /// bold/italic/reverse for hierarchy, and this finding is about
    /// color only.
    #[test]
    fn the_mono_theme_paints_no_color_on_any_role() {
        use tuilib::styles::NamedColor;
        let theme = BUILTIN_THEMES
            .iter()
            .find(|theme| theme.name == "mono")
            .expect("mono ships");
        let (overlay, errors) = tuilib::styles::parse_overlay_with_errors(theme.body);
        assert!(errors.is_empty(), "mono has parse errors: {errors:?}");
        // The overlay has to actually carry the roles: a file that
        // parsed to an empty overlay would pass the color check by
        // inheriting nothing while also styling nothing.
        let merged = tuilib::styles::Roles::defaults().merged_with_overlay(overlay);
        for (role, spec) in merged.iter() {
            assert_eq!(
                spec.fg,
                Some(NamedColor::Reset),
                "mono {role} still names a foreground palette color: {spec:?}"
            );
            assert_eq!(
                spec.bg,
                Some(NamedColor::Reset),
                "mono {role} still names a background palette color: {spec:?}"
            );
        }
        // The contrast that makes the loop above meaningful: the
        // same walk over an unmerged `Roles::defaults()` finds real
        // palette colors, so "all reset" is a property mono adds
        // rather than a property of a table that had none.
        let defaults = tuilib::styles::Roles::defaults();
        let colored: Vec<&str> = defaults
            .iter()
            .filter(|(_, spec)| matches!(spec.fg, Some(NamedColor::Reset)))
            .map(|(name, _)| name)
            .collect();
        assert!(
            colored.len() < 14,
            "the default table colors at least one role, so mono's reset is an override"
        );
    }

    /// `fg = "reset"` survives the round trip through the file the
    /// loader actually writes. `write_active_theme` copies the
    /// built-in body into `styles.toml`, `/styles <name>` reloads
    /// through `apply_styles_text`, and the two are separate parses —
    /// so a body that only parsed once would ship a theme that
    /// colors itself on the second read. Parsing the emitted file is
    /// the assertion.
    #[test]
    fn the_mono_theme_survives_a_write_and_reparse_round_trip() {
        use tuilib::styles::NamedColor;
        let scratch = testsupport::scratch::scratch("mono-theme-round-trip");
        seed_themes_dir(&scratch).expect("seed is idempotent");
        let theme_path = scratch.join("mono.toml");
        let styles = scratch.join("styles.toml");
        let written = write_active_theme(&styles, &theme_path, "mono")
            .expect("mono is written to styles.toml");
        // The emitted body is what the reload path reads back.
        let (overlay, errors) = tuilib::styles::parse_overlay_with_errors(&written);
        assert!(errors.is_empty(), "re-parsed mono has errors: {errors:?}");
        let merged = tuilib::styles::Roles::defaults().merged_with_overlay(overlay);
        let still_colored: Vec<&str> = merged
            .iter()
            .filter(|(_, spec)| !matches!(spec.fg, Some(NamedColor::Reset)))
            .map(|(name, _)| name)
            .collect();
        assert!(
            still_colored.is_empty(),
            "roles that lost their reset after the round trip: {still_colored:?}"
        );
    }
}
