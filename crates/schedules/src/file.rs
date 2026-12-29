//! Schedule files: frontmatter declaration plus discovery under
//! `.wisp-chat/schedules/` (`docs/design/schedules-v0.md`).
//!
//! The frontmatter grammar follows the repo's own `---` convention
//! (skills, commands, agents): `key: value` lines between two `---`
//! markers that each occupy a complete line, duplicate fields refused,
//! block scalars allowed for a field that takes a list. The schedule
//! fields are scalar, so an indented continuation is refused here.

use crate::cron::Cron;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The directory every project's schedules live in.
pub const SCHEDULES_DIR: &str = ".wisp-chat/schedules";

/// One declared schedule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Schedule {
    pub name: String,
    pub cron: Cron,
    /// The expression exactly as the file wrote it, for display.
    pub expression: String,
    pub description: String,
    pub enabled: bool,
    /// The message every fire sends.
    pub body: String,
    /// The file it was declared in.
    pub path: PathBuf,
}

/// Why a schedule set refused to load.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscoverError {
    Invalid {
        path: PathBuf,
        reason: String,
    },
    Duplicate {
        first: PathBuf,
        second: PathBuf,
        name: String,
    },
}

impl std::fmt::Display for DiscoverError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid { path, reason } => {
                write!(f, "{}: {reason}", path.display())
            }
            Self::Duplicate {
                first,
                second,
                name,
            } => {
                write!(
                    f,
                    "schedule {name:?} declared twice: {} and {}",
                    first.display(),
                    second.display()
                )
            }
        }
    }
}

/// The project's schedule set, in discovery order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduleSet {
    pub schedules: Vec<Schedule>,
}

/// What a single discovery pass found: the valid schedules and the
/// files that refused, in sorted path order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Discovery {
    pub schedules: Vec<Schedule>,
    pub invalid: Vec<DiscoverError>,
}

impl ScheduleSet {
    /// Discovers and validates every schedule under a project root,
    /// refusing on the first invalid file.
    pub fn discover(root: &Path) -> Result<Self, DiscoverError> {
        let discovery = discover_all(root);
        if let Some(error) = discovery.invalid.into_iter().next() {
            return Err(error);
        }
        Ok(Self {
            schedules: discovery.schedules,
        })
    }

    pub fn by_name(&self, name: &str) -> Option<&Schedule> {
        self.schedules.iter().find(|schedule| schedule.name == name)
    }
}

/// Discovers every schedule under a project root, collecting the files
/// that refused instead of stopping at the first one.
pub fn discover_all(root: &Path) -> Discovery {
    discover_dir(&root.join(SCHEDULES_DIR))
}

/// Discovers every schedule file directly under `dir`, collecting the
/// files that refused instead of stopping at the first one. Missing
/// directories are empty.
pub fn discover_dir(dir: &Path) -> Discovery {
    let mut schedules = Vec::new();
    let mut invalid = Vec::new();
    let mut seen: BTreeMap<String, PathBuf> = BTreeMap::new();
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(_) => return Discovery { schedules, invalid },
    };
    let mut files: Vec<PathBuf> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !path.is_file() {
            continue;
        }
        if name.starts_with('.') {
            continue;
        }
        if !name.ends_with(".md") {
            continue;
        }
        files.push(path);
    }
    files.sort();
    for path in files {
        match read_schedule(&path) {
            Ok(schedule) => {
                let name = schedule.name.clone();
                if let Some(first) = seen.get(&name) {
                    invalid.push(DiscoverError::Duplicate {
                        first: first.clone(),
                        second: path.clone(),
                        name,
                    });
                    continue;
                }
                seen.insert(name, path);
                schedules.push(schedule);
            }
            Err(error) => invalid.push(error),
        }
    }
    Discovery { schedules, invalid }
}

/// Reads and validates one schedule file.
pub fn read_schedule(path: &Path) -> Result<Schedule, DiscoverError> {
    let text = std::fs::read_to_string(path).map_err(|error| DiscoverError::Invalid {
        path: path.to_path_buf(),
        reason: format!("unreadable: {error}"),
    })?;
    parse_schedule(path, &text)
}

