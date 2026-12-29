//! Declarative hook files under `.wisp-chat/hooks/*.md`
//! (`docs/design/hooks-v1.md`).
//!
//! A declaration is a frontmatter asset: it binds an existing plugin hook
//! subscription (`name`, `class`) to an [`EventMap`] and an optional
//! [`ChannelScope`]. The body is operator notes and is never executed.
//! Discovery and validation are pure reads; nothing here loads a plugin,
//! spawns a process, or writes to disk.

use pluginapi::registry::HookClass;

use crate::fact::{ChannelScope, EventMap};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The directory every project's hook declarations live in.
pub const HOOKS_DIR: &str = ".wisp-chat/hooks";
/// Largest hook name accepted, in bytes.
pub const MAX_NAME_BYTES: usize = 64;
/// Largest one-line description accepted, in bytes.
pub const MAX_DESCRIPTION_BYTES: usize = 200;
/// Largest notes body accepted, in bytes (never executed).
pub const MAX_BODY_BYTES: usize = 8192;
/// Largest complete hook file accepted, in bytes.
pub const MAX_HOOK_FILE_BYTES: u64 = 64 * 1024;

/// The lower-case word for one hook class (config and listing spelling).
pub fn class_word(class: HookClass) -> &'static str {
    match class {
        HookClass::Permission => "permission",
        HookClass::Advisory => "advisory",
        HookClass::Observer => "observer",
    }
}

/// One parsed hook declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookDeclaration {
    pub name: String,
    pub class: HookClass,
    pub events: EventMap,
    pub channel: ChannelScope,
    pub description: String,
    pub enabled: bool,
    pub body: String,
    pub path: PathBuf,
}

impl HookDeclaration {
    /// The lower-case class word (`advisory` or `observer` for a parsed
    /// declaration).
    pub fn class_word(&self) -> &'static str {
        class_word(self.class)
    }
}

/// Why a hook file or hook set refused to load.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeclError {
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

impl std::fmt::Display for DeclError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid { path, reason } => write!(f, "{}: {reason}", path.display()),
            Self::Duplicate {
                first,
                second,
                name,
            } => write!(
                f,
                "hook {name:?} declared twice: {} and {}",
                first.display(),
                second.display()
            ),
        }
    }
}

impl std::error::Error for DeclError {}

/// The project's declared hook set, in discovery order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookSet {
    pub hooks: Vec<HookDeclaration>,
}

impl HookSet {
    /// Discovers and validates every declaration under a project root,
    /// refusing on the first invalid file.
    pub fn discover(root: &Path) -> Result<Self, DeclError> {
        let discovery = discover_all(root);
        if let Some(error) = discovery.invalid.into_iter().next() {
            return Err(error);
        }
        Ok(Self {
            hooks: discovery.hooks,
        })
    }

    pub fn by_name(&self, name: &str) -> Option<&HookDeclaration> {
        self.hooks.iter().find(|hook| hook.name == name)
    }

    /// The enabled declarations, in discovery order (the chain order).
    pub fn enabled(&self) -> Vec<&HookDeclaration> {
        self.hooks.iter().filter(|hook| hook.enabled).collect()
    }
}

/// What a single discovery pass found: the valid declarations and the
/// files that refused, in sorted path order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookDiscovery {
    pub hooks: Vec<HookDeclaration>,
    pub invalid: Vec<DeclError>,
}

/// Discovers every declaration under a project root, collecting the files
/// that refused instead of stopping at the first one.
pub fn discover_all(root: &Path) -> HookDiscovery {
    discover_dir(&root.join(HOOKS_DIR))
}

