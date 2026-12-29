//! Reserved `eve__*` catalog tools (`docs/design/catalog-tools-v0.md`).
//!
//! Core host tools owned by `eve-host`: `eve__search`, `eve__tool`,
//! `eve__skill`, `eve__task_wait`, and `eve__task_cancel`. They run in
//! the host with the session's ambient user authority; approval gating
//! authorizes every call but does not confine it. `eve__tool` resolves
//! to the target before admission so approvals, hooks, journal frames,
//! and shaping see the target's own name. Loading a skill returns its
//! instructions as text and never executes a skill file.

use hooks::{TaskError, TaskId, TaskLimits, TaskManager, TaskReport};
use pluginapi::approval::{
    is_reserved_eve_name, OffloadContent, ParamField, ParamKind, ParamSchema, ToolCatalog,
    ToolDescriptor, ToolShaping,
};
use provider::{esc, parse_json, JVal};
use skills::SkillCatalog;
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

/// The `eve__search` catalog tool.
pub(crate) const EVE_SEARCH_TOOL: &str = "eve__search";
/// The `eve__tool` catalog tool.
pub(crate) const EVE_TOOL_TOOL: &str = "eve__tool";
/// The `eve__skill` catalog tool.
pub(crate) const EVE_SKILL_TOOL: &str = "eve__skill";
/// The `eve__task_wait` catalog tool.
pub(crate) const EVE_TASK_WAIT_TOOL: &str = "eve__task_wait";
/// The `eve__task_cancel` catalog tool.
pub(crate) const EVE_TASK_CANCEL_TOOL: &str = "eve__task_cancel";

/// The catalog tool names shipped in this slice.
pub(crate) const CATALOG_TOOL_NAMES: [&str; 5] = [
    EVE_SEARCH_TOOL,
    EVE_TOOL_TOOL,
    EVE_SKILL_TOOL,
    EVE_TASK_WAIT_TOOL,
    EVE_TASK_CANCEL_TOOL,
];

/// Maximum `eve__search` query bytes.
pub(crate) const MAX_QUERY_BYTES: usize = 256;
/// Default `eve__search` result limit.
pub(crate) const DEFAULT_SEARCH_LIMIT: usize = 10;
/// Maximum `eve__search` result limit.
pub(crate) const MAX_SEARCH_LIMIT: usize = 50;
/// Maximum description bytes rendered per search entry.
pub(crate) const MAX_SEARCH_DESCRIPTION_BYTES: usize = 256;
/// Maximum signature bytes rendered per search entry.
pub(crate) const MAX_SIGNATURE_BYTES: usize = 512;
/// Maximum skill `SKILL.md` path bytes rendered per search entry.
pub(crate) const MAX_SEARCH_PATH_BYTES: usize = 512;
/// Maximum serialized `eve__search` result bytes (valid JSON).
pub(crate) const MAX_SEARCH_OUTPUT_BYTES: usize = 16 * 1024;
/// Maximum `eve__tool` target name bytes.
pub(crate) const MAX_TOOL_NAME_BYTES: usize = 128;
/// Maximum serialized `eve__tool` input bytes.
pub(crate) const MAX_TOOL_INPUT_BYTES: usize = 64 * 1024;
/// Maximum `eve__skill` name bytes.
pub(crate) const MAX_SKILL_NAME_BYTES: usize = 64;
/// Maximum skill instruction bytes returned by `eve__skill`.
pub(crate) const MAX_SKILL_OUTPUT_BYTES: usize = 16 * 1024;
/// Default `eve__task_wait` timeout seconds.
pub(crate) const DEFAULT_TASK_WAIT_SECONDS: u64 = 30;
/// Maximum `eve__task_wait` timeout seconds.
pub(crate) const MAX_TASK_WAIT_SECONDS: u64 = 600;
/// Maximum error bytes rendered per delayed task report.
pub(crate) const MAX_TASK_REPORT_ERROR_BYTES: usize = 256;
/// Initial per-report output budget for `eve__task_wait`.
pub(crate) const MAX_TASK_REPORT_OUTPUT_BYTES: usize = 16 * 1024;
/// Maximum serialized `eve__task_wait` output bytes.
pub(crate) const MAX_TASK_WAIT_OUTPUT_BYTES: usize = 224 * 1024;
/// Poll interval while `eve__task_wait` waits for a report.
pub(crate) const TASK_WAIT_POLL_MILLIS: u64 = 10;

const FILLER_WORDS: [&str; 12] = [
    "a", "an", "the", "of", "to", "in", "on", "for", "and", "or", "is", "it",
];

/// Session-scoped state shared by the chat session and its executor:
/// the current full catalog snapshot, denied names, discovered skills,
/// and the session's background task manager.
#[derive(Debug)]
pub(crate) struct CatalogToolsState {
    pub(crate) skills: SkillCatalog,
    pub(crate) catalog: ToolCatalog,
    pub(crate) denied: BTreeSet<String>,
    /// Set by a delegated specialist's own `skills` allowlist: when
    /// present, only these skills are searchable or loadable.
    pub(crate) allowed_skills: Option<BTreeSet<String>>,
    pub(crate) skills_root: PathBuf,
    pub(crate) tasks: TaskManager,
}

/// Shared ownership between the session and its executor.
pub(crate) type SharedCatalogTools = Rc<RefCell<CatalogToolsState>>;

fn skills_root(project_dir: &Path) -> PathBuf {
    project_dir.join(".wisp-chat").join("skills")
}

impl CatalogToolsState {
    pub(crate) fn new(project_dir: &Path, owner: &str) -> Self {
        Self {
            skills: SkillCatalog::default(),
            catalog: ToolCatalog::default(),
            denied: BTreeSet::new(),
            allowed_skills: None,
            skills_root: skills_root(project_dir),
            tasks: TaskManager::new(owner, TaskLimits::default())
                .expect("session id satisfies the task manager owner label"),
        }
    }

    /// Discovers skills under `<project_dir>/.wisp-chat/skills` with the
    /// same rules the `wisp skills` commands use. Returns one notice when
    /// the skill layer is disabled or skipped files, never a startup
    /// failure. Project trust `never` disables skills entirely.
    pub(crate) fn refresh_skills(
        &mut self,
        project_dir: &Path,
        trust: Option<config::trust::Trust>,
    ) -> Option<String> {
        self.skills_root = skills_root(project_dir);
        if trust == Some(config::trust::Trust::Never) {
            self.skills = SkillCatalog::default();
            return self.skills_root.is_dir().then(|| {
                "skills disabled: project untrusted (/trust always to load them)".to_string()
            });
        }
        let mut skipped = 0usize;
        if self.skills_root.is_dir() {
            match SkillCatalog::discover(&[self.skills_root.as_path()]) {
                Ok(report) => {
                    self.skills = report.index;
                    skipped += report.malformed.len() + report.collisions.len();
                }
                Err(error) => {
                    self.skills = SkillCatalog::default();
                    return Some(format!("skills disabled: {error}"));
                }
            }
        } else {
            self.skills = SkillCatalog::default();
        }
        for extension in crate::extensions::discover(project_dir).extensions {
            let (skills, errors) = crate::extensions::extension_skills(&extension);
            skipped += errors.len();
            for skill in skills {
                if self.skills.get(&skill.manifest.name).is_some() {
                    skipped += 1;
                    continue;
                }
                self.skills.insert_skill(skill);
            }
        }
        skipped.gt(&0).then(|| {
            format!("skills: {skipped} skill file(s) skipped (run `wisp skills list` for details)")
        })
    }
}