pub fn parse_schedule(path: &Path, text: &str) -> Result<Schedule, DiscoverError> {
    let normalized = text.replace("\r\n", "\n");
    let fail = |reason: String| DiscoverError::Invalid {
        path: path.to_path_buf(),
        reason,
    };
    if !normalized.starts_with("---\n") {
        return Err(fail("document must start with `---`".to_string()));
    }
    let rest = &normalized[4..];
    let Some(relative_end) = rest.find("\n---") else {
        return Err(fail("missing closing `---`".to_string()));
    };
    let marker = 4 + relative_end;
    let frontmatter = &normalized[4..marker];
    let after_marker = marker + 4;
    if normalized
        .as_bytes()
        .get(after_marker)
        .is_some_and(|byte| *byte != b'\n')
    {
        return Err(fail(
            "closing `---` must occupy a complete line".to_string(),
        ));
    }
    let body_start = if normalized.as_bytes().get(after_marker) == Some(&b'\n') {
        after_marker + 1
    } else {
        after_marker
    };
    let body = normalized[body_start..].trim().to_string();
    let fields = parse_fields(path, frontmatter)?;
    let name = fields
        .get("name")
        .cloned()
        .ok_or_else(|| fail("missing frontmatter field `name`".to_string()))?;
    if name.is_empty() || name.len() > 64 {
        return Err(fail("name must be 1..=64 bytes".to_string()));
    }
    if !name
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
    {
        return Err(fail(format!(
            "name {name:?} has a character outside [A-Za-z0-9._-]"
        )));
    }
    let cron_text = fields
        .get("cron")
        .cloned()
        .ok_or_else(|| fail("missing frontmatter field `cron`".to_string()))?;
    let cron = crate::cron::Cron::parse(&cron_text)
        .map_err(|error| fail(format!("invalid cron: {error}")))?;
    let description = fields.get("description").cloned().unwrap_or_default();
    if description.len() > 200 {
        return Err(fail("description must be at most 200 bytes".to_string()));
    }
    let enabled = match fields
        .get("enabled")
        .cloned()
        .unwrap_or_else(|| "true".to_string())
        .as_str()
    {
        "true" => true,
        "false" => false,
        other => {
            return Err(fail(format!(
                "enabled must be true or false, got {other:?}"
            )))
        }
    };
    let allowed = ["name", "cron", "description", "enabled"];
    for key in fields.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(fail(format!("unknown frontmatter field {key:?}")));
        }
    }
    if body.is_empty() {
        return Err(fail("schedule body must not be empty".to_string()));
    }
    if body.len() > 8192 {
        return Err(fail("schedule body must be at most 8192 bytes".to_string()));
    }
    Ok(Schedule {
        name,
        cron,
        expression: cron_text,
        description,
        enabled,
        body,
        path: path.to_path_buf(),
    })
}

