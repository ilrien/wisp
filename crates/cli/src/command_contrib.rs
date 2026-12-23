//! Bridge between `commands` and the CLI session layer (T13).
//!
//! The bridge implements the T12 contract for one source: prompt-asset
//! directories. Skill and plugin contribution is out of scope for this
//! slice and stays deferred under the contract's "future contract" row.
//!
//! Three responsibilities, each named in the doc:
//!
//! - **Discovery** is one explicit operator-named directory at session
//!   open; no ambient search, no `$PATH`. The asset crate's first-dir
//!   wins precedence, identical-shadow dedupe, and same-name + different
//!   body collision handling are reused unchanged. Same-owner +
//!   same-name + different body is reported as a startup diagnostic
//!   (the T12 collision rule for one owner).
//! - **Resolution** is session-only: `/<owner>/<command> args` looks
//!   up the qualified token in the indexed asset map; bare contributed
//!   names fail closed with an "owner/command required" hint, never
//!   prefix-guessed; argv never resolves a contributed command.
//! - **Listing** projects every discovered asset as a palette/help
//!   row carrying its owner prefix and a `project` trust marker
//!   (the literal that `CommandTrust::Project.as_str()` returns, kept
//!   here as a string so this bridge does not re-declare `CommandTrust`
//!   across crate boundaries for a one-field use).
//!
//! Discovery is read-only: rows are metadata, expansion happens when
//! the operator dispatches the command, under the existing user-turn
//! path.

use std::path::Path;

use commands::CommandIndex;
use frontend::view::{HelpEntry, PaletteCommand};

/// T12 trust marker for a contributed row. See module docs.
const CONTRIB_TRUST_LABEL: &str = "project";

/// Owner label rendered on every contributed row. One explicit
/// directory is the v0 scope, so the owner is the directory's base
/// name; multi-scope discovery is the T12 follow-up, not this slice.
fn owner_label(scope_dir: &Path) -> String {
    scope_dir
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("contrib")
        .to_string()
}

/// One contributed command's metadata, projected into the CLI surface.
#[derive(Debug, Clone)]
pub struct ContribRow {
    pub qualified: String,
    pub description: String,
}

/// The set of contributed commands visible to one session, built once
/// at session open from explicit operator-named directories.
#[derive(Debug, Default)]
pub struct ContribIndex {
    rows: Vec<ContribRow>,
    /// `owner/command → body` for the resolution path. Bodies are
    /// kept verbatim so the call site can re-expand `{args}` on
    /// dispatch without re-reading the asset file.
    bodies: std::collections::BTreeMap<String, String>,
}

impl ContribIndex {
    /// Discover one explicit directory. Missing directories are
    /// silently empty: discovery is a startup enhancement, not a
    /// precondition, and the asset crate's `discover` is fatal on a
    /// missing directory only when it is the operator's call to
    /// `wisp commands scan`, not when the CLI session is open.
    pub fn from_directory(scope: &Path) -> Self {
        let owner = owner_label(scope);
        let report = match CommandIndex::discover(&[scope]) {
            Ok(report) => report,
            Err(_) => return Self::default(),
        };
        let mut rows = Vec::with_capacity(report.index.len());
        let mut bodies = std::collections::BTreeMap::new();
        for name in report.index.names() {
            // `names` returns owner-local names; the asset is the
            // sole value-bearing source for body and description.
            let Some(asset) = report.index.get(name) else {
                continue;
            };
            let qualified = format!("{owner}/{name}");
            let description = if asset.description.is_empty() {
                "(contributed; no description)".to_string()
            } else {
                asset.description.clone()
            };
            rows.push(ContribRow {
                qualified: qualified.clone(),
                description,
            });
            bodies.insert(qualified, asset.body.clone());
        }
        rows.sort_by(|left, right| left.qualified.cmp(&right.qualified));
        Self { rows, bodies }
    }

    /// Resolve a qualified `/owner/command` token to its body.
    /// The body is returned verbatim — `{args}` substitution lives
    /// at the call site, where the slash line's tail is in hand, so
    /// the substitution is single-pass and never re-expanded
    /// (the `commands` contract).
    pub fn resolve(&self, qualified: &str) -> Option<&str> {
        self.bodies.get(qualified).map(String::as_str)
    }

    /// Project rows as palette commands. One row per asset, owner
    /// prefix in `name`, owner label in `category` so help/palette
    /// surface them under a single named grouping.
    pub fn palette_commands(&self) -> Vec<PaletteCommand> {
        self.rows
            .iter()
            .map(|row| {
                PaletteCommand::new(
                    row.qualified.as_str(),
                    "<args>",
                    row.description.as_str(),
                    "contrib",
                    "session",
                    CONTRIB_TRUST_LABEL,
                    false,
                )
            })
            .collect()
    }

    /// Project rows as help entries for the `/help` overlay and the
    /// headless transcript. The shape mirrors what the registry's
    /// `help_entries` produces, so the overlay and the plain-text
    /// `/help` cannot describe the same row two ways — which is the
    /// drift `HelpEntry::markers` exists to prevent on the registry
    /// side, and which the bridge inherits by reusing the same
    /// marker string.
    pub fn help_entries(&self) -> Vec<HelpEntry> {
        self.rows
            .iter()
            .map(|row| HelpEntry {
                category: "contrib".to_string(),
                name: row.qualified.clone(),
                argument: "<args>".to_string(),
                summary: row.description.clone(),
                surface: "session".to_string(),
                trust: CONTRIB_TRUST_LABEL.to_string(),
                destructive: false,
            })
            .collect()
    }

    /// Render rows as plain text in the same shape the registry's
    /// `help_for` uses, so the headless `/help` transcript line and
    /// the overlay agree on every row. One section, not per-row
    /// headings, because the registry's plain-text `/help` is
    /// already category-grouped and `contrib` is its own category.
    pub fn help_text(&self) -> String {
        if self.rows.is_empty() {
            return String::new();
        }
        let mut out = String::from("contrib commands:\n");
        for entry in self.help_entries() {
            out.push_str(&format!(
                "  /{} {} — {} [{}]\n",
                entry.name,
                entry.argument,
                entry.summary,
                entry.markers()
            ));
        }
        out
    }
}
