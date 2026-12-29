//! Project-local extension bundles (`docs/design/extensions-v0.md`).
//!
//! `.wisp-chat/extensions/<name>/` is a bundle of the declarative asset
//! kinds the project already loads — hooks, skills, agents, static
//! schedules, OpenAPI connections, and an instruction fragment — mounted
//! under a namespace prefix so an extension cannot shadow the project's
//! own assets. Discovery is read-only and data-only: nothing here runs a
//! plugin, a script, or the network, and extension assets keep every
//! existing trust, approval, and ambient-authority bound.

use hooks::declaration::{discover_dir as discover_hook_dir, HookDiscovery, HOOKS_DIR};
use hooks::{DeclError, HookDeclaration, MAX_NAME_BYTES as MAX_HOOK_NAME_BYTES};
use schedules::file::{
    discover_all as discover_project_schedules, discover_dir as discover_schedule_dir,
    DiscoverError, Discovery as ScheduleDiscovery, Schedule, SCHEDULES_DIR,
};
use skills::{parse_mounted_skill_dir, Skill, SkillCatalog, SKILL_FILE};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Project directory holding one extension bundle per subdirectory.
pub(crate) const EXTENSIONS_DIR: &str = ".wisp-chat/extensions";
/// Required manifest file at the root of every extension bundle.
pub(crate) const MANIFEST_FILE: &str = "extension.md";
/// Instruction fragment file at the root of an extension bundle.
pub(crate) const INSTRUCTIONS_FILE: &str = "instructions.md";
/// Largest number of extension directories read in one pass.
pub(crate) const MAX_EXTENSIONS: usize = 32;
/// Longest extension name accepted.
pub(crate) const MAX_NAME_BYTES: usize = 24;
/// Largest manifest read.
pub(crate) const MAX_MANIFEST_BYTES: usize = 16 << 10;
/// Longest description accepted.
pub(crate) const MAX_DESCRIPTION_BYTES: usize = 1024;
/// Largest instruction fragment carried into the project docs.
pub(crate) const MAX_INSTRUCTIONS_BYTES: usize = config::discover::DOC_FILE_MAX;
/// Shared usage line for the CLI surface.
pub(crate) const USAGE: &str =
    "usage: wisp extension list [project-dir] [--json]; wisp extension init <name> [project-dir]";

/// Why an extension directory, manifest, or mounted asset refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ExtensionError {
    Invalid {
        path: PathBuf,
        reason: String,
    },
    Collision {
        kind: &'static str,
        extension: String,
        name: String,
        existing: String,
    },
}

impl std::fmt::Display for ExtensionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid { path, reason } => write!(f, "{}: {reason}", path.display()),
            Self::Collision {
                kind,
                extension,
                name,
                existing,
            } => write!(
                f,
                "extension {extension:?} {kind} {name:?} collides with {existing}"
            ),
        }
    }
}

/// One discovered, manifest-valid extension bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Extension {
    pub name: String,
    pub description: String,
    pub manifest: PathBuf,
    pub root: PathBuf,
}

/// What one discovery pass found: valid bundles and the directories that
/// refused their manifest, in sorted name order.
#[derive(Debug, Default)]
pub(crate) struct ExtensionDiscovery {
    pub extensions: Vec<Extension>,
    pub invalid: Vec<ExtensionError>,
}

/// The prefixed asset names one valid extension would mount.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct ExtensionAssets {
    pub hooks: Vec<String>,
    pub skills: Vec<String>,
    pub agents: Vec<String>,
    pub schedules: Vec<String>,
    pub connections: Vec<String>,
    pub instructions: bool,
}

fn valid_extension_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME_BYTES
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && !name.starts_with('-')
        && !name.ends_with('-')
}