fn parse_fields(
    path: &Path,
    frontmatter: &str,
) -> Result<std::collections::BTreeMap<String, String>, DiscoverError> {
    let fail = |reason: String| DiscoverError::Invalid {
        path: path.to_path_buf(),
        reason,
    };
    let mut fields = std::collections::BTreeMap::new();
    for line in frontmatter.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            return Err(fail(format!("expected `key: value`, got {trimmed:?}")));
        };
        let key = key.trim().to_string();
        if key.is_empty()
            || !key.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-' || byte == b'_'
            })
        {
            return Err(fail(format!("invalid field name {key:?}")));
        }
        if fields.contains_key(&key) {
            return Err(fail(format!("duplicate frontmatter field {key:?}")));
        }
        fields.insert(key, unquote(value.trim()).map_err(&fail)?);
    }
    Ok(fields)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<Schedule, DiscoverError> {
        parse_schedule(std::path::Path::new("fixture.md"), text)
    }

    fn valid(cron: &str, body: &str) -> String {
        format!("---\nname: nightly\ncron: \"{cron}\"\ndescription: Nightly\n---\n{body}\n")
    }

    #[test]
    fn a_schedule_parses_its_frontmatter_and_body() {
        let text = valid("0 2 * * *", "Draft the release notes.");
        let schedule = parse(&text).expect("schedule parses");
        assert_eq!(schedule.name, "nightly");
        assert_eq!(schedule.expression, "0 2 * * *");
        assert_eq!(schedule.description, "Nightly");
        assert!(schedule.enabled);
        assert_eq!(schedule.body, "Draft the release notes.");
    }

    #[test]
    fn enabled_false_is_read_and_unknown_fields_refuse() {
        let text = "---\nname: off\ncron: \"* * * * *\"\nenabled: false\n---\nBody.\n";
        assert!(!parse(text).expect("parses").enabled);
        let unknown = "---\nname: typo\ncron: \"* * * * *\"\nschdeule: yes\n---\nBody.\n";
        let error = parse(unknown).expect_err("unknown field refuses");
        assert!(
            error.to_string().contains("unknown frontmatter field"),
            "{error}"
        );
    }

    #[test]
    fn missing_required_fields_refuse() {
        let no_cron = "---\nname: nocron\n---\nBody.\n";
        assert!(parse(no_cron)
            .expect_err("missing cron refuses")
            .to_string()
            .contains("cron"));
        let no_name = "---\ncron: \"* * * * *\"\n---\nBody.\n";
        assert!(parse(no_name)
            .expect_err("missing name refuses")
            .to_string()
            .contains("name"));
        let no_body = "---\nname: empty\ncron: \"* * * * *\"\n---\n";
        assert!(parse(no_body)
            .expect_err("empty body refuses")
            .to_string()
            .contains("body"));
    }

    #[test]
    fn an_invalid_cron_names_the_field() {
        let error = parse(&valid("0 24 * * *", "Body.")).expect_err("out-of-range hour refuses");
        let message = error.to_string();
        assert!(message.contains("hour"), "{message}");
    }

    #[test]
    fn discovery_finds_md_files_only_and_reports_invalid_ones() {
        let root =
            std::env::temp_dir().join(format!("wisp-schedules-discover-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join(SCHEDULES_DIR);
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::write(dir.join("one.md"), valid("* * * * *", "One.")).expect("write");
        std::fs::write(dir.join("notes.txt"), "ignored").expect("write");
        std::fs::write(dir.join(".hidden.md"), valid("* * * * *", "Hidden.")).expect("write");
        let discovery = discover_all(&root);
        assert_eq!(discovery.schedules.len(), 1);
        assert!(discovery.invalid.is_empty());
        std::fs::write(
            dir.join("bad.md"),
            "---\nname: bad\ncron: \"not cron\"\n---\nBody.\n",
        )
        .expect("write");
        let discovery = discover_all(&root);
        assert_eq!(discovery.schedules.len(), 1);
        assert_eq!(discovery.invalid.len(), 1);
        assert!(
            ScheduleSet::discover(&root).is_err(),
            "discover refuses any invalid file"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn duplicate_names_are_refused() {
        let root =
            std::env::temp_dir().join(format!("wisp-schedules-duplicate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join(SCHEDULES_DIR);
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::write(dir.join("a.md"), valid("* * * * *", "A.")).expect("write");
        std::fs::write(dir.join("b.md"), valid("* * * * *", "B.")).expect("write");
        let error = ScheduleSet::discover(&root).expect_err("duplicate name refuses");
        assert!(error.to_string().contains("declared twice"), "{error}");
        let _ = std::fs::remove_dir_all(&root);
    }
}

fn unquote(value: &str) -> Result<String, String> {
    if value.len() < 2 {
        if value.starts_with('"') || value.starts_with('\'') {
            return Err("unterminated quoted value".to_string());
        }
        return Ok(value.to_string());
    }
    if let Some(inner) = value.strip_prefix('"') {
        if let Some(inner) = inner.strip_suffix('"') {
            return Ok(inner.replace("\\\"", "\"").replace("\\\\", "\\"));
        }
        return Err("unterminated quoted value".to_string());
    }
    if let Some(inner) = value.strip_prefix('\'') {
        if let Some(inner) = inner.strip_suffix('\'') {
            return Ok(inner.replace("''", "'"));
        }
        return Err("unterminated quoted value".to_string());
    }
    Ok(value.to_string())
}
