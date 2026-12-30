//! Named worker agents: briefs the session runs turns under (F6).
//!
//! An agent is a markdown asset: the file stem names it, the body
//! briefs it. Discovery mirrors the command contributions —
//! `.wisp-chat/agents/` under the project root, missing directories
//! silently empty — and the asset crate's index carries
//! name/description/body. Selection validates: the name must ride
//! a turn marker (`[a-z0-9-_]{1,32}`), and the brief must be
//! non-empty and within cap, because the marker is 128 bytes and
//! the brief eats the model's window.

use commands::CommandIndex;
use std::collections::BTreeSet;

/// Largest agent brief read: briefs ride every turn's request, so
/// an unbounded one would eat the model's window before history
/// gets a byte. Over-cap files stay listed but unselectable, with
/// the reason named — never silently dropped, never truncated
/// (a cropped brief is different instructions).
pub const MAX_AGENT_BRIEF_BYTES: usize = 8 << 10;

/// Largest specialist declaration description: one line the parent
/// reads to choose a delegate (`docs/design/subagent-specialists-v0.md`).
pub const MAX_SPECIALIST_DESCRIPTION_BYTES: usize = 512;

/// A declared subagent specialist: the `@specialist` header of an
/// agent asset (`docs/design/subagent-specialists-v0.md`). The child
/// is a fresh worker session that inherits nothing from the parent:
/// its own description, optional model, optional exact tool allowlist,
/// optional skill list, and optional instructions body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpecialistDef {
    /// One line the parent model reads to pick this delegate.
    pub description: String,
    /// Optional `<provider>/<model>` the child runs under.
    pub model: Option<String>,
    /// Optional exact tool allowlist; `Some(empty)` disables tools.
    pub tools: Option<BTreeSet<String>>,
    /// Optional skill allowlist restricting the child's skill catalog.
    pub skills: Option<BTreeSet<String>>,
    /// Optional instructions body, prepended as the child's first
    /// system message.
    pub instructions: String,
}

/// One named worker: what `/agents` lists and turns run under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentDef {
    /// The file stem, as discovered (selection lowercases).
    pub name: String,
    /// One line for the listing.
    pub description: String,
    /// The brief, prepended as the turn's first system message.
    pub brief: String,
    /// An optional exact-name tool allowlist from the asset header.
    pub tools: Result<Option<BTreeSet<String>>, String>,
    /// A remote declaration, when this asset is a `> @remote:` header-only
    /// file instead of a local brief. `Some(Err(_))` keeps an invalid
    /// declaration listed with its reason and never selectable or callable.
    pub remote: Option<Result<crate::remote_agents::RemoteAgent, String>>,
    /// A subagent specialist declaration (`> @specialist: {...}`).
    /// `Some(Err(_))` keeps an invalid declaration listed with its
    /// reason and never callable.
    pub specialist: Option<Result<SpecialistDef, String>>,
    /// Set when two asset files map to the same case-insensitive name;
    /// the declaration refuses until one is removed.
    pub duplicate: bool,
}

fn discover_remote_assets(
    scope: &std::path::Path,
    prefix: &str,
) -> std::collections::BTreeMap<String, (String, Result<crate::remote_agents::RemoteAgent, String>)>
{
    let mut found = std::collections::BTreeMap::new();
    let Ok(entries) = std::fs::read_dir(scope) else {
        return found;
    };
    let mut files = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else {
            continue;
        };
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_file() {
            continue;
        }
        let path = entry.path();
        if path.extension().and_then(|extension| extension.to_str()) != Some("md") {
            continue;
        }
        files.push(path);
    }
    files.sort();
    for path in files {
        let Some(stem) = path.file_stem().and_then(|value| value.to_str()) else {
            continue;
        };
        let Ok(file) = std::fs::File::open(&path) else {
            continue;
        };
        use std::io::Read as _;
        let mut bytes = Vec::new();
        if file
            .take(crate::remote_agents::MAX_ASSET_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .is_err()
        {
            continue;
        }
        let oversized = bytes.len() > crate::remote_agents::MAX_ASSET_BYTES;
        let probe = String::from_utf8_lossy(&bytes);
        if !crate::remote_agents::is_remote_declaration(&probe) {
            continue;
        }
        let mounted = format!("{prefix}{stem}");
        let result = if oversized {
            Err(format!(
                "remote agent `{mounted}`: declaration exceeds {} bytes",
                crate::remote_agents::MAX_ASSET_BYTES
            ))
        } else {
            match String::from_utf8(bytes) {
                Ok(text) => crate::remote_agents::parse_remote_asset(&mounted, &text),
                Err(_) => Err(format!(
                    "remote agent `{mounted}`: declaration is not UTF-8"
                )),
            }
        };
        found.insert(stem.to_lowercase(), (mounted, result));
    }
    found
}