fn manifest_fields(text: &str) -> Result<BTreeMap<String, String>, String> {
    let normalized = text.replace("\r\n", "\n");
    if !normalized.starts_with("---\n") {
        return Err("manifest must start with `---`".to_string());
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
    let Some((frontmatter_end, _body_start)) = closing else {
        return Err("missing closing `---`".to_string());
    };
    let mut fields = BTreeMap::new();
    for line in rest[..frontmatter_end].lines() {
        if line.trim().is_empty() {
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            return Err(format!("malformed frontmatter line {line:?}"));
        };
        let key = key.trim();
        if key != "name" && key != "description" {
            return Err(format!("unknown manifest field {key:?}"));
        }
        if fields.contains_key(key) {
            return Err(format!("duplicate manifest field {key:?}"));
        }
        let mut value = value.trim().to_string();
        if value.len() >= 2 {
            let first = value.as_bytes()[0];
            if matches!(first, b'"' | b'\'') && value.as_bytes().last() == Some(&first) {
                value = value[1..value.len() - 1].to_string();
            }
        }
        fields.insert(key.to_string(), value);
    }
    Ok(fields)
}

fn load_manifest(dir_name: &str, root: &Path) -> Result<Extension, ExtensionError> {
    let manifest = root.join(MANIFEST_FILE);
    let fail = |reason: String| ExtensionError::Invalid {
        path: manifest.clone(),
        reason,
    };
    if !valid_extension_name(dir_name) {
        return Err(ExtensionError::Invalid {
            path: root.to_path_buf(),
            reason: format!(
                "extension directory name {dir_name:?} must be 1..={MAX_NAME_BYTES} \
                 lowercase ASCII letters, digits, or '-'"
            ),
        });
    }
    let metadata = std::fs::symlink_metadata(&manifest)
        .map_err(|error| fail(format!("missing or unreadable {MANIFEST_FILE}: {error}")))?;
    if metadata.file_type().is_symlink() {
        return Err(fail("manifest is a symlink; not followed".to_string()));
    }
    if !metadata.is_file() {
        return Err(fail(format!("{MANIFEST_FILE} is not a regular file")));
    }
    if metadata.len() > MAX_MANIFEST_BYTES as u64 {
        return Err(fail(format!("manifest exceeds {MAX_MANIFEST_BYTES} bytes")));
    }
    let bytes = std::fs::read(&manifest).map_err(|error| fail(format!("unreadable: {error}")))?;
    let text = String::from_utf8(bytes).map_err(|_| fail("manifest is not UTF-8".to_string()))?;
    let fields = manifest_fields(&text).map_err(&fail)?;
    let name = fields
        .get("name")
        .cloned()
        .ok_or_else(|| fail("missing manifest field `name`".to_string()))?;
    if name != dir_name {
        return Err(fail(format!(
            "manifest name {name:?} does not match directory name {dir_name:?}"
        )));
    }
    let description = fields
        .get("description")
        .cloned()
        .ok_or_else(|| fail("missing manifest field `description`".to_string()))?;
    if description.is_empty() || description.len() > MAX_DESCRIPTION_BYTES {
        return Err(fail(format!(
            "description must be 1..={MAX_DESCRIPTION_BYTES} bytes"
        )));
    }
    if description.chars().any(char::is_control) {
        return Err(fail("description must be one line".to_string()));
    }
    Ok(Extension {
        name: name.to_string(),
        description,
        manifest,
        root: root.to_path_buf(),
    })
}

/// Scans `.wisp-chat/extensions/` under `project_dir`. Missing
/// directories are empty; invalid bundles are collected, never skipped
/// silently.
pub(crate) fn discover(project_dir: &Path) -> ExtensionDiscovery {
    let dir = project_dir.join(EXTENSIONS_DIR);
    let mut discovery = ExtensionDiscovery::default();
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(_) => return discovery,
    };
    let mut roots: Vec<(String, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            discovery.invalid.push(ExtensionError::Invalid {
                path,
                reason: "extension directory name is not UTF-8".to_string(),
            });
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        let metadata = match std::fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) => {
                discovery.invalid.push(ExtensionError::Invalid {
                    path,
                    reason: format!("unreadable: {error}"),
                });
                continue;
            }
        };
        if metadata.file_type().is_symlink() {
            discovery.invalid.push(ExtensionError::Invalid {
                path,
                reason: "extension directory is a symlink; not followed".to_string(),
            });
            continue;
        }
        if !metadata.is_dir() {
            continue;
        }
        roots.push((name.to_string(), path));
    }
    roots.sort();
    if roots.len() > MAX_EXTENSIONS {
        discovery.invalid.push(ExtensionError::Invalid {
            path: dir,
            reason: format!("more than {MAX_EXTENSIONS} extensions"),
        });
        roots.truncate(MAX_EXTENSIONS);
    }
    for (name, root) in roots {
        match load_manifest(&name, &root) {
            Ok(extension) => discovery.extensions.push(extension),
            Err(error) => discovery.invalid.push(error),
        }
    }
    discovery
}

fn prefixed(prefix: &str, name: &str) -> String {
    format!("{prefix}{name}")
}

/// The prefixed hook declarations one extension contributes.
pub(crate) fn extension_hooks(extension: &Extension) -> Result<Vec<HookDeclaration>, String> {
    let discovery = discover_hook_dir(&extension.root.join("hooks"));
    if let Some(error) = discovery.invalid.first() {
        return Err(format!(
            "extension {:?} hook declarations refused: {error}",
            extension.name
        ));
    }
    let mut hooks = Vec::new();
    for mut declaration in discovery.hooks {
        let name = prefixed(&format!("{}__", extension.name), &declaration.name);
        if name.len() > MAX_HOOK_NAME_BYTES {
            return Err(format!(
                "extension {:?} hook {:?}: mounted name exceeds {MAX_HOOK_NAME_BYTES} bytes",
                extension.name, declaration.name
            ));
        }
        declaration.name = name;
        hooks.push(declaration);
    }
    Ok(hooks)
}

