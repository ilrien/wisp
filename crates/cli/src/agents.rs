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

/// Discovered agents by lowercase name.
#[derive(Debug, Default)]
pub struct AgentIndex {
    defs: std::collections::BTreeMap<String, AgentDef>,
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
        let mut defs = std::collections::BTreeMap::new();
        let remotes = discover_remote_assets(scope, prefix);
        for name in report.index.names() {
            if remotes.contains_key(&name.to_lowercase()) {
                continue;
            }
            let Some(asset) = report.index.get(name) else {
                continue;
            };
            let mut tools = Ok(None);
            let mut description = Vec::new();
            for line in asset.description.split('\n') {
                if let Some(names) = line.strip_prefix("@tools:") {
                    if !matches!(&tools, Ok(None)) {
                        tools = Err("repeat @tools header".to_string());
                        continue;
                    }
                    tools = parse_tool_allowlist(names).map(Some);
                } else {
                    description.push(line);
                }
            }
            defs.insert(
                format!("{prefix}{}", name.to_lowercase()),
                AgentDef {
                    name: format!("{prefix}{name}"),
                    description: description.join("\n"),
                    brief: asset.body.clone(),
                    tools,
                    remote: None,
                },
            );
        }
        for (lower, (stem, result)) in remotes {
            let (description, remote) = match result {
                Ok(remote) => (remote.description.clone(), Some(Ok(remote))),
                Err(error) => (String::new(), Some(Err(error))),
            };
            defs.insert(
                format!("{prefix}{lower}"),
                AgentDef {
                    name: stem,
                    description,
                    brief: String::new(),
                    tools: Ok(None),
                    remote,
                },
            );
        }
        Self { defs }
    }

    /// Adds every agent from `other` whose name is not already present,
    /// returning the names that collided. Existing entries win.
    pub fn merge_new(&mut self, other: AgentIndex) -> Vec<String> {
        let mut collisions = Vec::new();
        for (key, def) in other.defs {
            match self.defs.entry(key) {
                std::collections::btree_map::Entry::Occupied(_) => collisions.push(def.name),
                std::collections::btree_map::Entry::Vacant(slot) => {
                    slot.insert(def);
                }
            }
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
    let mut tools = BTreeSet::new();
    for entry in entries {
        let provider::JVal::Str(name) = entry else {
            return Err("@tools entries must be strings".to_string());
        };
        if !corelib::ids::is_valid_id_syntax(&name) {
            return Err(format!("invalid tool name {name:?} in @tools header"));
        }
        if !tools.insert(name.clone()) {
            return Err(format!("duplicate tool name {name:?} in @tools header"));
        }
    }
    Ok(tools)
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
        };
        let error = AgentIndex::validate(&big).expect_err("refused");
        assert!(error.contains("over the"), "the cap is named: {error}");
    }
}