/// Discovers the project's agents: `.wisp-chat/agents/` (or an explicit
/// `WISP_CHAT_AGENTS_DIR`) plus extension-mounted agents under their
/// `<extension>__` prefixes. Shared by sessions and the delegation tool
/// so both resolve the same declarations.
pub fn project_agent_index(project_dir: &std::path::Path) -> AgentIndex {
    let mut index = if let Ok(custom) = std::env::var("WISP_CHAT_AGENTS_DIR") {
        AgentIndex::from_directory(std::path::Path::new(&custom))
    } else {
        let scope = project_dir.join(".wisp-chat").join("agents");
        AgentIndex::from_directory(&scope)
    };
    for extension in crate::extensions::discover(project_dir).extensions {
        let mounted = AgentIndex::from_directory_prefixed(
            &extension.root.join("agents"),
            &format!("{}__", extension.name),
        );
        index.merge_new(mounted);
    }
    index
}

/// Discovered agents by lowercase name.
#[derive(Debug, Default)]
pub struct AgentIndex {
    defs: std::collections::BTreeMap<String, AgentDef>,
    duplicates: std::collections::BTreeSet<String>,
}

impl AgentIndex {
    /// Discover one explicit directory. Missing directories are
    /// silently empty, like the command contributions: discovery
    /// is a startup enhancement, not a precondition.
    pub fn from_directory(scope: &std::path::Path) -> Self {
        Self::from_directory_prefixed(scope, "")
    }

    /// Discover one explicit directory and mount every name under
    /// `prefix` (extension bundles use `<extension>__`).
    pub fn from_directory_prefixed(scope: &std::path::Path, prefix: &str) -> Self {
        let report = match CommandIndex::discover(&[scope]) {
            Ok(report) => report,
            Err(_) => return Self::default(),
        };
        let mut defs: std::collections::BTreeMap<String, AgentDef> =
            std::collections::BTreeMap::new();
        let mut duplicates = std::collections::BTreeSet::new();
        let remotes = discover_remote_assets(scope, prefix);
        for name in report.index.names() {
            if remotes.contains_key(&name.to_lowercase()) {
                continue;
            }
            let Some(asset) = report.index.get(name) else {
                continue;
            };
            let mut tools = Ok(None);
            let mut specialist_header: Option<String> = None;
            let mut specialist_error: Option<String> = None;
            let mut description = Vec::new();
            for line in asset.description.split('\n') {
                if let Some(names) = line.strip_prefix("@tools:") {
                    if !matches!(&tools, Ok(None)) {
                        tools = Err("repeat @tools header".to_string());
                        continue;
                    }
                    tools = parse_tool_allowlist(names).map(Some);
                } else if let Some(declaration) = line.strip_prefix("@specialist:") {
                    if specialist_header.is_some() || specialist_error.is_some() {
                        specialist_error = Some("repeat @specialist header".to_string());
                        continue;
                    }
                    specialist_header = Some(declaration.to_string());
                } else {
                    description.push(line);
                }
            }
            let key = format!("{prefix}{}", name.to_lowercase());
            let mounted = format!("{prefix}{name}");
            let mut specialist = None;
            if specialist_header.is_some() || specialist_error.is_some() {
                let parsed = match (&specialist_header, &specialist_error) {
                    (_, Some(error)) => Err(format!("specialist `{mounted}`: {error}")),
                    (Some(header), None) => parse_specialist(&mounted, header, &asset.body),
                    (None, None) => unreachable!("guarded by the branch"),
                };
                if !matches!(&tools, Ok(None)) {
                    let error =
                        format!("specialist `{mounted}`: declare tools in @specialist, not @tools");
                    specialist = Some(Err(match parsed {
                        Ok(_) => error,
                        Err(existing) => format!("{existing}; {error}"),
                    }));
                } else {
                    specialist = Some(parsed);
                }
            }
            let (description, tools, brief) = match &specialist {
                Some(Ok(def)) => (
                    def.description.clone(),
                    Ok(def.tools.clone()),
                    def.instructions.clone(),
                ),
                _ => (description.join("\n"), tools, asset.body.clone()),
            };
            let duplicate = defs.contains_key(&key);
            if duplicate {
                duplicates.insert(key.clone());
            }
            defs.insert(
                key,
                AgentDef {
                    name: mounted,
                    description,
                    brief,
                    tools,
                    remote: None,
                    specialist,
                    duplicate,
                },
            );
        }
        for collision in &report.collisions {
            let key = format!("{prefix}{}", collision.name.to_lowercase());
            duplicates.insert(key.clone());
            if let Some(entry) = defs.get_mut(&key) {
                entry.duplicate = true;
            }
        }
        for (name, _) in &report.identical_shadows {
            let key = format!("{prefix}{}", name.to_lowercase());
            duplicates.insert(key.clone());
            if let Some(entry) = defs.get_mut(&key) {
                entry.duplicate = true;
            }
        }
        for (lower, (stem, result)) in remotes {
            let (description, remote) = match result {
                Ok(remote) => (remote.description.clone(), Some(Ok(remote))),
                Err(error) => (String::new(), Some(Err(error))),
            };
            let key = format!("{prefix}{lower}");
            let duplicate = defs.contains_key(&key);
            if duplicate {
                duplicates.insert(key.clone());
            }
            defs.insert(
                key,
                AgentDef {
                    name: stem,
                    description,
                    brief: String::new(),
                    tools: Ok(None),
                    remote,
                    specialist: None,
                    duplicate,
                },
            );
        }
        Self { defs, duplicates }
    }