/// The prefixed static schedules one extension contributes.
pub(crate) fn extension_schedules(extension: &Extension) -> Result<Vec<Schedule>, String> {
    let discovery = discover_schedule_dir(&extension.root.join("schedules"));
    if let Some(error) = discovery.invalid.first() {
        return Err(format!(
            "extension {:?} schedules refused: {error}",
            extension.name
        ));
    }
    let mut schedules = Vec::new();
    for mut schedule in discovery.schedules {
        let name = prefixed(&format!("{}__", extension.name), &schedule.name);
        if name.len() > 64 {
            return Err(format!(
                "extension {:?} schedule {:?}: mounted name exceeds 64 bytes",
                extension.name, schedule.name
            ));
        }
        schedule.name = name;
        schedules.push(schedule);
    }
    Ok(schedules)
}

/// The prefixed skills one extension contributes. Malformed skills are
/// returned as named errors instead of being dropped.
pub(crate) fn extension_skills(extension: &Extension) -> (Vec<Skill>, Vec<String>) {
    let dir = extension.root.join("skills");
    let mut skills = Vec::new();
    let mut errors = Vec::new();
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(_) => return (skills, errors),
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    for path in paths {
        let metadata = match std::fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) => {
                errors.push(format!(
                    "extension {:?} skill {}: {error}",
                    extension.name,
                    path.display()
                ));
                continue;
            }
        };
        if metadata.file_type().is_symlink() {
            errors.push(format!(
                "extension {:?} skill {}: symlink not followed",
                extension.name,
                path.display()
            ));
            continue;
        }
        if !metadata.is_dir() || !path.join(SKILL_FILE).is_file() {
            continue;
        }
        match parse_mounted_skill_dir(&path, &format!("{}-", extension.name)) {
            Ok(skill) => skills.push(skill),
            Err(error) => errors.push(format!(
                "extension {:?} skill {}: {error}",
                extension.name,
                path.display()
            )),
        }
    }
    (skills, errors)
}

fn extension_agent_names(extension: &Extension) -> Vec<String> {
    crate::agents::AgentIndex::from_directory_prefixed(
        &extension.root.join("agents"),
        &format!("{}__", extension.name),
    )
    .list()
    .into_iter()
    .map(|def| def.name.clone())
    .collect()
}

fn connection_names(dir: &Path, prefix: &str) -> Vec<String> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return Vec::new(),
    };
    let mut names = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if name.starts_with('.') || !name.ends_with(".json") {
            continue;
        }
        let Some(stem) = name.strip_suffix(".json") else {
            continue;
        };
        if path.is_file() {
            names.push(prefixed(prefix, stem));
        }
    }
    names.sort();
    names
}

fn extension_connections(extension: &Extension) -> Vec<String> {
    connection_names(
        &extension.root.join("connections"),
        &format!("{}__", extension.name),
    )
}

fn extension_instructions(extension: &Extension) -> bool {
    let path = extension.root.join(INSTRUCTIONS_FILE);
    std::fs::symlink_metadata(&path)
        .map(|metadata| metadata.file_type().is_file())
        .unwrap_or(false)
}

/// The prefixed asset inventory one valid extension would mount.
pub(crate) fn assets(extension: &Extension) -> ExtensionAssets {
    let hooks = extension_hooks(extension)
        .map(|hooks| hooks.into_iter().map(|hook| hook.name).collect())
        .unwrap_or_default();
    let skills = extension_skills(extension)
        .0
        .into_iter()
        .map(|skill| skill.manifest.name)
        .collect();
    ExtensionAssets {
        hooks,
        skills,
        agents: extension_agent_names(extension),
        schedules: extension_schedules(extension)
            .map(|schedules| {
                schedules
                    .into_iter()
                    .map(|schedule| schedule.name)
                    .collect()
            })
            .unwrap_or_default(),
        connections: extension_connections(extension),
        instructions: extension_instructions(extension),
    }
}

/// Project hook declarations plus prefixed extension declarations, with
/// duplicates reported as declaration errors (never silently shadowed).
pub(crate) fn hook_discovery(project_dir: &Path) -> HookDiscovery {
    let mut discovery = hooks::discover_all(project_dir);
    for extension in discover(project_dir).extensions {
        match extension_hooks(&extension) {
            Ok(hooks) => {
                for hook in hooks {
                    if let Some(existing) =
                        discovery.hooks.iter().find(|known| known.name == hook.name)
                    {
                        discovery.invalid.push(DeclError::Duplicate {
                            first: existing.path.clone(),
                            second: hook.path.clone(),
                            name: hook.name,
                        });
                    } else {
                        discovery.hooks.push(hook);
                    }
                }
            }
            Err(error) => discovery.invalid.push(DeclError::Invalid {
                path: extension.root.clone(),
                reason: error,
            }),
        }
    }
    discovery
}

