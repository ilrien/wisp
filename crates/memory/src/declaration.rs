//! Declarative memory slots under `.wisp-chat/memory/*.md`
//! (`docs/design/memory-v0.md`).
//!
//! A declaration is a frontmatter asset: it names a slot, selects a
//! provider, resolves a scope, and sets the namespace and supersede mode.
//! The body is operator notes and is never executed. Discovery and
//! validation are pure reads; nothing here constructs a provider, writes
//! to disk, or starts a session.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The project directory that holds slot declarations (and, by default,
/// the memory stores).
pub const MEMORY_DIR: &str = ".wisp-chat/memory";
/// Largest slot name accepted, in bytes.
pub const MAX_NAME_BYTES: usize = 32;
/// Largest provider id accepted, in bytes.
pub const MAX_PROVIDER_BYTES: usize = 32;
/// Largest namespace accepted, in bytes.
pub const MAX_NAMESPACE_BYTES: usize = 64;
/// Largest fixed scope token accepted, in bytes.
pub const MAX_SCOPE_BYTES: usize = 128;
/// Largest one-line description accepted, in bytes.
pub const MAX_DESCRIPTION_BYTES: usize = 200;
/// Largest notes body accepted, in bytes (never executed).
pub const MAX_BODY_BYTES: usize = 8192;
/// Largest complete slot file accepted, in bytes.
pub const MAX_SLOT_FILE_BYTES: u64 = 64 * 1024;

/// Whether a slot name is valid: `[a-z][a-z0-9_-]*`, at most 32 bytes,
/// with no double underscore (the provider-tool namespace separator).
pub fn valid_slot_name(name: &str) -> bool {
    if name.is_empty() || name.len() > MAX_NAME_BYTES || name.contains("__") {
        return false;
    }
    let mut bytes = name.bytes();
    match bytes.next() {
        Some(first) if first.is_ascii_lowercase() => {}
        _ => return false,
    }
    bytes.all(|byte| {
        byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-')
    })
}

/// Whether a provider id is valid: `[a-z0-9][a-z0-9._-]*`, 1..=32 bytes.
pub fn valid_provider_id(id: &str) -> bool {
    if id.is_empty() || id.len() > MAX_PROVIDER_BYTES {
        return false;
    }
    let mut bytes = id.bytes();
    match bytes.next() {
        Some(first) if first.is_ascii_lowercase() || first.is_ascii_digit() => {}
        _ => return false,
    }
    bytes.all(|byte| {
        byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'_' | b'-')
    })
}

/// Whether a namespace is valid: `[a-z0-9][a-z0-9._-]*`, 1..=64 bytes.
pub fn valid_namespace(namespace: &str) -> bool {
    if namespace.is_empty() || namespace.len() > MAX_NAMESPACE_BYTES {
        return false;
    }
    let mut bytes = namespace.bytes();
    match bytes.next() {
        Some(first) if first.is_ascii_lowercase() || first.is_ascii_digit() => {}
        _ => return false,
    }
    bytes.all(|byte| {
        byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'_' | b'-')
    })
}

fn valid_fixed_scope(scope: &str) -> bool {
    !scope.is_empty()
        && scope.len() <= MAX_SCOPE_BYTES
        && scope
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b':' | b'_' | b'-'))
}

/// How a slot's scope resolves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopeSpec {
    /// The single operator's project scope (default).
    Project,
    /// `scope: none` / `null`: the slot is off and never falls back.
    Off,
    /// An operator-written fixed scope token, opaque to providers.
    Fixed(String),
}

impl ScopeSpec {
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();
        match text {
            "project" => Ok(Self::Project),
            "none" | "null" => Ok(Self::Off),
            other if valid_fixed_scope(other) => Ok(Self::Fixed(other.to_string())),
            other => Err(format!(
                "scope must be project, none, null, or an opaque token of [A-Za-z0-9._:-] (1..={MAX_SCOPE_BYTES} bytes), got {other:?}"
            )),
        }
    }

    pub fn word(&self) -> String {
        match self {
            Self::Project => "project".to_string(),
            Self::Off => "none".to_string(),
            Self::Fixed(value) => value.clone(),
        }
    }
}

/// What a keyed recall does to an earlier recalled copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Supersede {
    /// Identical content stays; changed content replaces the earlier copy.
    Hide,
    /// Changed content appends a new copy and keeps earlier versions.
    Append,
}