    /// Case-insensitive asset names declared more than once.
    pub fn duplicates(&self) -> &std::collections::BTreeSet<String> {
        &self.duplicates
    }

    /// Adds every agent from `other` whose name is not already present,
    /// returning the names that collided. Existing entries win.
    pub fn merge_new(&mut self, other: AgentIndex) -> Vec<String> {
        let mut collisions = Vec::new();
        for (key, def) in other.defs {
            match self.defs.entry(key) {
                std::collections::btree_map::Entry::Occupied(mut kept) => {
                    collisions.push(def.name);
                    kept.get_mut().duplicate = true;
                    self.duplicates.insert(kept.key().clone());
                }
                std::collections::btree_map::Entry::Vacant(slot) => {
                    slot.insert(def);
                }
            }
        }
        for duplicate in other.duplicates {
            self.duplicates.insert(duplicate);
        }
        collisions
    }

    /// An agent by name, case-insensitively. `None` means unknown —
    /// the caller refuses before anything runs.
    pub fn get(&self, name: &str) -> Option<&AgentDef> {
        self.defs.get(&name.to_lowercase())
    }

    /// Every discovered agent, sorted by name.
    pub fn list(&self) -> Vec<&AgentDef> {
        self.defs.values().collect()
    }

    /// Whether the definition may run: the name must ride a turn
    /// marker, and the brief must be non-empty and within cap.
    pub fn validate(def: &AgentDef) -> Result<(), String> {
        if def.duplicate {
            return Err(format!(
                "agent `{}`: duplicate declaration (names are case-insensitive)",
                def.name
            ));
        }
        if let Some(specialist) = &def.specialist {
            let specialist = match specialist {
                Ok(specialist) => specialist,
                Err(error) => return Err(error.clone()),
            };
            let name = def.name.to_lowercase();
            if name.is_empty()
                || name.len() > 32
                || !name.bytes().all(|byte| {
                    byte.is_ascii_lowercase()
                        || byte.is_ascii_digit()
                        || byte == b'-'
                        || byte == b'_'
                })
            {
                return Err(format!(
                    "specialist `{}`: names use [a-z0-9-_]{{1,32}}",
                    def.name
                ));
            }
            if def.remote.is_some() {
                return Err(format!(
                    "specialist `{}`: a declaration cannot be both @specialist and @remote",
                    def.name
                ));
            }
            return validate_specialist_fields(&def.name, specialist);
        }
        if let Some(remote) = &def.remote {
            let remote = match remote {
                Ok(remote) => remote,
                Err(error) => return Err(error.clone()),
            };
            crate::remote_agents::validate_remote_agent(&def.name, remote)?;
            if !def.brief.trim().is_empty() {
                return Err(format!(
                    "agent `{}`: remote agents have no local brief",
                    def.name
                ));
            }
            if !matches!(&def.tools, Ok(None)) {
                return Err(format!(
                    "agent `{}`: remote agents cannot declare @tools",
                    def.name
                ));
            }
            return Ok(());
        }
        let name = def.name.to_lowercase();
        if name.is_empty()
            || name.len() > 32
            || !name.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-' || byte == b'_'
            })
        {
            return Err(format!(
                "agent `{}`: names ride turn markers as [a-z0-9-_]{{1,32}}",
                def.name
            ));
        }
        if def.brief.trim().is_empty() {
            return Err(format!("agent `{}`: the brief is empty", def.name));
        }
        if def.brief.len() > MAX_AGENT_BRIEF_BYTES {
            return Err(format!(
                "agent `{}`: brief is {} bytes, over the {MAX_AGENT_BRIEF_BYTES}-byte cap",
                def.name,
                def.brief.len()
            ));
        }
        def.tools
            .as_ref()
            .map(|_| ())
            .map_err(|error| format!("agent `{}`: {error}", def.name))
    }
}