/// Builds the inert test state used by executor fixtures.
#[cfg(test)]
pub(crate) fn inert_for_tests(root: &Path) -> SharedCatalogTools {
    Rc::new(RefCell::new(CatalogToolsState::new(root, "test")))
}

/// Host descriptors for the shipped catalog tools. `eve-host` owns them
/// and `authority::chat_catalog_with_builtins` adds them as core defaults.
pub(crate) fn host_descriptors() -> Vec<ToolDescriptor> {
    let offload = || Some(OffloadContent::default());
    vec![
        ToolDescriptor {
            name: EVE_SEARCH_TOOL.to_string(),
            description: "search the session tool and skill catalog: query is required and must contain a word, limit is 1-50 (default 10); returns JSON with results (tool entries carry tool, description, signature; skill entries carry skill, description, path), searched and remaining; deferred tools are found here".to_string(),
            params: ParamSchema {
                required: vec![ParamField {
                    name: "query".to_string(),
                    kind: ParamKind::String,
                }],
                optional: vec![ParamField {
                    name: "limit".to_string(),
                    kind: ParamKind::Integer,
                }],
            },
            shaping: ToolShaping {
                offload: offload(),
                ..ToolShaping::default()
            },
        },
        ToolDescriptor {
            name: EVE_TOOL_TOOL.to_string(),
            description: "call a named catalog tool with its input JSON through the normal approval and admission path (never a bypass); name is required and cannot be a reserved eve__ tool; optional input is a JSON object (default {}); a skill name or unknown name fails with a reminder or the closest names".to_string(),
            params: ParamSchema {
                required: vec![ParamField {
                    name: "name".to_string(),
                    kind: ParamKind::String,
                }],
                optional: vec![ParamField {
                    name: "input".to_string(),
                    kind: ParamKind::Json,
                }],
            },
            shaping: ToolShaping::default(),
        },
        ToolDescriptor {
            name: EVE_SKILL_TOOL.to_string(),
            description: "load a skill's instructions on demand; name is required; returns the discovered skill body up to 16384 bytes (truncated with a marker), or an error with the closest skill names; loading never executes skill scripts".to_string(),
            params: ParamSchema {
                required: vec![ParamField {
                    name: "name".to_string(),
                    kind: ParamKind::String,
                }],
                optional: Vec::new(),
            },
            shaping: ToolShaping {
                offload: offload(),
                ..ToolShaping::default()
            },
        },
        ToolDescriptor {
            name: EVE_TASK_WAIT_TOOL.to_string(),
            description: "wait until a background task reports, the timeout expires, or nothing is running; timeoutSeconds is optional 1-600 (default 30); returns JSON with reports, active and timedOut; never stops a task".to_string(),
            params: ParamSchema {
                required: Vec::new(),
                optional: vec![ParamField {
                    name: "timeoutSeconds".to_string(),
                    kind: ParamKind::Integer,
                }],
            },
            shaping: ToolShaping {
                offload: offload(),
                ..ToolShaping::default()
            },
        },
        ToolDescriptor {
            name: EVE_TASK_CANCEL_TOOL.to_string(),
            description: "request cooperative cancellation of a running background task; taskId is required; returns JSON with cancelRequested and a note, or fails with UNKNOWN_TASK".to_string(),
            params: ParamSchema {
                required: vec![ParamField {
                    name: "taskId".to_string(),
                    kind: ParamKind::String,
                }],
                optional: Vec::new(),
            },
            shaping: ToolShaping::default(),
        },
    ]
}

fn bound_text(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    const ELLIPSIS: &str = "...";
    if max_bytes <= ELLIPSIS.len() {
        return ELLIPSIS[..max_bytes].to_string();
    }
    let mut end = max_bytes - ELLIPSIS.len();
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{}", &text[..end], ELLIPSIS)
}

fn type_word(kind: ParamKind) -> &'static str {
    match kind {
        ParamKind::String => "string",
        ParamKind::Integer => "integer",
        ParamKind::Number => "number",
        ParamKind::Boolean => "boolean",
        ParamKind::Json => "json",
    }
}

fn render_signature(descriptor: &ToolDescriptor) -> String {
    let mut params: Vec<String> = Vec::new();
    for field in &descriptor.params.required {
        params.push(format!("{}: {}", field.name, type_word(field.kind)));
    }
    for field in &descriptor.params.optional {
        params.push(format!("{}?: {}", field.name, type_word(field.kind)));
    }
    bound_text(
        &format!("{}({})", descriptor.name, params.join(", ")),
        MAX_SIGNATURE_BYTES,
    )
}

fn short_name(name: &str) -> &str {
    if let Some((_, tail)) = name.rsplit_once("__") {
        tail
    } else if let Some((_, tail)) = name.rsplit_once('/') {
        tail
    } else {
        name
    }
}

fn namespace(name: &str) -> &str {
    if let Some((head, _)) = name.split_once("__") {
        head
    } else if let Some((head, _)) = name.split_once('/') {
        head
    } else {
        name
    }
}