impl Supersede {
    pub fn parse(text: &str) -> Result<Self, String> {
        match text.trim() {
            "hide" => Ok(Self::Hide),
            "append" => Ok(Self::Append),
            other => Err(format!("supersede must be hide or append, got {other:?}")),
        }
    }

    pub fn word(self) -> &'static str {
        match self {
            Self::Hide => "hide",
            Self::Append => "append",
        }
    }
}

/// One parsed slot declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotDeclaration {
    pub name: String,
    pub provider: String,
    pub scope: ScopeSpec,
    pub description: String,
    pub namespace: Option<String>,
    pub supersede: Supersede,
    pub body: String,
    pub path: PathBuf,
}

impl SlotDeclaration {
    /// The namespace this slot partitions by: its declared namespace or
    /// its slot name by default.
    pub fn effective_namespace(&self) -> &str {
        self.namespace.as_deref().unwrap_or(&self.name)
    }
}

/// Why a slot file or slot set refused to load.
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
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid { path, reason } => write!(formatter, "{}: {reason}", path.display()),
            Self::Duplicate {
                first,
                second,
                name,
            } => write!(
                formatter,
                "memory slot {name:?} declared twice: {} and {}",
                first.display(),
                second.display()
            ),
        }
    }
}

impl std::error::Error for DeclError {}

/// The project's declared slot set, in sorted discovery order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotSet {
    pub slots: Vec<SlotDeclaration>,
}

impl SlotSet {
    /// Discovers and validates every declaration under a project root,
    /// refusing on the first invalid file.
    pub fn discover(root: &Path) -> Result<Self, DeclError> {
        let discovery = discover_all(root);
        if let Some(error) = discovery.invalid.into_iter().next() {
            return Err(error);
        }
        Ok(Self {
            slots: discovery.slots,
        })
    }

    pub fn by_name(&self, name: &str) -> Option<&SlotDeclaration> {
        self.slots.iter().find(|slot| slot.name == name)
    }

    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }
}

/// What one discovery pass found: valid declarations and refused files,
/// in sorted path order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotDiscovery {
    pub slots: Vec<SlotDeclaration>,
    pub invalid: Vec<DeclError>,
}

/// Discovers every declaration under a project root, collecting refused
/// files instead of stopping at the first one.
pub fn discover_all(root: &Path) -> SlotDiscovery {
    let dir = root.join(MEMORY_DIR);
    let mut slots = Vec::new();
    let mut invalid = Vec::new();
    let mut seen: BTreeMap<String, PathBuf> = BTreeMap::new();
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(_) => {
            return SlotDiscovery { slots, invalid };
        }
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
            Ok(slot) => {
                let name = slot.name.clone();
                if let Some(first) = seen.get(&name) {
                    invalid.push(DeclError::Duplicate {
                        first: first.clone(),
                        second: path.clone(),
                        name,
                    });
                    continue;
                }
                seen.insert(name, path);
                slots.push(slot);
            }
            Err(error) => invalid.push(error),
        }
    }
    SlotDiscovery { slots, invalid }
}

/// Reads and validates one slot declaration file.
pub fn read_declaration(path: &Path) -> Result<SlotDeclaration, DeclError> {
    let fail = |reason: String| DeclError::Invalid {
        path: path.to_path_buf(),
        reason,
    };
    let metadata = std::fs::metadata(path).map_err(|error| fail(format!("unreadable: {error}")))?;
    if metadata.len() > MAX_SLOT_FILE_BYTES {
        return Err(fail(format!(
            "file is over the {MAX_SLOT_FILE_BYTES}-byte cap"
        )));
    }
    let text =
        std::fs::read_to_string(path).map_err(|error| fail(format!("unreadable: {error}")))?;
    parse_declaration(path, &text)
}