/// Project static schedules plus prefixed extension schedules.
pub(crate) fn schedule_discovery(project_dir: &Path) -> ScheduleDiscovery {
    let mut discovery = discover_project_schedules(project_dir);
    for extension in discover(project_dir).extensions {
        match extension_schedules(&extension) {
            Ok(schedules) => {
                for schedule in schedules {
                    if let Some(existing) = discovery
                        .schedules
                        .iter()
                        .find(|known| known.name == schedule.name)
                    {
                        discovery.invalid.push(DiscoverError::Duplicate {
                            first: existing.path.clone(),
                            second: schedule.path.clone(),
                            name: schedule.name,
                        });
                    } else {
                        discovery.schedules.push(schedule);
                    }
                }
            }
            Err(error) => discovery.invalid.push(DiscoverError::Invalid {
                path: extension.root.clone(),
                reason: error,
            }),
        }
    }
    discovery
}

/// Connection directories to scan: the project's own connections with no
/// prefix, then each extension's `connections/` directory prefixed
/// `<name>__`.
pub(crate) fn connection_roots(project_dir: &Path) -> Vec<(PathBuf, String)> {
    let mut roots = vec![(project_dir.join(".wisp-chat/connections"), String::new())];
    for extension in discover(project_dir).extensions {
        let dir = extension.root.join("connections");
        if dir.is_dir() {
            roots.push((dir, format!("{}__", extension.name)));
        }
    }
    roots
}

/// Extension instruction fragments, mounted as foreign project docs named
/// `<extension>__instructions`.
pub(crate) fn instruction_docs(project_dir: &Path) -> Vec<crate::context::ProjectDoc> {
    let mut docs = Vec::new();
    for extension in discover(project_dir).extensions {
        let path = extension.root.join(INSTRUCTIONS_FILE);
        let Ok(metadata) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        if bytes.contains(&0) {
            continue;
        }
        let truncated = bytes.len() > MAX_INSTRUCTIONS_BYTES;
        let bytes = bytes[..bytes.len().min(MAX_INSTRUCTIONS_BYTES)].to_vec();
        let mtime = metadata
            .modified()
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        docs.push(crate::context::ProjectDoc {
            name: format!("{}__instructions", extension.name),
            bytes,
            truncated,
            foreign: true,
            len: metadata.len(),
            mtime,
        });
    }
    docs
}