fn query_tokens(query: &str) -> Vec<String> {
    let words: Vec<String> = query
        .split(|character: char| !character.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(|word| word.to_ascii_lowercase())
        .collect();
    let significant: Vec<String> = words
        .iter()
        .filter(|word| word.len() > 1 && !FILLER_WORDS.contains(&word.as_str()))
        .cloned()
        .collect();
    if significant.is_empty() {
        words
    } else {
        significant
    }
}

fn match_tier(
    query: &str,
    tokens: &[String],
    name: &str,
    description: &str,
    extra: &str,
) -> Option<u8> {
    let query_lower = query.trim().to_ascii_lowercase();
    let name_lower = name.to_ascii_lowercase();
    let short_lower = short_name(name).to_ascii_lowercase();
    if name_lower == query_lower {
        return Some(1);
    }
    if short_lower == query_lower {
        return Some(2);
    }
    if namespace(name).to_ascii_lowercase() == query_lower {
        return Some(3);
    }
    if name_lower.starts_with(&query_lower) || short_lower.starts_with(&query_lower) {
        return Some(4);
    }
    let haystack = format!(
        "{name_lower} {short_lower} {} {}",
        description.to_ascii_lowercase(),
        extra.to_ascii_lowercase()
    );
    if tokens.iter().all(|token| haystack.contains(token.as_str())) {
        Some(5)
    } else {
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum HitKind {
    Tool,
    Skill,
}

#[derive(Debug)]
struct Hit {
    tier: u8,
    kind: HitKind,
    name: String,
    description: String,
    signature: Option<String>,
    path: Option<String>,
}

impl Hit {
    fn json(&self) -> String {
        match self.kind {
            HitKind::Tool => {
                let signature = match &self.signature {
                    Some(signature) => signature.as_str(),
                    None => "",
                };
                format!(
                    "{{\"tool\":{},\"description\":{},\"signature\":{}}}",
                    esc(&self.name),
                    esc(&self.description),
                    esc(signature)
                )
            }
            HitKind::Skill => match &self.path {
                Some(path) => format!(
                    "{{\"skill\":{},\"description\":{},\"path\":{}}}",
                    esc(&self.name),
                    esc(&self.description),
                    esc(path)
                ),
                None => format!(
                    "{{\"skill\":{},\"description\":{}}}",
                    esc(&self.name),
                    esc(&self.description)
                ),
            },
        }
    }
}

/// Parses and validates `eve__search` arguments: `query` required,
/// optional `limit` 1..=50 (default 10).
pub(crate) fn parse_search_args(args: &[u8]) -> Result<(String, usize), String> {
    let value = parse_json(args).map_err(|_| "eve__search requires a JSON object".to_string())?;
    let JVal::Obj(fields) = value else {
        return Err("eve__search requires a JSON object".to_string());
    };
    for (key, _) in &fields {
        if key != "query" && key != "limit" {
            return Err(format!("unknown field {key:?}"));
        }
    }
    let query = fields
        .iter()
        .rev()
        .find(|(key, _)| key == "query")
        .and_then(|(_, value)| value.as_str())
        .ok_or_else(|| "query must be a string".to_string())?;
    if query.trim().is_empty() {
        return Err("query must not be empty".to_string());
    }
    if query.len() > MAX_QUERY_BYTES {
        return Err(format!("query exceeds {MAX_QUERY_BYTES} bytes"));
    }
    if query.chars().any(char::is_control) {
        return Err("query contains a control character".to_string());
    }
    if !query
        .chars()
        .any(|character| character.is_ascii_alphanumeric())
    {
        return Err("query must contain a word".to_string());
    }
    let limit = match fields.iter().rev().find(|(key, _)| key == "limit") {
        None => DEFAULT_SEARCH_LIMIT,
        Some((_, value)) => {
            let raw = value.as_u64().ok_or_else(|| {
                format!("limit must be an integer between 1 and {MAX_SEARCH_LIMIT}")
            })?;
            if raw == 0 || raw > MAX_SEARCH_LIMIT as u64 {
                return Err(format!("limit must be between 1 and {MAX_SEARCH_LIMIT}"));
            }
            raw as usize
        }
    };
    Ok((query.trim().to_string(), limit))
}

/// Searches the catalog and discovered skills, returning bounded JSON.
/// `searched` counts every searchable entry; `remaining` counts matches
/// past the returned ones.
pub(crate) fn search_catalog(
    catalog: &ToolCatalog,
    skills: &SkillCatalog,
    allowed_skills: Option<&BTreeSet<String>>,
    denied: &BTreeSet<String>,
    query: &str,
    limit: usize,
) -> String {
    let tokens = query_tokens(query);
    let mut hits: Vec<Hit> = Vec::new();
    let mut searched = 0usize;
    for (name, entry) in catalog.iter() {
        if is_reserved_eve_name(name) || denied.contains(name) {
            continue;
        }
        searched += 1;
        let descriptor = &entry.descriptor;
        let signature = render_signature(descriptor);
        let params = descriptor
            .params
            .required
            .iter()
            .chain(descriptor.params.optional.iter())
            .map(|field| field.name.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        let extra = format!("{signature} {params}");
        if let Some(tier) = match_tier(query, &tokens, name, &descriptor.description, &extra) {
            hits.push(Hit {
                tier,
                kind: HitKind::Tool,
                name: name.clone(),
                description: bound_text(&descriptor.description, MAX_SEARCH_DESCRIPTION_BYTES),
                signature: Some(signature),
                path: None,
            });
        }
    }
    for (name, skill) in skills.iter() {
        if allowed_skills.is_some_and(|allowed| !allowed.contains(name)) {
            continue;
        }
        searched += 1;
        let description = skill.manifest.description.as_str();
        let path = skill.source.join(skills::SKILL_FILE);
        let path_text = path
            .to_str()
            .map(str::to_string)
            .filter(|text| text.len() <= MAX_SEARCH_PATH_BYTES);
        let extra = path_text.clone().unwrap_or_default();
        if let Some(tier) = match_tier(query, &tokens, name, description, &extra) {
            hits.push(Hit {
                tier,
                kind: HitKind::Skill,
                name: name.clone(),
                description: bound_text(description, MAX_SEARCH_DESCRIPTION_BYTES),
                signature: None,
                path: path_text,
            });
        }
    }
    hits.sort_by(|left, right| {
        (left.tier, left.name.as_str(), left.kind).cmp(&(
            right.tier,
            right.name.as_str(),
            right.kind,
        ))
    });
    let total = hits.len();
    let entries: Vec<String> = hits.iter().map(Hit::json).collect();
    let limit = limit.min(total);
    let mut chosen = 0usize;
    for k in (0..=limit).rev() {
        let mut len = "{\"results\":[".len()
            + "],\"searched\":".len()
            + searched.to_string().len()
            + ",\"remaining\":".len()
            + (total - k).to_string().len()
            + 1;
        for (index, entry) in entries.iter().take(k).enumerate() {
            if index > 0 {
                len += 1;
            }
            len += entry.len();
        }
        if len <= MAX_SEARCH_OUTPUT_BYTES {
            chosen = k;
            break;
        }
    }
    let remaining = total - chosen;
    let results = entries
        .iter()
        .take(chosen)
        .cloned()
        .collect::<Vec<_>>()
        .join(",");
    format!("{{\"results\":[{results}],\"searched\":{searched},\"remaining\":{remaining}}}")
}

/// Executor entry point for `eve__search`.
pub(crate) fn execute_search(shared: &SharedCatalogTools, args: &[u8]) -> Result<String, String> {
    let (query, limit) = parse_search_args(args)?;
    let state = shared.borrow();
    Ok(search_catalog(
        &state.catalog,
        &state.skills,
        state.allowed_skills.as_ref(),
        &state.denied,
        &query,
        limit,
    ))
}

fn encode_jval(value: &JVal) -> String {
    match value {
        JVal::Null => "null".to_string(),
        JVal::Bool(true) => "true".to_string(),
        JVal::Bool(false) => "false".to_string(),
        JVal::Int(number) => number.to_string(),
        JVal::Float(number) => format!("{number}"),
        JVal::Str(text) => esc(text),
        JVal::Arr(items) => format!(
            "[{}]",
            items.iter().map(encode_jval).collect::<Vec<_>>().join(",")
        ),
        JVal::Obj(pairs) => format!(
            "{{{}}}",
            pairs
                .iter()
                .map(|(key, value)| format!("{}:{}", esc(key), encode_jval(value)))
                .collect::<Vec<_>>()
                .join(",")
        ),
    }
}

/// Parses `eve__tool` arguments into the target name and its serialized
/// JSON object input (default `{}`). Reserved names fail here.
pub(crate) fn parse_eve_tool_args(args: &[u8]) -> Result<(String, Vec<u8>), String> {
    let value = parse_json(args).map_err(|_| "eve__tool requires a JSON object".to_string())?;
    let JVal::Obj(fields) = value else {
        return Err("eve__tool requires a JSON object".to_string());
    };
    for (key, _) in &fields {
        if key != "name" && key != "input" {
            return Err(format!("unknown field {key:?}"));
        }
    }
    let name = fields
        .iter()
        .rev()
        .find(|(key, _)| key == "name")
        .and_then(|(_, value)| value.as_str())
        .ok_or_else(|| "name must be a string".to_string())?;
    if name.len() > MAX_TOOL_NAME_BYTES || !corelib::ids::is_valid_id_syntax(name) {
        return Err("name must be a valid tool name".to_string());
    }
    if is_reserved_eve_name(name) {
        return Err(format!("{name:?} is a reserved eve tool; call it directly"));
    }
    let input = fields
        .iter()
        .rev()
        .find(|(key, _)| key == "input")
        .map(|(_, value)| value);
    let serialized = match input {
        None => b"{}".to_vec(),
        Some(value @ JVal::Obj(_)) => encode_jval(value).into_bytes(),
        Some(_) => return Err("input must be a JSON object".to_string()),
    };
    if serialized.len() > MAX_TOOL_INPUT_BYTES {
        return Err(format!("input exceeds {MAX_TOOL_INPUT_BYTES} bytes"));
    }
    Ok((name.to_string(), serialized))
}

fn edit_distance(left: &str, right: &str) -> usize {
    let left: Vec<char> = left.chars().collect();
    let right: Vec<char> = right.chars().collect();
    let mut previous: Vec<usize> = (0..=right.len()).collect();
    let mut current = vec![0usize; right.len() + 1];
    for (i, left_char) in left.iter().enumerate() {
        current[0] = i + 1;
        for (j, right_char) in right.iter().enumerate() {
            let cost = usize::from(left_char != right_char);
            current[j + 1] = (previous[j + 1] + 1)
                .min(current[j] + 1)
                .min(previous[j] + cost);
        }
        std::mem::swap(&mut previous, &mut current);
    }
    previous[right.len()]
}

fn suggestions(target: &str, candidates: &[String]) -> Vec<String> {
    let target_lower = target.to_ascii_lowercase();
    let mut scored: Vec<(usize, String)> = candidates
        .iter()
        .map(|name| {
            let lower = name.to_ascii_lowercase();
            let distance = edit_distance(&target_lower, &lower);
            let score = if lower.starts_with(&target_lower) || lower.contains(&target_lower) {
                distance.min(2)
            } else {
                distance
            };
            (score, name.clone())
        })
        .collect();
    scored.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)));
    scored.into_iter().take(3).map(|(_, name)| name).collect()
}

/// The model-visible unknown-target message: a skill reminder when the
/// name is a skill, otherwise the closest callable tool names.
pub(crate) fn unknown_tool_message(
    target: &str,
    catalog: &ToolCatalog,
    denied: &BTreeSet<String>,
    skills: &SkillCatalog,
) -> String {
    if skills.get(target).is_some() {
        return format!("{target:?} is a skill; load it with {EVE_SKILL_TOOL}");
    }
    let candidates: Vec<String> = catalog
        .iter()
        .filter(|(name, _)| !is_reserved_eve_name(name) && !denied.contains(*name))
        .map(|(name, _)| name.clone())
        .collect();
    let closest = suggestions(target, &candidates);
    if closest.is_empty() {
        format!("unknown tool {target:?}")
    } else {
        format!("unknown tool {target:?}; closest: {}", closest.join(", "))
    }
}

/// Parses `eve__skill` arguments: one bounded `name` string.
pub(crate) fn parse_skill_args(args: &[u8]) -> Result<String, String> {
    let value = parse_json(args).map_err(|_| "eve__skill requires a JSON object".to_string())?;
    let JVal::Obj(fields) = value else {
        return Err("eve__skill requires a JSON object".to_string());
    };
    for (key, _) in &fields {
        if key != "name" {
            return Err(format!("unknown field {key:?}"));
        }
    }
    let name = fields
        .iter()
        .rev()
        .find(|(key, _)| key == "name")
        .and_then(|(_, value)| value.as_str())
        .ok_or_else(|| "name must be a string".to_string())?;
    if name.trim().is_empty() {
        return Err("name must not be empty".to_string());
    }
    if name.len() > MAX_SKILL_NAME_BYTES {
        return Err(format!("name exceeds {MAX_SKILL_NAME_BYTES} bytes"));
    }
    if name.chars().any(char::is_control) {
        return Err("name contains a control character".to_string());
    }
    Ok(name.to_string())
}

/// Bounds one skill body to `MAX_SKILL_OUTPUT_BYTES` on a UTF-8
/// character boundary with the documented truncation marker.
pub(crate) fn bound_skill_body(body: &str) -> String {
    if body.len() <= MAX_SKILL_OUTPUT_BYTES {
        return body.to_string();
    }
    let mut end = MAX_SKILL_OUTPUT_BYTES;
    while end > 0 && !body.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{}\n\n[skill instructions truncated: output exceeded {MAX_SKILL_OUTPUT_BYTES} bytes]",
        &body[..end]
    )
}