/// Parses one slot declaration from its file text.
pub fn parse_declaration(path: &Path, text: &str) -> Result<SlotDeclaration, DeclError> {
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
        "provider",
        "scope",
        "description",
        "namespace",
        "supersede",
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
    if !valid_slot_name(&name) {
        return Err(fail(format!(
            "name {name:?} must be 1..={MAX_NAME_BYTES} bytes of [a-z][a-z0-9_-]* with no `__`"
        )));
    }
    let provider = fields
        .get("provider")
        .cloned()
        .ok_or_else(|| fail("missing frontmatter field `provider`".to_string()))?;
    if !valid_provider_id(&provider) {
        return Err(fail(format!(
            "provider {provider:?} must be 1..={MAX_PROVIDER_BYTES} bytes of [a-z0-9][a-z0-9._-]*"
        )));
    }
    let scope = match fields.get("scope") {
        Some(text) => ScopeSpec::parse(text).map_err(&fail)?,
        None => ScopeSpec::Project,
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
    let namespace = match fields.get("namespace") {
        Some(value) => {
            if !valid_namespace(value) {
                return Err(fail(format!(
                    "namespace {value:?} must be 1..={MAX_NAMESPACE_BYTES} bytes of [a-z0-9][a-z0-9._-]*"
                )));
            }
            Some(value.clone())
        }
        None => None,
    };
    let supersede = match fields.get("supersede") {
        Some(value) => Supersede::parse(value).map_err(&fail)?,
        None => Supersede::Hide,
    };
    Ok(SlotDeclaration {
        name,
        provider,
        scope,
        description,
        namespace,
        supersede,
        body,
        path: path.to_path_buf(),
    })
}

fn parse_fields(path: &Path, frontmatter: &str) -> Result<BTreeMap<String, String>, DeclError> {
    let fail = |reason: String| DeclError::Invalid {
        path: path.to_path_buf(),
        reason,
    };
    let mut fields = BTreeMap::new();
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

    fn parse(text: &str) -> Result<SlotDeclaration, DeclError> {
        parse_declaration(Path::new("profile.md"), text)
    }

    fn valid(extra: &str) -> String {
        format!("---\nname: profile\nprovider: file\n{extra}---\nOperator notes.\n")
    }

    #[test]
    fn a_slot_declaration_parses_fields_and_defaults() {
        let slot = parse(&valid(
            "scope: project\ndescription: Stable project facts\nnamespace: team\nsupersede: append\n",
        ))
        .expect("declaration parses");
        assert_eq!(slot.name, "profile");
        assert_eq!(slot.provider, "file");
        assert_eq!(slot.scope, ScopeSpec::Project);
        assert_eq!(slot.description, "Stable project facts");
        assert_eq!(slot.namespace.as_deref(), Some("team"));
        assert_eq!(slot.effective_namespace(), "team");
        assert_eq!(slot.supersede, Supersede::Append);
        assert_eq!(slot.body, "Operator notes.");

        let bare = parse(&valid("")).expect("bare declaration parses");
        assert_eq!(bare.scope, ScopeSpec::Project);
        assert_eq!(bare.supersede, Supersede::Hide);
        assert_eq!(bare.effective_namespace(), "profile");
        assert!(bare.namespace.is_none());
    }

    #[test]
    fn scope_none_and_fixed_tokens_parse() {
        let off = parse(&valid("scope: none\n")).expect("none parses");
        assert_eq!(off.scope, ScopeSpec::Off);
        let null = parse(&valid("scope: \"null\"\n")).expect("quoted null parses");
        assert_eq!(null.scope, ScopeSpec::Off);
        let fixed = parse(&valid("scope: team:alpha\n")).expect("fixed token parses");
        assert_eq!(fixed.scope, ScopeSpec::Fixed("team:alpha".to_string()));
        let bad = parse(&valid("scope: has space\n")).expect_err("space refuses");
        assert!(bad.to_string().contains("scope"), "{bad}");
    }

    #[test]
    fn refusals_name_the_offending_field_or_value() {
        let missing_name = "---\nprovider: file\n---\n";
        assert!(parse(missing_name)
            .expect_err("missing name refuses")
            .to_string()
            .contains("name"));
        let missing_provider = "---\nname: profile\n---\n";
        assert!(parse(missing_provider)
            .expect_err("missing provider refuses")
            .to_string()
            .contains("provider"));
        let unknown = valid("schdeule: yes\n");
        assert!(parse(&unknown)
            .expect_err("unknown field refuses")
            .to_string()
            .contains("unknown frontmatter field"));
        let duplicate = "---\nname: profile\nname: profile\nprovider: file\n---\n";
        assert!(parse(duplicate)
            .expect_err("duplicate field refuses")
            .to_string()
            .contains("duplicate frontmatter field"));
        let bad_name = "---\nname: Bad__Name\nprovider: file\n---\n";
        assert!(parse(bad_name)
            .expect_err("bad name refuses")
            .to_string()
            .contains("name"));
        let bad_provider = "---\nname: profile\nprovider: File Store\n---\n";
        assert!(parse(bad_provider)
            .expect_err("bad provider refuses")
            .to_string()
            .contains("provider"));
        let bad_namespace = valid("namespace: Bad Name\n");
        assert!(parse(&bad_namespace)
            .expect_err("bad namespace refuses")
            .to_string()
            .contains("namespace"));
        let bad_supersede = valid("supersede: replace\n");
        assert!(parse(&bad_supersede)
            .expect_err("bad supersede refuses")
            .to_string()
            .contains("supersede"));
        let long_description = valid(&format!(
            "description: {}\n",
            "d".repeat(MAX_DESCRIPTION_BYTES + 1)
        ));
        assert!(parse(&long_description)
            .expect_err("long description refuses")
            .to_string()
            .contains("description"));
        let multiline_description = valid("description: two\n");
        assert!(
            parse(&multiline_description).is_ok(),
            "one-line description is fine"
        );
        let unterminated = valid("description: \"open\n");
        assert!(parse(&unterminated)
            .expect_err("unterminated quote refuses")
            .to_string()
            .contains("unterminated"));
        let no_close = "---\nname: profile\nprovider: file\n";
        assert!(parse(no_close)
            .expect_err("unclosed frontmatter refuses")
            .to_string()
            .contains("closing"));
        let long_body = format!("{}tail", valid(""));
        let long_body = format!("{}{}", long_body, "x".repeat(MAX_BODY_BYTES + 1));
        assert!(parse(&long_body)
            .expect_err("over-cap body refuses")
            .to_string()
            .contains("body"));
    }

    #[test]
    fn discovery_finds_md_files_only_and_reports_invalid_duplicates() {
        let root =
            std::env::temp_dir().join(format!("wisp-memory-discover-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join(MEMORY_DIR);
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::write(
            dir.join("profile.md"),
            "---\nname: profile\nprovider: file\n---\nNotes.\n",
        )
        .expect("write");
        std::fs::write(dir.join("notes.txt"), "ignored").expect("write");
        std::fs::write(
            dir.join(".hidden.md"),
            "---\nname: hidden\nprovider: file\n---\n",
        )
        .expect("write");
        std::fs::create_dir_all(dir.join("nested.md")).expect("dir");
        std::fs::create_dir_all(dir.join("file")).expect("store dir");
        let discovery = discover_all(&root);
        assert_eq!(discovery.slots.len(), 1);
        assert_eq!(discovery.slots[0].name, "profile");
        assert!(discovery.invalid.is_empty());

        std::fs::write(
            dir.join("broken.md"),
            "---\nname: broken\nprovider: nope!\n---\n",
        )
        .expect("write");
        let discovery = discover_all(&root);
        assert_eq!(discovery.slots.len(), 1);
        assert_eq!(discovery.invalid.len(), 1);
        assert!(
            SlotSet::discover(&root).is_err(),
            "discover refuses any invalid file"
        );

        let dup_root =
            std::env::temp_dir().join(format!("wisp-memory-duplicate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dup_root);
        let dir = dup_root.join(MEMORY_DIR);
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::write(
            dir.join("a.md"),
            "---\nname: profile\nprovider: file\n---\n",
        )
        .expect("write");
        std::fs::write(
            dir.join("b.md"),
            "---\nname: profile\nprovider: file\n---\n",
        )
        .expect("write");
        let discovery = discover_all(&dup_root);
        assert_eq!(discovery.slots.len(), 1);
        assert_eq!(discovery.invalid.len(), 1);
        let error = SlotSet::discover(&dup_root).expect_err("duplicate refuses");
        let message = error.to_string();
        assert!(message.contains("declared twice"), "{message}");
        assert!(
            message.contains("a.md") && message.contains("b.md"),
            "{message}"
        );

        let empty = std::env::temp_dir().join(format!("wisp-memory-empty-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&empty);
        assert!(discover_all(&empty).slots.is_empty());
        assert!(
            !empty.join(".wisp-chat").exists(),
            "discovery creates nothing"
        );
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&dup_root);
    }
}