/// Discovers every declaration file directly under `dir`, collecting the
/// files that refused instead of stopping at the first one. Missing
/// directories are empty.
pub fn discover_dir(dir: &Path) -> HookDiscovery {
    let mut hooks = Vec::new();
    let mut invalid = Vec::new();
    let mut seen: BTreeMap<String, PathBuf> = BTreeMap::new();
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(_) => return HookDiscovery { hooks, invalid },
    };
    let mut files: Vec<PathBuf> = Vec::new();
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_file() {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') || !name.ends_with(".md") {
            continue;
        }
        files.push(entry.path());
    }
    files.sort();
    for path in files {
        match read_declaration(&path) {
            Ok(hook) => {
                let name = hook.name.clone();
                if let Some(first) = seen.get(&name) {
                    invalid.push(DeclError::Duplicate {
                        first: first.clone(),
                        second: path.clone(),
                        name,
                    });
                    continue;
                }
                seen.insert(name, path);
                hooks.push(hook);
            }
            Err(error) => invalid.push(error),
        }
    }
    HookDiscovery { hooks, invalid }
}

/// Reads and validates one hook declaration file.
pub fn read_declaration(path: &Path) -> Result<HookDeclaration, DeclError> {
    let fail = |reason: String| DeclError::Invalid {
        path: path.to_path_buf(),
        reason,
    };
    let metadata = std::fs::metadata(path).map_err(|error| fail(format!("unreadable: {error}")))?;
    if metadata.len() > MAX_HOOK_FILE_BYTES {
        return Err(fail(format!(
            "file is over the {MAX_HOOK_FILE_BYTES}-byte cap"
        )));
    }
    let text =
        std::fs::read_to_string(path).map_err(|error| fail(format!("unreadable: {error}")))?;
    parse_declaration(path, &text)
}

/// Parses one hook declaration from its file text.
pub fn parse_declaration(path: &Path, text: &str) -> Result<HookDeclaration, DeclError> {
    let normalized = text.replace("\r\n", "\n");
    let fail = |reason: String| DeclError::Invalid {
        path: path.to_path_buf(),
        reason,
    };
    if !normalized.starts_with("---\n") {
        return Err(fail("document must start with `---`".to_string()));
    }
    let rest = &normalized[4..];
    let mut offset = 0usize;
    let mut closing: Option<(usize, usize)> = None;
    for line in rest.split_inclusive('\n') {
        let content = line.strip_suffix('\n').unwrap_or(line);
        offset += line.len();
        if content == "---" {
            closing = Some((offset - line.len(), offset));
            break;
        }
    }
    let Some((frontmatter_end, body_start)) = closing else {
        return Err(fail("missing closing `---`".to_string()));
    };
    let frontmatter = &rest[..frontmatter_end];
    let body = rest[body_start..].trim().to_string();
    if body.len() > MAX_BODY_BYTES {
        return Err(fail(format!("body must be at most {MAX_BODY_BYTES} bytes")));
    }
    let fields = parse_fields(path, frontmatter)?;
    let allowed = [
        "name",
        "class",
        "events",
        "channel",
        "description",
        "enabled",
    ];
    for key in fields.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(fail(format!("unknown frontmatter field {key:?}")));
        }
    }
    let name = fields
        .get("name")
        .cloned()
        .ok_or_else(|| fail("missing frontmatter field `name`".to_string()))?;
    if name.is_empty() || name.len() > MAX_NAME_BYTES {
        return Err(fail(format!("name must be 1..={MAX_NAME_BYTES} bytes")));
    }
    if !name
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
    {
        return Err(fail(format!(
            "name {name:?} has a character outside [A-Za-z0-9._-]"
        )));
    }
    let class_text = fields
        .get("class")
        .cloned()
        .ok_or_else(|| fail("missing frontmatter field `class`".to_string()))?;
    let class = match class_text.as_str() {
        "advisory" => HookClass::Advisory,
        "observer" => HookClass::Observer,
        "permission" => {
            return Err(fail(
                "class permission is an admission gate; subscribe it in user config \
                 `hooks.<name> = permission`; event-map files accept advisory or observer only"
                    .to_string(),
            ))
        }
        other => {
            return Err(fail(format!(
                "class must be advisory or observer, got {other:?}"
            )))
        }
    };
    let events_text = fields
        .get("events")
        .cloned()
        .ok_or_else(|| fail("missing frontmatter field `events`".to_string()))?;
    let events =
        EventMap::parse(&events_text).map_err(|error| fail(format!("invalid events: {error}")))?;
    let channel = match fields.get("channel") {
        Some(text) => {
            ChannelScope::parse(text).map_err(|error| fail(format!("invalid channel: {error}")))?
        }
        None => ChannelScope::Any,
    };
    let description = fields.get("description").cloned().unwrap_or_default();
    if description.len() > MAX_DESCRIPTION_BYTES {
        return Err(fail(format!(
            "description must be at most {MAX_DESCRIPTION_BYTES} bytes"
        )));
    }
    if description.chars().any(char::is_control) {
        return Err(fail("description must be one line".to_string()));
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
    Ok(HookDeclaration {
        name,
        class,
        events,
        channel,
        description,
        enabled,
        body,
        path: path.to_path_buf(),
    })
}