/// Executor entry point for `eve__skill`.
pub(crate) fn execute_skill(shared: &SharedCatalogTools, args: &[u8]) -> Result<String, String> {
    let name = parse_skill_args(args)?;
    let state = shared.borrow();
    if state.skills.is_empty() {
        return Err(format!(
            "no skills available in {}",
            state.skills_root.display()
        ));
    }
    if let Some(skill) = state.skills.get(&name) {
        if state
            .allowed_skills
            .as_ref()
            .is_some_and(|allowed| !allowed.contains(&name))
        {
            return Err(format!(
                "skill {name:?} is not in this specialist's skills allowlist"
            ));
        }
        return Ok(bound_skill_body(&skill.instructions));
    }
    if state.catalog.get(&name).is_some() {
        return Err(format!(
            "{name:?} is a tool; call it directly or with {EVE_TOOL_TOOL}"
        ));
    }
    let names: Vec<String> = state.skills.iter().map(|(name, _)| name.clone()).collect();
    let closest = suggestions(&name, &names);
    if closest.is_empty() {
        Err(format!("unknown skill {name:?}"))
    } else {
        Err(format!(
            "unknown skill {name:?}; closest skill names: {}",
            closest.join(", ")
        ))
    }
}

/// Parses `eve__task_wait` arguments: optional `timeoutSeconds`
/// integer 1..=600 (default 30 seconds).
pub(crate) fn parse_task_wait_args(args: &[u8]) -> Result<u64, String> {
    let value =
        parse_json(args).map_err(|_| "eve__task_wait requires a JSON object".to_string())?;
    let JVal::Obj(fields) = value else {
        return Err("eve__task_wait requires a JSON object".to_string());
    };
    for (key, _) in &fields {
        if key != "timeoutSeconds" {
            return Err(format!("unknown field {key:?}"));
        }
    }
    match fields.iter().rev().find(|(key, _)| key == "timeoutSeconds") {
        None => Ok(DEFAULT_TASK_WAIT_SECONDS),
        Some((_, value)) => {
            let seconds = value.as_u64().ok_or_else(|| {
                format!("timeoutSeconds must be an integer between 1 and {MAX_TASK_WAIT_SECONDS}")
            })?;
            if seconds == 0 || seconds > MAX_TASK_WAIT_SECONDS {
                return Err(format!(
                    "timeoutSeconds must be between 1 and {MAX_TASK_WAIT_SECONDS}"
                ));
            }
            Ok(seconds)
        }
    }
}

/// Parses `eve__task_cancel` arguments: required `taskId` that must
/// satisfy `TaskId::new`. A malformed id fails with `UNKNOWN_TASK:`.
pub(crate) fn parse_task_cancel_args(args: &[u8]) -> Result<TaskId, String> {
    let value =
        parse_json(args).map_err(|_| "eve__task_cancel requires a JSON object".to_string())?;
    let JVal::Obj(fields) = value else {
        return Err("eve__task_cancel requires a JSON object".to_string());
    };
    for (key, _) in &fields {
        if key != "taskId" {
            return Err(format!("unknown field {key:?}"));
        }
    }
    let raw = fields
        .iter()
        .rev()
        .find(|(key, _)| key == "taskId")
        .and_then(|(_, value)| value.as_str())
        .ok_or_else(|| "taskId must be a string".to_string())?;
    TaskId::new(raw).map_err(|_| {
        "UNKNOWN_TASK: taskId must be 1 to 64 printable ASCII bytes without quote or backslash"
            .to_string()
    })
}

/// Bounds one task output to `limit` bytes on a UTF-8 boundary with the
/// documented truncation marker when needed.
fn bound_task_output(output: &[u8], limit: usize) -> String {
    let text = String::from_utf8_lossy(output);
    if text.len() <= limit {
        return text.into_owned();
    }
    let mut end = limit.min(text.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{}\n[truncated: task output exceeded {limit} bytes]",
        &text[..end]
    )
}