fn parse_tool_allowlist(text: &str) -> Result<BTreeSet<String>, String> {
    let Ok(provider::JVal::Arr(entries)) = provider::parse_json(text.as_bytes()) else {
        return Err("@tools takes a JSON array of exact tool names".to_string());
    };
    tool_allowlist_from_entries(&entries, "@tools header")
}

fn tool_allowlist_from_entries(
    entries: &[provider::JVal],
    origin: &str,
) -> Result<BTreeSet<String>, String> {
    let mut tools = BTreeSet::new();
    for entry in entries {
        let provider::JVal::Str(name) = entry else {
            return Err(format!("{origin} entries must be strings"));
        };
        if !corelib::ids::is_valid_id_syntax(name) {
            return Err(format!("invalid tool name {name:?} in {origin}"));
        }
        if !tools.insert(name.clone()) {
            return Err(format!("duplicate tool name {name:?} in {origin}"));
        }
    }
    Ok(tools)
}

fn valid_short_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-' || byte == b'_'
        })
}

fn validate_specialist_model(name: &str, raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let Some((provider, model)) = trimmed.split_once('/') else {
        return Err(format!(
            "specialist `{name}`: model must be <provider>/<model>, got {raw:?}"
        ));
    };
    let Some(provider) = config::credentials::normalize_provider(provider) else {
        return Err(format!(
            "specialist `{name}`: unknown provider {provider:?} in model {raw:?}"
        ));
    };
    if provider.is_empty() || model.is_empty() || model.contains('/') {
        return Err(format!(
            "specialist `{name}`: model must be <provider>/<model>, got {raw:?}"
        ));
    }
    let Some(model) = crate::web_state::validate_model_id(model) else {
        return Err(format!(
            "specialist `{name}`: invalid model id {model:?} in model {raw:?}"
        ));
    };
    Ok(format!("{provider}/{model}"))
}

fn validate_specialist_fields(name: &str, specialist: &SpecialistDef) -> Result<(), String> {
    let description = specialist.description.trim();
    if description.is_empty() {
        return Err(format!("specialist `{name}`: description is required"));
    }
    if description.len() > MAX_SPECIALIST_DESCRIPTION_BYTES {
        return Err(format!(
            "specialist `{name}`: description is {} bytes, over the {MAX_SPECIALIST_DESCRIPTION_BYTES}-byte cap",
            description.len()
        ));
    }
    if description.contains('\n') || description.contains('\r') {
        return Err(format!("specialist `{name}`: description must be one line"));
    }
    if let Some(model) = &specialist.model {
        validate_specialist_model(name, model)?;
    }
    if let Some(tools) = &specialist.tools {
        for tool in tools {
            if !corelib::ids::is_valid_id_syntax(tool) {
                return Err(format!("specialist `{name}`: invalid tool name {tool:?}"));
            }
        }
    }
    if let Some(skills) = &specialist.skills {
        for skill in skills {
            if !valid_short_name(skill) {
                return Err(format!(
                    "specialist `{name}`: skill names use [a-z0-9-_]{{1,32}}, got {skill:?}"
                ));
            }
        }
    }
    if specialist.instructions.len() > MAX_AGENT_BRIEF_BYTES {
        return Err(format!(
            "specialist `{name}`: instructions are {} bytes, over the {MAX_AGENT_BRIEF_BYTES}-byte cap",
            specialist.instructions.len()
        ));
    }
    Ok(())
}