fn parse_fields(
    path: &Path,
    frontmatter: &str,
) -> Result<std::collections::BTreeMap<String, String>, DeclError> {
    let fail = |reason: String| DeclError::Invalid {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fact::FactName;

    fn parse(text: &str) -> Result<HookDeclaration, DeclError> {
        parse_declaration(Path::new("audit.md"), text)
    }

    fn valid(events: &str, extra: &str) -> String {
        format!("---\nname: audit\nclass: advisory\nevents: {events}\n{extra}---\nNotes.\n")
    }

    #[test]
    fn a_hook_declaration_parses_class_events_channel_and_body() {
        let text = "---\nname: audit\nclass: advisory\nevents: session_started, turn_completed\ndescription: Audit trail\nchannel: slack:thread\nenabled: false\n---\n\nOperator notes.\n";
        let hook = parse(text).expect("declaration parses");
        assert_eq!(hook.name, "audit");
        assert_eq!(hook.class, HookClass::Advisory);
        assert_eq!(hook.class_word(), "advisory");
        assert!(hook.events.matches(FactName::SessionStarted));
        assert!(hook.events.matches(FactName::TurnCompleted));
        assert!(!hook.events.matches(FactName::ToolCompleted));
        assert_eq!(hook.channel.describe(), "slack:thread");
        assert_eq!(hook.description, "Audit trail");
        assert!(!hook.enabled);
        assert_eq!(hook.body, "Operator notes.");
        assert_eq!(hook.path, PathBuf::from("audit.md"));

        let wildcard = parse(&valid("\"*\"", "channel: discord\n")).expect("wildcard parses");
        assert!(wildcard.events.is_wildcard());
        assert_eq!(wildcard.channel.describe(), "discord");
        assert!(wildcard.enabled);
        assert_eq!(wildcard.body, "Notes.");
    }

    #[test]
    fn refusals_name_the_offending_field_or_value() {
        let missing_name = "---\nclass: advisory\nevents: \"*\"\n---\n";
        assert!(parse(missing_name)
            .expect_err("missing name refuses")
            .to_string()
            .contains("name"));
        let missing_class = "---\nname: audit\nevents: \"*\"\n---\n";
        assert!(parse(missing_class)
            .expect_err("missing class refuses")
            .to_string()
            .contains("class"));
        let missing_events = "---\nname: audit\nclass: advisory\n---\n";
        assert!(parse(missing_events)
            .expect_err("missing events refuses")
            .to_string()
            .contains("events"));
        let unknown = valid("*", "schdeule: yes\n");
        assert!(parse(&unknown)
            .expect_err("unknown field refuses")
            .to_string()
            .contains("unknown frontmatter field"));
        let duplicate = "---\nname: audit\nname: audit\nclass: advisory\nevents: \"*\"\n---\n";
        assert!(parse(duplicate)
            .expect_err("duplicate field refuses")
            .to_string()
            .contains("duplicate frontmatter field"));
        let bad_class = "---\nname: audit\nclass: permit\nevents: \"*\"\n---\n";
        assert!(parse(bad_class)
            .expect_err("bad class refuses")
            .to_string()
            .contains("advisory or observer"));
        let permission = "---\nname: audit\nclass: permission\nevents: \"*\"\n---\n";
        let error = parse(permission).expect_err("permission class refuses");
        let message = error.to_string();
        assert!(message.contains("permission"), "{message}");
        assert!(message.contains("hooks.<name> = permission"), "{message}");
        let bad_event = valid("session_started, turn_*", "");
        let error = parse(&bad_event).expect_err("glob event refuses");
        assert!(error.to_string().contains("unknown event"), "{error}");
        let bad_channel = valid("*", "channel: slack:room\n");
        assert!(parse(&bad_channel)
            .expect_err("bad channel scope refuses")
            .to_string()
            .contains("dm, channel, or thread"));
        let bad_enabled = valid("*", "enabled: maybe\n");
        assert!(parse(&bad_enabled)
            .expect_err("bad enabled refuses")
            .to_string()
            .contains("true or false"));
        let long_description = valid(
            "*",
            &format!("description: {}\n", "d".repeat(MAX_DESCRIPTION_BYTES + 1)),
        );
        assert!(parse(&long_description)
            .expect_err("long description refuses")
            .to_string()
            .contains("description"));
        let empty = "---\nname: audit\nclass: advisory\nevents: \"\"\n---\n";
        assert!(parse(empty)
            .expect_err("empty events refuses")
            .to_string()
            .contains("events"));
    }

    #[test]
    fn discovery_finds_md_files_only_and_reports_invalid_ones() {
        let root = std::env::temp_dir().join(format!("wisp-hooks-discover-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join(HOOKS_DIR);
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::write(
            dir.join("audit.md"),
            "---\nname: audit\nclass: advisory\nevents: \"*\"\n---\nNotes.\n",
        )
        .expect("write");
        std::fs::write(dir.join("notes.txt"), "ignored").expect("write");
        std::fs::write(
            dir.join(".hidden.md"),
            "---\nname: hidden\nclass: advisory\nevents: \"*\"\n---\n",
        )
        .expect("write");
        std::fs::create_dir_all(dir.join("nested.md")).expect("dir");
        let discovery = discover_all(&root);
        assert_eq!(discovery.hooks.len(), 1);
        assert_eq!(discovery.hooks[0].name, "audit");
        assert!(discovery.invalid.is_empty());

        std::fs::write(
            dir.join("bad.md"),
            "---\nname: bad\nclass: permission\nevents: \"*\"\n---\n",
        )
        .expect("write");
        let discovery = discover_all(&root);
        assert_eq!(discovery.hooks.len(), 1);
        assert_eq!(discovery.invalid.len(), 1);
        assert!(
            HookSet::discover(&root).is_err(),
            "discover refuses any invalid file"
        );
        let set = HookSet::discover(&root);
        assert!(set.is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn duplicate_names_are_refused_and_missing_dirs_are_empty() {
        let empty = std::env::temp_dir().join(format!("wisp-hooks-empty-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&empty);
        assert!(discover_all(&empty).hooks.is_empty());
        assert!(discover_all(&empty).invalid.is_empty());
        assert!(
            !empty.join(".wisp-chat").exists(),
            "discovery creates nothing"
        );

        let root =
            std::env::temp_dir().join(format!("wisp-hooks-duplicate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join(HOOKS_DIR);
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::write(
            dir.join("a.md"),
            "---\nname: audit\nclass: advisory\nevents: \"*\"\n---\n",
        )
        .expect("write");
        std::fs::write(
            dir.join("b.md"),
            "---\nname: audit\nclass: observer\nevents: \"*\"\n---\n",
        )
        .expect("write");
        let discovery = discover_all(&root);
        assert_eq!(
            discovery.hooks.len(),
            1,
            "first declaration wins the map entry"
        );
        assert_eq!(discovery.invalid.len(), 1);
        assert!(matches!(discovery.invalid[0], DeclError::Duplicate { .. }));
        let error = HookSet::discover(&root).expect_err("duplicate name refuses");
        let message = error.to_string();
        assert!(message.contains("declared twice"), "{message}");
        assert!(
            message.contains("a.md") && message.contains("b.md"),
            "{message}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