fn render_task_report(report: &TaskReport, output_limit: usize) -> String {
    let output = bound_task_output(&report.output, output_limit);
    let error = match &report.error {
        Some(error) => esc(&bound_text(error, MAX_TASK_REPORT_ERROR_BYTES)),
        None => "null".to_string(),
    };
    format!(
        "{{\"id\":{},\"label\":{},\"status\":{},\"output\":{},\"error\":{}}}",
        esc(report.id.as_str()),
        esc(&report.label),
        esc(report.status.as_str()),
        esc(&output),
        error
    )
}

fn render_task_wait_at(
    reports: &[TaskReport],
    active: &[TaskId],
    timed_out: bool,
    output_limit: usize,
) -> String {
    let reports_json = reports
        .iter()
        .map(|report| render_task_report(report, output_limit))
        .collect::<Vec<_>>()
        .join(",");
    let active_json = active
        .iter()
        .map(|id| esc(id.as_str()))
        .collect::<Vec<_>>()
        .join(",");
    format!("{{\"reports\":[{reports_json}],\"active\":[{active_json}],\"timedOut\":{timed_out}}}")
}

/// Renders a task-wait result, halving the per-report output budget
/// until the encoded JSON fits `MAX_TASK_WAIT_OUTPUT_BYTES`.
pub(crate) fn render_task_wait(
    reports: &[TaskReport],
    active: &[TaskId],
    timed_out: bool,
) -> String {
    let mut output_limit = MAX_TASK_REPORT_OUTPUT_BYTES;
    loop {
        let rendered = render_task_wait_at(reports, active, timed_out, output_limit);
        if rendered.len() <= MAX_TASK_WAIT_OUTPUT_BYTES || output_limit == 0 {
            return rendered;
        }
        output_limit /= 2;
    }
}

/// Executor entry point for `eve__task_wait`. Returns immediately when
/// a report is pending or nothing is running; otherwise polls the
/// session's task manager every 10 ms until a report, the deadline, or
/// `stop` aborts the wait. Never stops a task.
pub(crate) fn execute_task_wait(
    shared: &SharedCatalogTools,
    args: &[u8],
    stop: &mut dyn FnMut() -> bool,
) -> Result<String, String> {
    let timeout_seconds = parse_task_wait_args(args)?;
    let deadline = Instant::now() + Duration::from_secs(timeout_seconds);
    if stop() {
        return Err("task wait cancelled".to_string());
    }
    loop {
        let (reports, active) = {
            let mut state = shared.borrow_mut();
            let reports = state.tasks.poll_completed();
            let active = state.tasks.active_ids();
            (reports, active)
        };
        if !reports.is_empty() {
            return Ok(render_task_wait(&reports, &active, false));
        }
        if active.is_empty() {
            return Ok(render_task_wait(&reports, &active, false));
        }
        let now = Instant::now();
        if now >= deadline {
            return Ok(render_task_wait(&[], &active, true));
        }
        let nap = deadline
            .saturating_duration_since(now)
            .min(Duration::from_millis(TASK_WAIT_POLL_MILLIS));
        std::thread::sleep(nap);
        if stop() {
            return Err("task wait cancelled".to_string());
        }
    }
}