/// Refuses any extension asset whose prefixed name collides with a
/// project asset of the same kind.
fn check_collisions(project_dir: &Path, extensions: &[Extension]) -> Result<(), String> {
    let project_hooks: Vec<String> = hooks::discover_all(project_dir)
        .hooks
        .into_iter()
        .map(|hook| hook.name)
        .collect();
    let project_skills_dir = project_dir.join(".wisp-chat").join("skills");
    let project_skills: Vec<String> = SkillCatalog::discover(&[project_skills_dir.as_path()])
        .map(|report| {
            report
                .index
                .names()
                .into_iter()
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let project_agents: Vec<String> =
        crate::agents::AgentIndex::from_directory(&project_dir.join(".wisp-chat").join("agents"))
            .list()
            .into_iter()
            .map(|def| def.name.to_lowercase())
            .collect();
    let project_schedules: Vec<String> = discover_project_schedules(project_dir)
        .schedules
        .into_iter()
        .map(|schedule| schedule.name)
        .collect();
    let project_connections = connection_names(&project_dir.join(".wisp-chat/connections"), "");
    for extension in extensions {
        for name in extension_hooks(extension)?
            .into_iter()
            .map(|hook| hook.name)
        {
            if project_hooks.contains(&name) {
                return Err(ExtensionError::Collision {
                    kind: "hook",
                    extension: extension.name.clone(),
                    name,
                    existing: format!(
                        "project hook under {}",
                        project_dir.join(HOOKS_DIR).display()
                    ),
                }
                .to_string());
            }
        }
        let (skills, skill_errors) = extension_skills(extension);
        if let Some(error) = skill_errors.first() {
            return Err(error.clone());
        }
        for skill in skills {
            let name = skill.manifest.name.clone();
            if project_skills.contains(&name) {
                return Err(ExtensionError::Collision {
                    kind: "skill",
                    extension: extension.name.clone(),
                    name,
                    existing: format!(
                        "project skill under {}",
                        project_dir.join(".wisp-chat/skills").display()
                    ),
                }
                .to_string());
            }
        }
        for name in extension_agent_names(extension) {
            if project_agents.contains(&name.to_lowercase()) {
                return Err(ExtensionError::Collision {
                    kind: "agent",
                    extension: extension.name.clone(),
                    name,
                    existing: format!(
                        "project agent under {}",
                        project_dir.join(".wisp-chat/agents").display()
                    ),
                }
                .to_string());
            }
        }
        for name in extension_schedules(extension)?
            .into_iter()
            .map(|schedule| schedule.name)
        {
            if project_schedules.contains(&name) {
                return Err(ExtensionError::Collision {
                    kind: "schedule",
                    extension: extension.name.clone(),
                    name,
                    existing: format!(
                        "project schedule under {}",
                        project_dir.join(SCHEDULES_DIR).display()
                    ),
                }
                .to_string());
            }
        }
        for name in extension_connections(extension) {
            if project_connections.contains(&name) {
                return Err(ExtensionError::Collision {
                    kind: "connection",
                    extension: extension.name.clone(),
                    name,
                    existing: format!(
                        "project connection under {}",
                        project_dir.join(".wisp-chat/connections").display()
                    ),
                }
                .to_string());
            }
        }
    }
    Ok(())
}

/// Loads the project's extension bundles for a session open.
///
/// `trust = never` skips every extension with one stderr notice; any
/// other standing refuses an invalid manifest, an invalid mounted asset,
/// or a prefixed-name collision with a named error before any turn runs.
pub(crate) fn load(
    project_dir: &Path,
    trust: Option<config::trust::Trust>,
) -> Result<(Vec<Extension>, Option<String>), String> {
    let dir = project_dir.join(EXTENSIONS_DIR);
    if trust == Some(config::trust::Trust::Never) {
        return Ok((
            Vec::new(),
            dir.is_dir().then(|| {
                "extensions: project extensions skipped: project untrusted \
                 (/trust always to load them)"
                    .to_string()
            }),
        ));
    }
    let discovery = discover(project_dir);
    if let Some(error) = discovery.invalid.first() {
        return Err(format!("extensions refused: {error}"));
    }
    let extensions = discovery.extensions;
    check_collisions(project_dir, &extensions)
        .map_err(|error| format!("extensions refused: {error}"))?;
    let notice = if extensions.is_empty() {
        None
    } else {
        Some(format!(
            "extensions: mounted {}",
            extensions
                .iter()
                .map(|extension| extension.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ))
    };
    Ok((extensions, notice))
}

fn json_escape(value: &str) -> String {
    crate::session::json_escape(value)
}

fn json_string_array(values: &[String]) -> String {
    let items: Vec<String> = values
        .iter()
        .map(|value| format!("\"{}\"", json_escape(value)))
        .collect();
    format!("[{}]", items.join(","))
}

fn render_list(discovery: &ExtensionDiscovery, project: &Path, json: bool) -> (String, bool) {
    let valid = discovery.invalid.is_empty();
    if json {
        let extensions: Vec<String> = discovery
            .extensions
            .iter()
            .map(|extension| {
                let assets = assets(extension);
                format!(
                    "{{\"name\":\"{}\",\"description\":\"{}\",\"path\":\"{}\",\
                     \"hooks\":{},\"skills\":{},\"agents\":{},\"schedules\":{},\
                     \"connections\":{},\"instructions\":{}}}",
                    json_escape(&extension.name),
                    json_escape(&extension.description),
                    json_escape(&extension.manifest.display().to_string()),
                    json_string_array(&assets.hooks),
                    json_string_array(&assets.skills),
                    json_string_array(&assets.agents),
                    json_string_array(&assets.schedules),
                    json_string_array(&assets.connections),
                    assets.instructions
                )
            })
            .collect();
        let invalid: Vec<String> = discovery
            .invalid
            .iter()
            .map(|error| format!("\"{}\"", json_escape(&error.to_string())))
            .collect();
        return (
            format!(
                "{{\"extensions\":[{}],\"invalid\":[{}]}}",
                extensions.join(","),
                invalid.join(",")
            ),
            valid,
        );
    }
    let mut lines = Vec::new();
    for extension in &discovery.extensions {
        lines.push(format!(
            "{} — {} path={}",
            extension.name,
            extension.description,
            extension.manifest.display()
        ));
        let assets = assets(extension);
        let mut rows = Vec::new();
        if !assets.hooks.is_empty() {
            rows.push(format!("hooks: {}", assets.hooks.join(", ")));
        }
        if !assets.skills.is_empty() {
            rows.push(format!("skills: {}", assets.skills.join(", ")));
        }
        if !assets.agents.is_empty() {
            rows.push(format!("agents: {}", assets.agents.join(", ")));
        }
        if !assets.schedules.is_empty() {
            rows.push(format!("schedules: {}", assets.schedules.join(", ")));
        }
        if !assets.connections.is_empty() {
            rows.push(format!("connections: {}", assets.connections.join(", ")));
        }
        if assets.instructions {
            rows.push(format!("instructions: {}__instructions", extension.name));
        }
        if rows.is_empty() {
            lines.push("  (no assets)".to_string());
        } else {
            for row in rows {
                lines.push(format!("  {row}"));
            }
        }
    }
    for error in &discovery.invalid {
        lines.push(format!("invalid extension {error}"));
    }
    if lines.is_empty() {
        lines.push(format!(
            "no extensions under {}",
            project.join(EXTENSIONS_DIR).display()
        ));
    }
    (lines.join("\n"), valid)
}

fn init(name: &str, project: &Path) -> Result<PathBuf, String> {
    if !valid_extension_name(name) {
        return Err(format!(
            "extension name {name:?} must be 1..={MAX_NAME_BYTES} lowercase ASCII letters, \
             digits, or '-'"
        ));
    }
    let root = project.join(EXTENSIONS_DIR).join(name);
    if root.exists() {
        return Err(format!(
            "extension {name:?} already exists at {}",
            root.display()
        ));
    }
    std::fs::create_dir_all(&root)
        .map_err(|error| format!("cannot create {}: {error}", root.display()))?;
    for dir in ["hooks", "skills", "agents", "schedules", "connections"] {
        std::fs::create_dir_all(root.join(dir))
            .map_err(|error| format!("cannot create {}: {error}", root.join(dir).display()))?;
    }
    let manifest = format!(
        "---\nname: {name}\ndescription: TODO describe this extension\n---\n\n\
         Operator notes. The body is data and is never executed.\n"
    );
    let manifest_path = root.join(MANIFEST_FILE);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&manifest_path)
        .map_err(|error| format!("cannot create {}: {error}", manifest_path.display()))?;
    use std::io::Write as _;
    file.write_all(manifest.as_bytes())
        .map_err(|error| format!("cannot write {}: {error}", manifest_path.display()))?;
    Ok(root)
}

/// `wisp extension list|init` argv entry point.
pub(crate) fn run(args: Vec<String>) -> ! {
    let Some(verb) = args.first() else {
        eprintln!("extensions: {USAGE}");
        std::process::exit(2);
    };
    match verb.as_str() {
        "list" => {
            let mut project: Option<PathBuf> = None;
            let mut json = false;
            for arg in &args[1..] {
                match arg.as_str() {
                    "--json" => json = true,
                    "--help" | "-h" => {
                        println!("{USAGE}");
                        std::process::exit(0);
                    }
                    other if other.starts_with('-') => {
                        eprintln!("extensions: unknown option {other:?}; {USAGE}");
                        std::process::exit(2);
                    }
                    other => {
                        if project.is_some() {
                            eprintln!("extensions: list takes one project dir; {USAGE}");
                            std::process::exit(2);
                        }
                        project = Some(PathBuf::from(other));
                    }
                }
            }
            let project = project.unwrap_or_else(|| PathBuf::from("."));
            let discovery = discover(&project);
            let (text, valid) = render_list(&discovery, &project, json);
            println!("{text}");
            std::process::exit(if valid { 0 } else { 1 });
        }
        "init" => {
            let mut name: Option<String> = None;
            let mut project: Option<PathBuf> = None;
            for arg in &args[1..] {
                match arg.as_str() {
                    "--help" | "-h" => {
                        println!("{USAGE}");
                        std::process::exit(0);
                    }
                    other if other.starts_with('-') => {
                        eprintln!("extensions: unknown option {other:?}; {USAGE}");
                        std::process::exit(2);
                    }
                    other => {
                        if name.is_none() {
                            name = Some(other.to_string());
                        } else if project.is_none() {
                            project = Some(PathBuf::from(other));
                        } else {
                            eprintln!("extensions: init takes <name> [project-dir]; {USAGE}");
                            std::process::exit(2);
                        }
                    }
                }
            }
            let Some(name) = name else {
                eprintln!("extensions: init requires a name; {USAGE}");
                std::process::exit(2);
            };
            let project = project.unwrap_or_else(|| PathBuf::from("."));
            match init(&name, &project) {
                Ok(root) => {
                    println!(
                        "created extension {name} at {} (add assets under hooks/, skills/, \
                         agents/, schedules/, connections/, or instructions.md)",
                        root.display()
                    );
                    std::process::exit(0);
                }
                Err(error) => {
                    eprintln!("extension init refused: {error}");
                    std::process::exit(2);
                }
            }
        }
        _ => {
            eprintln!("extensions: {USAGE}");
            std::process::exit(2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch {
        root: PathBuf,
    }

    impl Scratch {
        fn new(tag: &str) -> Self {
            static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let id = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let root = std::env::temp_dir()
                .join(format!("wisp-extensions-{tag}-{}-{id}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).expect("scratch project");
            Self { root }
        }

        fn write(&self, relative: &str, text: &str) {
            let path = self.root.join(relative);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).expect("parent dirs");
            }
            std::fs::write(path, text).expect("fixture write");
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn valid_bundle(scratch: &Scratch, name: &str) {
        scratch.write(
            &format!(".wisp-chat/extensions/{name}/extension.md"),
            &format!("---\nname: {name}\ndescription: {name} assets\n---\n"),
        );
    }

    #[test]
    fn discovers_a_valid_extension_and_its_prefixed_assets() {
        let scratch = Scratch::new("discover");
        valid_bundle(&scratch, "crm");
        scratch.write(
            ".wisp-chat/extensions/crm/hooks/audit.md",
            "---\nname: audit\nclass: advisory\nevents: \"*\"\ndescription: Audit trail\n---\n",
        );
        scratch.write(
            ".wisp-chat/extensions/crm/skills/triage/SKILL.md",
            "---\nname: triage\ndescription: Triage a ticket\n---\nTriage carefully.\n",
        );
        scratch.write(
            ".wisp-chat/extensions/crm/agents/reviewer.md",
            "# reviewer\n> Reviews the CRM diff.\n---\nReview it.\n",
        );
        scratch.write(
            ".wisp-chat/extensions/crm/schedules/nightly.md",
            "---\nname: nightly\ncron: \"0 2 * * *\"\ndescription: Nightly sync\n---\nSync.\n",
        );
        scratch.write(
            ".wisp-chat/extensions/crm/connections/api.json",
            "{\"spec_url\":\"https://example.invalid/openapi.json\"}",
        );
        scratch.write(
            ".wisp-chat/extensions/crm/instructions.md",
            "CRM instruction fragment.\n",
        );

        let discovery = discover(&scratch.root);
        assert!(discovery.invalid.is_empty(), "{:?}", discovery.invalid);
        assert_eq!(discovery.extensions.len(), 1);
        let extension = &discovery.extensions[0];
        assert_eq!(extension.name, "crm");
        let assets = assets(extension);
        assert_eq!(assets.hooks, vec!["crm__audit"]);
        assert_eq!(assets.skills, vec!["crm-triage"]);
        assert_eq!(assets.agents, vec!["crm__reviewer"]);
        assert_eq!(assets.schedules, vec!["crm__nightly"]);
        assert_eq!(assets.connections, vec!["crm__api"]);
        assert!(assets.instructions);
    }

    #[test]
    fn invalid_extension_directories_are_named_errors() {
        let scratch = Scratch::new("invalid");
        scratch.write(
            ".wisp-chat/extensions/missing/extension.md",
            "no frontmatter\n",
        );
        scratch.write(
            ".wisp-chat/extensions/mismatch/extension.md",
            "---\nname: other\ndescription: x\n---\n",
        );
        std::fs::create_dir_all(scratch.root.join(".wisp-chat/extensions/nomanifest"))
            .expect("dir");
        std::fs::create_dir_all(scratch.root.join(".wisp-chat/extensions/Bad_Name")).expect("dir");
        let discovery = discover(&scratch.root);
        assert!(discovery.extensions.is_empty());
        assert_eq!(discovery.invalid.len(), 4, "{:?}", discovery.invalid);
        let joined = discovery
            .invalid
            .iter()
            .map(|error| error.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("extension.md"), "{joined}");
        assert!(joined.contains("does not match directory name"), "{joined}");
        assert!(
            joined.contains("missing or unreadable extension.md"),
            "{joined}"
        );
        assert!(joined.contains("extension directory name"), "{joined}");
    }

    #[test]
    fn mounting_hooks_skills_agents_and_schedules_prefixes_every_name() {
        let scratch = Scratch::new("mount");
        valid_bundle(&scratch, "crm");
        scratch.write(
            ".wisp-chat/extensions/crm/hooks/audit.md",
            "---\nname: audit\nclass: advisory\nevents: \"*\"\n---\n",
        );
        scratch.write(
            ".wisp-chat/extensions/crm/skills/triage/SKILL.md",
            "---\nname: triage\ndescription: Triage a ticket\n---\nTriage carefully.\n",
        );
        scratch.write(
            ".wisp-chat/extensions/crm/agents/reviewer.md",
            "# reviewer\n> Reviews the CRM diff.\n---\nReview it.\n",
        );
        scratch.write(
            ".wisp-chat/extensions/crm/schedules/nightly.md",
            "---\nname: nightly\ncron: \"0 2 * * *\"\n---\nSync.\n",
        );
        let hooks = hook_discovery(&scratch.root);
        assert!(hooks.invalid.is_empty(), "{:?}", hooks.invalid);
        assert_eq!(hooks.hooks.len(), 1);
        assert_eq!(hooks.hooks[0].name, "crm__audit");
        let schedules = schedule_discovery(&scratch.root);
        assert!(schedules.invalid.is_empty(), "{:?}", schedules.invalid);
        assert_eq!(schedules.schedules[0].name, "crm__nightly");
        let index = crate::agents::AgentIndex::from_directory_prefixed(
            &scratch.root.join(".wisp-chat/extensions/crm/agents"),
            "crm__",
        );
        let names: Vec<String> = index
            .list()
            .into_iter()
            .map(|def| def.name.clone())
            .collect();
        assert_eq!(names, vec!["crm__reviewer"]);
        let (skills, errors) = extension_skills(&discover(&scratch.root).extensions[0]);
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(skills[0].manifest.name, "crm-triage");
        let docs = instruction_docs(&scratch.root);
        assert!(docs.is_empty());
        scratch.write(".wisp-chat/extensions/crm/instructions.md", "fragment\n");
        let docs = instruction_docs(&scratch.root);
        assert_eq!(docs[0].name, "crm__instructions");
    }

    #[test]
    fn load_mounts_when_trusted_and_skips_with_notice_when_untrusted() {
        let scratch = Scratch::new("trust");
        valid_bundle(&scratch, "crm");
        let (extensions, notice) =
            load(&scratch.root, Some(config::trust::Trust::Always)).expect("trusted load");
        assert_eq!(extensions.len(), 1);
        assert!(notice.expect("notice").contains("extensions: mounted crm"));
        let (extensions, notice) =
            load(&scratch.root, Some(config::trust::Trust::Never)).expect("untrusted load");
        assert!(extensions.is_empty());
        assert!(notice
            .expect("notice")
            .contains("extensions: project extensions skipped: project untrusted"));
    }

    #[test]
    fn load_refuses_a_collision_with_a_project_asset() {
        let scratch = Scratch::new("collision");
        valid_bundle(&scratch, "crm");
        scratch.write(
            ".wisp-chat/extensions/crm/hooks/audit.md",
            "---\nname: audit\nclass: advisory\nevents: \"*\"\n---\n",
        );
        scratch.write(
            ".wisp-chat/hooks/audit.md",
            "---\nname: crm__audit\nclass: advisory\nevents: \"*\"\n---\n",
        );
        let error = load(&scratch.root, None).expect_err("collision refuses");
        assert!(error.contains("extensions refused:"), "{error}");
        assert!(error.contains("crm__audit"), "{error}");
        assert!(error.contains("collides with"), "{error}");
        let discovery = hook_discovery(&scratch.root);
        assert_eq!(discovery.hooks.len(), 1);
        assert!(!discovery.invalid.is_empty());
    }

    #[test]
    fn load_refuses_an_invalid_extension_with_a_named_error() {
        let scratch = Scratch::new("refuse");
        scratch.write(
            ".wisp-chat/extensions/broken/extension.md",
            "---\nname: broken\n---\n",
        );
        let error = load(&scratch.root, None).expect_err("invalid manifest refuses");
        assert!(error.contains("extensions refused:"), "{error}");
        assert!(error.contains("broken"), "{error}");
        assert!(error.contains("description"), "{error}");
    }

    #[test]
    fn init_scaffolds_a_valid_extension_and_refuses_existing_paths() {
        let scratch = Scratch::new("init");
        let root = init("crm", &scratch.root).expect("init");
        assert!(root.join("extension.md").is_file());
        assert!(root.join("hooks").is_dir());
        assert!(root.join("skills").is_dir());
        assert!(root.join("agents").is_dir());
        assert!(root.join("schedules").is_dir());
        assert!(root.join("connections").is_dir());
        let discovery = discover(&scratch.root);
        assert!(discovery.invalid.is_empty(), "{:?}", discovery.invalid);
        assert_eq!(discovery.extensions[0].name, "crm");
        let error = init("crm", &scratch.root).expect_err("existing refuses");
        assert!(error.contains("already exists"), "{error}");
        let error = init("Bad_Name", &scratch.root).expect_err("bad name refuses");
        assert!(error.contains("extension name"), "{error}");
    }

    #[test]
    fn list_renders_prefixed_assets_in_text_and_json() {
        let scratch = Scratch::new("list");
        valid_bundle(&scratch, "crm");
        scratch.write(
            ".wisp-chat/extensions/crm/hooks/audit.md",
            "---\nname: audit\nclass: advisory\nevents: \"*\"\n---\n",
        );
        scratch.write(
            ".wisp-chat/extensions/crm/skills/triage/SKILL.md",
            "---\nname: triage\ndescription: Triage a ticket\n---\nTriage.\n",
        );
        let discovery = discover(&scratch.root);
        let (text, valid) = render_list(&discovery, &scratch.root, false);
        assert!(valid);
        assert!(text.contains("crm — crm assets"), "{text}");
        assert!(text.contains("hooks: crm__audit"), "{text}");
        assert!(text.contains("skills: crm-triage"), "{text}");
        let (json, valid) = render_list(&discovery, &scratch.root, true);
        assert!(valid);
        assert!(json.contains("\"name\":\"crm\""), "{json}");
        assert!(json.contains("\"hooks\":[\"crm__audit\"]"), "{json}");
        assert!(json.contains("\"skills\":[\"crm-triage\"]"), "{json}");
    }
}