/// Parses one `> @specialist: {...}` header against its instructions
/// body. Every refusal names the field and the reason; nothing is
/// silently dropped.
pub fn parse_specialist(
    name: &str,
    header: &str,
    instructions: &str,
) -> Result<SpecialistDef, String> {
    let value = provider::parse_json(header.as_bytes())
        .map_err(|_| format!("specialist `{name}`: @specialist takes a JSON object"))?;
    let provider::JVal::Obj(pairs) = value else {
        return Err(format!(
            "specialist `{name}`: @specialist takes a JSON object"
        ));
    };
    let mut seen = BTreeSet::new();
    let mut description: Option<String> = None;
    let mut model: Option<String> = None;
    let mut tools: Option<BTreeSet<String>> = None;
    let mut skills: Option<BTreeSet<String>> = None;
    for (key, value) in pairs {
        if !seen.insert(key.clone()) {
            return Err(format!(
                "specialist `{name}`: duplicate field `{key}` in @specialist"
            ));
        }
        match key.as_str() {
            "description" => match value {
                provider::JVal::Str(text) => {
                    if text.trim().is_empty() {
                        return Err(format!(
                            "specialist `{name}`: description is required"
                        ));
                    }
                    description = Some(text);
                }
                _ => {
                    return Err(format!(
                        "specialist `{name}`: description must be a string"
                    ))
                }
            },
            "model" => match value {
                provider::JVal::Str(text) => {
                    model = Some(validate_specialist_model(name, &text)?);
                }
                _ => {
                    return Err(format!(
                        "specialist `{name}`: model must be a <provider>/<model> string"
                    ))
                }
            },
            "tools" => match value {
                provider::JVal::Arr(entries) => {
                    tools = Some(tool_allowlist_from_entries(
                        &entries,
                        &format!("specialist `{name}` tools"),
                    )?);
                }
                _ => {
                    return Err(format!(
                        "specialist `{name}`: tools must be a JSON array of exact tool names"
                    ))
                }
            },
            "skills" => match value {
                provider::JVal::Arr(entries) => {
                    let mut set = BTreeSet::new();
                    for entry in entries {
                        let provider::JVal::Str(skill) = entry else {
                            return Err(format!(
                                "specialist `{name}`: skills entries must be strings"
                            ));
                        };
                        if !valid_short_name(&skill) {
                            return Err(format!(
                                "specialist `{name}`: skill names use [a-z0-9-_]{{1,32}}, got {skill:?}"
                            ));
                        }
                        if !set.insert(skill) {
                            return Err(format!(
                                "specialist `{name}`: duplicate skill name in skills"
                            ));
                        }
                    }
                    skills = Some(set);
                }
                _ => {
                    return Err(format!(
                        "specialist `{name}`: skills must be a JSON array of skill names"
                    ))
                }
            },
            other => {
                return Err(format!(
                    "specialist `{name}`: unknown field `{other}` in @specialist (allowed: description, model, tools, skills)"
                ))
            }
        }
    }
    let description =
        description.ok_or_else(|| format!("specialist `{name}`: description is required"))?;
    let specialist = SpecialistDef {
        description,
        model,
        tools,
        skills,
        instructions: instructions.to_string(),
    };
    validate_specialist_fields(name, &specialist)?;
    Ok(specialist)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_agent(dir: &std::path::Path, name: &str, body: &str) {
        std::fs::create_dir_all(dir).expect("agents dir creates");
        std::fs::write(dir.join(format!("{name}.md")), body).expect("agent writes");
    }

    /// Discovery finds files, lowercases names, and misses nothing
    /// silently: missing directories are empty, not errors.
    #[test]
    fn discovery_finds_agents_and_missing_dirs_are_empty() {
        let root = testsupport::scratch::scratch("wisp-agents-discover");
        let path = root.as_path().to_path_buf();
        let empty = AgentIndex::from_directory(&path.join("agents"));
        assert!(empty.list().is_empty(), "no directory, no agents");
        write_agent(
            &path.join("agents"),
            "reviewer",
            "# reviewer\n> Reviews diffs with suspicion.\n---\nRead diffs with suspicion.\n",
        );
        let index = AgentIndex::from_directory(&path.join("agents"));
        let found = index.get("Reviewer").expect("case-insensitive lookup");
        assert_eq!(found.name, "reviewer");
        assert!(
            found.brief.contains("suspicion"),
            "the body briefs: {:?}",
            found.brief
        );
        assert!(index.get("stranger").is_none(), "unknown names miss");
    }

    #[test]
    fn profiles_require_a_single_json_array_of_unique_tool_names() {
        let allowed = parse_tool_allowlist(r#"["tool/edit","tool name"]"#).unwrap();
        assert!(allowed.contains("tool name") && allowed.contains("tool/edit"));
        assert!(parse_tool_allowlist("[]").unwrap().is_empty());
        for malformed in ["", "null", "[1]", r#"["tool/edit","tool/edit"]"#, r#"[""]"#] {
            assert!(parse_tool_allowlist(malformed).is_err(), "{malformed}");
        }
        let dir = testsupport::scratch::scratch("wisp-agents-profile");
        write_agent(
            dir.as_path(),
            "twice",
            "# twice\n> @tools: []\n> @tools: []\n---\nInspect.",
        );
        let source = AgentIndex::from_directory(dir.as_path());
        let definition = source.get("twice").unwrap();
        assert!(AgentIndex::validate(definition)
            .unwrap_err()
            .contains("repeat @tools"),);
    }

    /// Selection rules refuse loudly: bad names, empty briefs, and
    /// over-cap briefs each name their reason.
    #[test]
    fn selection_rules_refuse_loudly() {
        let good = AgentDef {
            name: "reviewer-2_x".to_string(),
            description: String::new(),
            brief: "Read.".to_string(),
            tools: Ok(None),
            remote: None,
            specialist: None,
            duplicate: false,
        };
        assert!(AgentIndex::validate(&good).is_ok());
        for (name, brief, reason) in [
            ("Has Caps", "Read.", "turn markers"),
            ("has space", "Read.", "turn markers"),
            ("", "Read.", "turn markers"),
            ("reviewer", "   \n  ", "empty"),
        ] {
            let def = AgentDef {
                name: name.to_string(),
                description: String::new(),
                brief: brief.to_string(),
                tools: Ok(None),
                remote: None,
                specialist: None,
                duplicate: false,
            };
            let error = AgentIndex::validate(&def).expect_err("refused");
            assert!(error.contains(reason), "{name:?} names {reason}: {error}");
        }
        let big = AgentDef {
            name: "reviewer".to_string(),
            description: String::new(),
            brief: "x".repeat(MAX_AGENT_BRIEF_BYTES + 1),
            tools: Ok(None),
            remote: None,
            specialist: None,
            duplicate: false,
        };
        let error = AgentIndex::validate(&big).expect_err("refused");
        assert!(error.contains("over the"), "the cap is named: {error}");
    }

    fn write_specialist(dir: &std::path::Path, file: &str, header: &str, instructions: &str) {
        std::fs::create_dir_all(dir).expect("agents dir creates");
        std::fs::write(
            dir.join(format!("{file}.md")),
            format!("# {file}\n> @specialist: {header}\n---\n{instructions}"),
        )
        .expect("specialist writes");
    }

    #[test]
    fn specialists_require_a_description_and_validate_every_field() {
        let good = parse_specialist(
            "researcher",
            r#"{"description":"Investigate ambiguous questions.","model":"anthropic/claude-sonnet-4-5","tools":["tool/search","tool/edit"],"skills":["pdf"]}"#,
            "Be careful.",
        )
        .expect("a full declaration parses");
        assert_eq!(good.description, "Investigate ambiguous questions.");
        assert_eq!(good.model.as_deref(), Some("anthropic/claude-sonnet-4-5"));
        assert!(good
            .tools
            .as_ref()
            .is_some_and(|tools| tools.contains("tool/search") && tools.len() == 2));
        assert!(good
            .skills
            .as_ref()
            .is_some_and(|skills| skills.contains("pdf")));
        assert_eq!(good.instructions, "Be careful.");

        for (header, reason) in [
            (
                r#"{"model":"anthropic/claude-sonnet-4-5"}"#,
                "description is required",
            ),
            (r#"{"description":"   "}"#, "description is required"),
            (r#"{"description":"ok","model":"no-slash"}"#, "provider"),
            (r#"{"description":"ok","model":"/model"}"#, "provider"),
            (
                r#"{"description":"ok","model":"anthropic/"}"#,
                "<provider>/<model>",
            ),
            (
                r#"{"description":"ok","model":"bad provider/m"}"#,
                "unknown provider",
            ),
            (
                r#"{"description":"ok","model":"anthropic/has space"}"#,
                "invalid model id",
            ),
            (r#"{"description":"ok","model":5}"#, "model must be"),
            (r#"{"description":"ok","extra":true}"#, "unknown field"),
            (
                r#"{"description":"ok","description":"twice"}"#,
                "duplicate field",
            ),
            (
                r#"{"description":"ok","tools":"tool/search"}"#,
                "tools must be",
            ),
            (
                r#"{"description":"ok","tools":["tool/search","tool/search"]}"#,
                "duplicate tool",
            ),
            (
                r#"{"description":"ok","skills":["Has Caps"]}"#,
                "skill names",
            ),
            (r#"{"description":"ok","skills":[1]}"#, "skills entries"),
            (
                r#"{"description":"ok","skills":["pdf","pdf"]}"#,
                "duplicate skill",
            ),
            ("[]", "JSON object"),
            ("not json", "JSON object"),
        ] {
            let error = parse_specialist("researcher", header, "Body.").expect_err("refused");
            assert!(error.contains(reason), "{header} names {reason}: {error}");
        }
        let oversize = "x".repeat(MAX_AGENT_BRIEF_BYTES + 1);
        let error = parse_specialist("researcher", r#"{"description":"ok"}"#, &oversize)
            .expect_err("over-cap instructions refused");
        assert!(error.contains("over the"), "{error}");
        let long_description = format!(
            r#"{{"description":"{}"}}"#,
            "y".repeat(MAX_SPECIALIST_DESCRIPTION_BYTES + 1)
        );
        assert!(parse_specialist("researcher", &long_description, "")
            .expect_err("over-cap description refused")
            .contains("over the"));
    }

    #[test]
    fn specialist_discovery_keeps_invalid_declarations_listed_with_reasons() {
        let dir = testsupport::scratch::scratch("wisp-specialists-discovery");
        let scope = dir.as_path().join("agents");
        write_specialist(
            &scope,
            "researcher",
            r#"{"description":"Investigate ambiguous questions.","tools":["tool/search"]}"#,
            "Read before you answer.",
        );
        write_specialist(&scope, "broken", r#"{"model":"openai/gpt-x"}"#, "Body.");
        let index = AgentIndex::from_directory(&scope);
        let good = index.get("researcher").expect("specialist discovered");
        AgentIndex::validate(good).expect("valid declaration validates");
        let specialist = good
            .specialist
            .as_ref()
            .expect("declaration recorded")
            .as_ref()
            .expect("declaration parses");
        assert_eq!(specialist.description, "Investigate ambiguous questions.");
        assert_eq!(good.brief, "Read before you answer.");
        let broken = index.get("broken").expect("invalid listed");
        let error = AgentIndex::validate(broken).expect_err("invalid refused");
        assert!(error.contains("description is required"), "{error}");

        // `@tools:` and `@specialist` in one file refuse: tools live in the
        // declaration, and a declaration has one description.
        write_agent(
            &scope,
            "conflict",
            "# conflict\n> @specialist: {\"description\":\"ok\"}\n> @tools: []\n---\nBody.\n",
        );
        let conflict = AgentIndex::from_directory(&scope);
        let error = AgentIndex::validate(conflict.get("conflict").expect("listed"))
            .expect_err("tools conflict refused");
        assert!(error.contains("declare tools in @specialist"), "{error}");
    }

    #[test]
    fn duplicate_specialist_names_are_refused() {
        let first = testsupport::scratch::scratch("wisp-specialists-duplicate-a");
        let second = testsupport::scratch::scratch("wisp-specialists-duplicate-b");
        write_specialist(
            &first.as_path().join("agents"),
            "researcher",
            r#"{"description":"first"}"#,
            "One.",
        );
        write_specialist(
            &second.as_path().join("agents"),
            "researcher",
            r#"{"description":"second"}"#,
            "Two.",
        );
        let mut index = AgentIndex::from_directory(&first.as_path().join("agents"));
        let collisions =
            index.merge_new(AgentIndex::from_directory(&second.as_path().join("agents")));
        assert_eq!(collisions, vec!["researcher".to_string()]);
        assert!(
            index.duplicates().contains("researcher"),
            "the collision is recorded: {:?}",
            index.duplicates()
        );
        let error = AgentIndex::validate(index.get("researcher").expect("listed"))
            .expect_err("duplicate refused");
        assert!(error.contains("duplicate declaration"), "{error}");
    }
}