/// Executor entry point for `eve__task_cancel`.
pub(crate) fn execute_task_cancel(
    shared: &SharedCatalogTools,
    args: &[u8],
) -> Result<String, String> {
    let id = parse_task_cancel_args(args)?;
    let cancel = shared.borrow_mut().tasks.cancel(&id);
    match cancel {
        Ok(()) => Ok(format!(
            "{{\"taskId\":{},\"cancelRequested\":true,\"note\":\"cooperative cancellation requested; a later eve__task_wait returns the cancelled report once the worker returns\"}}",
            esc(id.as_str())
        )),
        Err(TaskError::UnknownTask(_)) => Err(format!(
            "UNKNOWN_TASK: no running background task {}",
            esc(id.as_str())
        )),
        Err(error) => Err(format!("UNKNOWN_TASK: {error}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pluginapi::registry::{Activator, Contribution, ContributionKind, Disposable, Registry};

    #[derive(Debug)]
    struct FixtureHandle;
    impl Disposable for FixtureHandle {
        fn describe(&self) -> String {
            "catalog fixture".to_string()
        }
        fn dispose(self: Box<Self>) -> Result<(), String> {
            Ok(())
        }
    }

    fn build_catalog(descriptors: Vec<ToolDescriptor>) -> ToolCatalog {
        let mut registry = Registry::new();
        let id = corelib::PluginId::new("fixture").expect("plugin id");
        let contributions: Vec<Contribution> = descriptors
            .iter()
            .map(|descriptor| Contribution {
                models: Vec::new(),
                kind: ContributionKind::Tool,
                name: descriptor.name.clone(),
            })
            .collect();
        let staged = registry.stage(id, contributions).expect("stages");
        let activators: Vec<Activator> = (0..descriptors.len())
            .map(|_| Box::new(|| Ok(Box::new(FixtureHandle) as Box<dyn Disposable>)) as Activator)
            .collect();
        registry.activate(staged, activators).expect("activates");
        ToolCatalog::build(&registry, descriptors).expect("builds")
    }

    fn descriptor(name: &str, description: &str) -> ToolDescriptor {
        ToolDescriptor {
            name: name.to_string(),
            description: description.to_string(),
            params: ParamSchema::default(),
            shaping: ToolShaping::default(),
        }
    }

    fn skill_catalog(root: &Path, body: &str) -> SkillCatalog {
        let root = skills_root(root);
        let skill_dir = root.join("review");
        std::fs::create_dir_all(&skill_dir).expect("skill dir");
        std::fs::write(
            skill_dir.join("SKILL.md"),
            format!("---\nname: review\ndescription: Review a diff carefully\n---\n{body}"),
        )
        .expect("skill writes");
        SkillCatalog::discover(&[root.as_path()])
            .expect("skills discover")
            .index
    }

    fn state_with(root: &Path, catalog: ToolCatalog, skills: SkillCatalog) -> SharedCatalogTools {
        let mut state = CatalogToolsState::new(root, "test");
        state.catalog = catalog;
        state.skills = skills;
        Rc::new(RefCell::new(state))
    }

    #[test]
    fn search_finds_deferred_tool_with_signature_and_skill() {
        let root = testsupport::scratch::scratch("catalog-search");
        let lazy = ToolDescriptor {
            name: "tool/lazy".to_string(),
            description: "export a report as a lazily loaded tool".to_string(),
            params: ParamSchema {
                required: vec![ParamField {
                    name: "reportId".to_string(),
                    kind: ParamKind::String,
                }],
                optional: vec![ParamField {
                    name: "limit".to_string(),
                    kind: ParamKind::Integer,
                }],
            },
            shaping: ToolShaping {
                deferred: true,
                ..ToolShaping::default()
            },
        };
        let catalog = build_catalog(vec![lazy, descriptor("tool/plain", "plain fixture")]);
        let skills = skill_catalog(&root, "REVIEW-BODY");
        let shared = state_with(&root, catalog, skills);

        let output = execute_search(&shared, br#"{"query":"lazy"}"#).expect("search runs");
        let parsed = parse_json(output.as_bytes()).expect("valid JSON");
        assert_eq!(
            parsed.get("searched").and_then(JVal::as_u64),
            Some(3),
            "two tools plus one skill are searched: {output}"
        );
        assert_eq!(
            parsed.get("remaining").and_then(JVal::as_u64),
            Some(0),
            "{output}"
        );
        let JVal::Arr(results) = parsed.get("results").expect("results") else {
            panic!("results must be an array");
        };
        assert_eq!(results.len(), 1, "only tool/lazy matches lazy: {output}");
        assert_eq!(
            results[0].get("tool").and_then(JVal::as_str),
            Some("tool/lazy")
        );
        let signature = results[0]
            .get("signature")
            .and_then(JVal::as_str)
            .expect("signature");
        assert!(
            signature.contains("reportId: string") && signature.contains("limit?: integer"),
            "signature renders required and optional fields: {signature}"
        );

        let skill_output =
            execute_search(&shared, br#"{"query":"review"}"#).expect("skill search runs");
        let skill_parsed = parse_json(skill_output.as_bytes()).expect("valid JSON");
        let JVal::Arr(skill_results) = skill_parsed.get("results").expect("results") else {
            panic!("results must be an array");
        };
        assert_eq!(skill_results.len(), 1, "{skill_output}");
        assert_eq!(
            skill_results[0].get("skill").and_then(JVal::as_str),
            Some("review")
        );
        assert!(skill_results[0]
            .get("path")
            .and_then(JVal::as_str)
            .is_some_and(|path| path.ends_with("SKILL.md")));
    }

    #[test]
    fn search_ranks_exact_name_above_short_name_and_honors_denies() {
        let root = testsupport::scratch::scratch("catalog-rank");
        let catalog = build_catalog(vec![
            descriptor("tool/save", "save one"),
            descriptor("save", "save exact"),
            descriptor("notes__save", "notes save"),
            descriptor("tool/hidden", "hidden"),
        ]);
        let shared = state_with(&root, catalog, SkillCatalog::default());
        shared.borrow_mut().denied.insert("tool/hidden".to_string());
        let output = execute_search(&shared, br#"{"query":"save","limit":10}"#).expect("search");
        let parsed = parse_json(output.as_bytes()).expect("valid JSON");
        let JVal::Arr(results) = parsed.get("results").expect("results") else {
            panic!("results");
        };
        let names: Vec<&str> = results
            .iter()
            .map(|entry| entry.get("tool").and_then(JVal::as_str).expect("tool"))
            .collect();
        assert_eq!(names, vec!["save", "notes__save", "tool/save"], "{output}");
        assert_eq!(
            parsed.get("searched").and_then(JVal::as_u64),
            Some(3),
            "the denied tool is not searched: {output}"
        );
        let hidden = execute_search(&shared, br#"{"query":"hidden"}"#).expect("search");
        assert!(hidden.contains("\"results\":[]"), "{hidden}");
    }

    #[test]
    fn search_bounds_limit_description_and_total_output() {
        let root = testsupport::scratch::scratch("catalog-bounds");
        let long_description = "d".repeat(1000);
        let fields = (0..32)
            .map(|index| ParamField {
                name: format!("field_{index:02}_with_a_long_name"),
                kind: ParamKind::String,
            })
            .collect::<Vec<_>>();
        let mut descriptors = Vec::new();
        for index in 0..60 {
            descriptors.push(ToolDescriptor {
                name: format!("tool/entry_{index:02}"),
                description: long_description.clone(),
                params: ParamSchema {
                    required: fields.clone(),
                    optional: Vec::new(),
                },
                shaping: ToolShaping::default(),
            });
        }
        let catalog = build_catalog(descriptors);
        let shared = state_with(&root, catalog, SkillCatalog::default());
        let output = execute_search(&shared, br#"{"query":"entry","limit":50}"#).expect("search");
        assert!(
            output.len() <= MAX_SEARCH_OUTPUT_BYTES,
            "output is capped: {} bytes",
            output.len()
        );
        let parsed = parse_json(output.as_bytes()).expect("valid JSON");
        let JVal::Arr(results) = parsed.get("results").expect("results") else {
            panic!("results");
        };
        assert!(
            !results.is_empty() && results.len() < 50,
            "cap trims results"
        );
        assert!(
            results[0]
                .get("description")
                .and_then(JVal::as_str)
                .is_some_and(|description| description.len() <= MAX_SEARCH_DESCRIPTION_BYTES),
            "description is capped"
        );
        assert!(
            results[0]
                .get("signature")
                .and_then(JVal::as_str)
                .is_some_and(|signature| signature.len() <= MAX_SIGNATURE_BYTES),
            "signature is capped"
        );
        assert!(
            parsed
                .get("remaining")
                .and_then(JVal::as_u64)
                .is_some_and(|remaining| remaining > 0),
            "omitted matches are counted: {output}"
        );
    }

    #[test]
    fn search_argument_bounds_are_named() {
        for (args, fragment) in [
            (br#"{}"#.as_slice(), "query must be a string"),
            (br#"{"query":""}"#.as_slice(), "must not be empty"),
            (br#"{"query":"___"}"#.as_slice(), "must contain a word"),
            (br#"{"query":"a\u0007b"}"#.as_slice(), "control character"),
            (br#"{"query":"x","limit":0}"#.as_slice(), "limit"),
            (br#"{"query":"x","limit":51}"#.as_slice(), "limit"),
            (br#"{"query":"x","limit":"5"}"#.as_slice(), "limit"),
            (br#"{"query":"x","extra":1}"#.as_slice(), "unknown field"),
        ] {
            let error = parse_search_args(args).expect_err("invalid args fail");
            assert!(
                error.contains(fragment),
                "args {:?}: expected {fragment:?}, got {error:?}",
                String::from_utf8_lossy(args)
            );
        }
        let long = "x".repeat(MAX_QUERY_BYTES + 1);
        let args = format!("{{\"query\":\"{long}\"}}");
        assert!(parse_search_args(args.as_bytes())
            .expect_err("overlong query")
            .contains("exceeds"));
    }

    #[test]
    fn eve_tool_args_serialize_input_and_refuse_reserved_names() {
        let (name, input) =
            parse_eve_tool_args(br#"{"name":"tool/plain","input":{"a":1,"s":"x"}}"#)
                .expect("valid args");
        assert_eq!(name, "tool/plain");
        let parsed = parse_json(&input).expect("serialized input is JSON");
        assert_eq!(parsed.get("a").and_then(JVal::as_u64), Some(1));
        assert_eq!(parsed.get("s").and_then(JVal::as_str), Some("x"));
        let (_, empty) = parse_eve_tool_args(br#"{"name":"tool/plain"}"#).expect("default input");
        assert_eq!(empty, b"{}");
        assert!(parse_eve_tool_args(br#"{"name":"eve__search"}"#)
            .expect_err("reserved")
            .contains("reserved"));
        assert!(parse_eve_tool_args(br#"{"name":"tool/plain","input":[1]}"#)
            .expect_err("array input")
            .contains("JSON object"));
        assert!(
            parse_eve_tool_args(br#"{"name":"tool/plain","input":null}"#)
                .expect_err("null input")
                .contains("JSON object")
        );
        assert!(parse_eve_tool_args(br#"{"name":42}"#)
            .expect_err("wrong name type")
            .contains("name must be a string"));
        assert!(
            parse_eve_tool_args(br#"{"name":"tool/plain","extra":true}"#)
                .expect_err("unknown field")
                .contains("unknown field")
        );
        let big = format!(
            r#"{{"name":"tool/plain","input":{{"blob":"{}"}}}}"#,
            "x".repeat(MAX_TOOL_INPUT_BYTES)
        );
        assert!(parse_eve_tool_args(big.as_bytes())
            .expect_err("oversized input")
            .contains("exceeds"));
    }

    #[test]
    fn unknown_tool_message_suggests_skills_and_tools() {
        let root = testsupport::scratch::scratch("catalog-unknown");
        let catalog = build_catalog(vec![descriptor("tool/lazy", "lazy")]);
        let skills = skill_catalog(&root, "body");
        let denied = BTreeSet::new();
        assert!(unknown_tool_message("review", &catalog, &denied, &skills).contains("eve__skill"));
        let message = unknown_tool_message("tool/laz", &catalog, &denied, &skills);
        assert!(
            message.contains("unknown tool") && message.contains("tool/lazy"),
            "{message}"
        );
    }

    #[test]
    fn skill_body_bounds_and_errors() {
        let root = testsupport::scratch::scratch("catalog-skill");
        let body = "S".repeat(MAX_SKILL_OUTPUT_BYTES + 128);
        let skills = skill_catalog(&root, &body);
        let catalog = build_catalog(vec![descriptor("tool/plain", "plain")]);
        let shared = state_with(&root, catalog, skills);
        let output = execute_skill(&shared, br#"{"name":"review"}"#).expect("skill loads");
        assert!(output.ends_with("[skill instructions truncated: output exceeded 16384 bytes]"));
        assert!(output.len() <= MAX_SKILL_OUTPUT_BYTES + 100);
        let tool_error = execute_skill(&shared, br#"{"name":"tool/plain"}"#)
            .expect_err("tool name is not a skill");
        assert!(tool_error.contains("eve__tool"), "{tool_error}");
        let unknown = execute_skill(&shared, br#"{"name":"revew"}"#).expect_err("unknown skill");
        assert!(
            unknown.contains("unknown skill") && unknown.contains("review"),
            "{unknown}"
        );
        assert!(parse_skill_args(br#"{"name":""}"#)
            .expect_err("empty")
            .contains("must not be empty"));
        assert!(parse_skill_args(br#"{"name":42}"#)
            .expect_err("wrong type")
            .contains("name must be a string"));
        assert!(parse_skill_args(br#"{"name":"x","extra":1}"#)
            .expect_err("unknown field")
            .contains("unknown field"));
    }

    #[test]
    fn skill_short_body_is_returned_verbatim() {
        let root = testsupport::scratch::scratch("catalog-skill-short");
        let skills = skill_catalog(&root, "short skill body");
        let shared = state_with(&root, ToolCatalog::default(), skills);
        let output = execute_skill(&shared, br#"{"name":"review"}"#).expect("skill loads");
        assert_eq!(output, "short skill body");
    }

    #[test]
    fn skills_refresh_respects_trust_and_missing_root() {
        let root = testsupport::scratch::scratch("catalog-trust");
        let mut state = CatalogToolsState::new(&root, "test");
        assert!(state.refresh_skills(&root, None).is_none());
        let skills = skill_catalog(&root, "body");
        assert_eq!(skills.len(), 1);
        let mut state = CatalogToolsState::new(&root, "test");
        let notice = state.refresh_skills(&root, Some(config::trust::Trust::Never));
        assert!(notice.is_some());
        assert!(state.skills.is_empty());
        let notice = state.refresh_skills(&root, Some(config::trust::Trust::Always));
        assert!(notice.is_none());
        assert_eq!(state.skills.len(), 1);
    }

    #[test]
    fn task_wait_returns_immediately_when_empty_or_already_reported() {
        let root = testsupport::scratch::scratch("catalog-task-wait");
        let shared = Rc::new(RefCell::new(CatalogToolsState::new(&root, "test")));
        let mut stop = || false;
        let empty = execute_task_wait(&shared, b"{}", &mut stop).expect("empty wait returns");
        let parsed = parse_json(empty.as_bytes()).expect("valid JSON");
        assert!(
            matches!(parsed.get("timedOut"), Some(JVal::Bool(false))),
            "{empty}"
        );
        let JVal::Arr(active) = parsed.get("active").expect("active") else {
            panic!("active must be an array");
        };
        assert!(active.is_empty(), "{empty}");
        let JVal::Arr(reports) = parsed.get("reports").expect("reports") else {
            panic!("reports must be an array");
        };
        assert!(reports.is_empty(), "{empty}");

        let id = shared
            .borrow_mut()
            .tasks
            .submit("done", |_ctx| Ok(b"finished".to_vec()))
            .expect("submits");
        assert_eq!(id.as_str(), "task-1");
        let output = execute_task_wait(&shared, br#"{"timeoutSeconds":5}"#, &mut stop)
            .expect("report returns");
        let parsed = parse_json(output.as_bytes()).expect("valid JSON");
        assert!(
            matches!(parsed.get("timedOut"), Some(JVal::Bool(false))),
            "{output}"
        );
        let JVal::Arr(reports) = parsed.get("reports").expect("reports") else {
            panic!("reports must be an array");
        };
        assert_eq!(reports.len(), 1, "{output}");
        assert_eq!(reports[0].get("id").and_then(JVal::as_str), Some("task-1"));
        assert_eq!(reports[0].get("label").and_then(JVal::as_str), Some("done"));
        assert_eq!(
            reports[0].get("status").and_then(JVal::as_str),
            Some("succeeded")
        );
        assert_eq!(
            reports[0].get("output").and_then(JVal::as_str),
            Some("finished")
        );
        assert!(
            reports[0]
                .get("error")
                .is_some_and(|value| matches!(value, JVal::Null)),
            "{output}"
        );
        let second = execute_task_wait(&shared, b"{}", &mut stop).expect("single emission");
        let parsed = parse_json(second.as_bytes()).expect("valid JSON");
        let JVal::Arr(reports) = parsed.get("reports").expect("reports") else {
            panic!("reports must be an array");
        };
        assert!(reports.is_empty(), "reports are emitted once: {second}");
    }

    #[test]
    fn task_wait_times_out_with_active_ids_and_aborts_on_stop() {
        let root = testsupport::scratch::scratch("catalog-task-timeout");
        let shared = Rc::new(RefCell::new(CatalogToolsState::new(&root, "test")));
        let _id = shared
            .borrow_mut()
            .tasks
            .submit("slow", |ctx| {
                let deadline = Instant::now() + Duration::from_secs(5);
                while !ctx.is_cancelled() {
                    if Instant::now() >= deadline {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                ctx.checkpoint()
                    .map(|()| b"late".to_vec())
                    .map_err(|error| error.to_string())
            })
            .expect("submits");
        let started = Instant::now();
        let mut stop = || false;
        let output = execute_task_wait(&shared, br#"{"timeoutSeconds":1}"#, &mut stop)
            .expect("wait returns");
        assert!(started.elapsed() < Duration::from_secs(5));
        let parsed = parse_json(output.as_bytes()).expect("valid JSON");
        let JVal::Arr(reports) = parsed.get("reports").expect("reports") else {
            panic!("reports must be an array");
        };
        assert!(reports.is_empty(), "no report yet: {output}");
        assert!(
            matches!(parsed.get("timedOut"), Some(JVal::Bool(true))),
            "{output}"
        );
        let JVal::Arr(active) = parsed.get("active").expect("active") else {
            panic!("active must be an array");
        };
        assert_eq!(active.len(), 1, "{output}");
        assert_eq!(active[0].as_str(), Some("task-1"));
        let mut cancelled_stop = || true;
        let error = execute_task_wait(&shared, b"{}", &mut cancelled_stop)
            .expect_err("stop aborts the wait");
        assert_eq!(error, "task wait cancelled");
        assert!(
            shared.borrow_mut().tasks.poll_completed().is_empty(),
            "the cancelled wait left the task running"
        );
        shared.borrow_mut().tasks.cancel_all();
        let cleanup_deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let reports = shared.borrow_mut().tasks.poll_completed();
            if !reports.is_empty() {
                assert_eq!(reports[0].status, hooks::TaskStatus::Cancelled);
                break;
            }
            assert!(Instant::now() < cleanup_deadline, "worker observes cancel");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn task_cancel_requests_cooperation_and_unknown_ids_say_unknown_task() {
        let root = testsupport::scratch::scratch("catalog-task-cancel");
        let shared = Rc::new(RefCell::new(CatalogToolsState::new(&root, "test")));
        let id = shared
            .borrow_mut()
            .tasks
            .submit("cancel me", |ctx| {
                let deadline = Instant::now() + Duration::from_secs(5);
                while !ctx.is_cancelled() {
                    if Instant::now() >= deadline {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                ctx.checkpoint()
                    .map(|()| Vec::new())
                    .map_err(|error| error.to_string())
            })
            .expect("submits");
        let args = format!("{{\"taskId\":{}}}", esc(id.as_str()));
        let output = execute_task_cancel(&shared, args.as_bytes()).expect("cancel requests");
        let parsed = parse_json(output.as_bytes()).expect("valid JSON");
        assert_eq!(
            parsed.get("taskId").and_then(JVal::as_str),
            Some("task-1"),
            "{output}"
        );
        assert!(
            matches!(parsed.get("cancelRequested"), Some(JVal::Bool(true))),
            "{output}"
        );
        let mut stop = || false;
        let report = execute_task_wait(&shared, br#"{"timeoutSeconds":5}"#, &mut stop)
            .expect("cancelled report returns");
        let parsed = parse_json(report.as_bytes()).expect("valid JSON");
        let JVal::Arr(reports) = parsed.get("reports").expect("reports") else {
            panic!("reports must be an array");
        };
        assert_eq!(reports.len(), 1, "{report}");
        assert_eq!(
            reports[0].get("status").and_then(JVal::as_str),
            Some("cancelled"),
            "{report}"
        );
        assert!(
            reports[0]
                .get("error")
                .and_then(JVal::as_str)
                .is_some_and(|error| error.contains("cancelled")),
            "{report}"
        );
        let unknown = execute_task_cancel(&shared, br#"{"taskId":"task-99"}"#)
            .expect_err("unknown task fails");
        assert!(unknown.starts_with("UNKNOWN_TASK:"), "{unknown}");
        let malformed =
            execute_task_cancel(&shared, br#"{"taskId":""}"#).expect_err("empty id fails");
        assert!(malformed.starts_with("UNKNOWN_TASK:"), "{malformed}");
        let bad_args = execute_task_cancel(&shared, br#"{"taskId":"x","extra":1}"#)
            .expect_err("unknown field fails");
        assert!(bad_args.contains("unknown field"), "{bad_args}");
    }

    #[test]
    fn task_wait_and_cancel_argument_bounds_are_named() {
        for (args, fragment) in [
            (br#"{"timeoutSeconds":0}"#.as_slice(), "between 1 and 600"),
            (br#"{"timeoutSeconds":601}"#.as_slice(), "between 1 and 600"),
            (
                br#"{"timeoutSeconds":"5"}"#.as_slice(),
                "must be an integer",
            ),
            (
                br#"{"timeoutSeconds":5,"extra":1}"#.as_slice(),
                "unknown field",
            ),
            (br#"[]"#.as_slice(), "JSON object"),
        ] {
            let error = parse_task_wait_args(args).expect_err("invalid wait args fail");
            assert!(
                error.contains(fragment),
                "args {:?}: expected {fragment:?}, got {error:?}",
                String::from_utf8_lossy(args)
            );
        }
        assert_eq!(parse_task_wait_args(b"{}").expect("default"), 30);
        assert_eq!(
            parse_task_wait_args(br#"{"timeoutSeconds":600}"#).expect("max"),
            600
        );
        assert_eq!(
            parse_task_wait_args(br#"{"timeoutSeconds":1}"#).expect("min"),
            1
        );
        for (args, fragment) in [
            (br#"{}"#.as_slice(), "taskId must be a string"),
            (br#"{"taskId":7}"#.as_slice(), "taskId must be a string"),
            (br#"{"taskId":"x","extra":1}"#.as_slice(), "unknown field"),
            (br#"{"taskId":""}"#.as_slice(), "UNKNOWN_TASK"),
            (br#"{"taskId":"a\"b"}"#.as_slice(), "UNKNOWN_TASK"),
            (br#"{"taskId":"task\\1"}"#.as_slice(), "UNKNOWN_TASK"),
        ] {
            let error = parse_task_cancel_args(args).expect_err("invalid cancel args fail");
            assert!(
                error.contains(fragment),
                "args {:?}: expected {fragment:?}, got {error:?}",
                String::from_utf8_lossy(args)
            );
        }
        let long = format!("{{\"taskId\":\"{}\"}}", "x".repeat(65));
        assert!(parse_task_cancel_args(long.as_bytes())
            .expect_err("overlong id")
            .contains("UNKNOWN_TASK"));
    }

    #[test]
    fn task_wait_output_budget_truncates_and_renders_bounded_json() {
        let big = vec![b'z'; MAX_TASK_REPORT_OUTPUT_BYTES * 3];
        let report = TaskReport {
            id: TaskId::new("task-1").expect("id"),
            label: "big".to_string(),
            status: hooks::TaskStatus::Succeeded,
            output: big,
            error: None,
        };
        let active = vec![TaskId::new("task-2").expect("id")];
        let rendered = render_task_wait(&[report], &active, false);
        assert!(
            rendered.len() <= MAX_TASK_WAIT_OUTPUT_BYTES,
            "{}",
            rendered.len()
        );
        let parsed = parse_json(rendered.as_bytes()).expect("valid JSON");
        let JVal::Arr(reports) = parsed.get("reports").expect("reports") else {
            panic!("reports must be an array");
        };
        let output = reports[0]
            .get("output")
            .and_then(JVal::as_str)
            .expect("output string");
        assert!(
            output.contains("[truncated: task output exceeded "),
            "{}",
            &output[output.len().saturating_sub(120)..]
        );

        let mut too_big = (1..=16)
            .map(|n| TaskReport {
                id: TaskId::new(format!("task-{n}")).expect("id"),
                label: "big".to_string(),
                status: hooks::TaskStatus::Succeeded,
                output: vec![b'z'; MAX_TASK_REPORT_OUTPUT_BYTES],
                error: None,
            })
            .collect::<Vec<_>>();
        too_big.push(TaskReport {
            id: TaskId::new("task-17").expect("id"),
            label: "failed".to_string(),
            status: hooks::TaskStatus::Failed,
            output: Vec::new(),
            error: Some("e".repeat(512)),
        });
        let rendered = render_task_wait(&too_big, &[], false);
        assert!(
            rendered.len() <= MAX_TASK_WAIT_OUTPUT_BYTES,
            "many reports stay under the output bound: {}",
            rendered.len()
        );
        assert!(
            rendered.contains("task output exceeded 8192 bytes"),
            "the per-report budget halved until the result fit"
        );
        let parsed = parse_json(rendered.as_bytes()).expect("bounded JSON parses");
        let JVal::Arr(reports) = parsed.get("reports").expect("reports") else {
            panic!("reports must be an array");
        };
        assert_eq!(reports.len(), 17);
        let error = reports[16]
            .get("error")
            .and_then(JVal::as_str)
            .expect("error string");
        assert!(error.len() <= MAX_TASK_REPORT_ERROR_BYTES, "{error}");
    }
}
