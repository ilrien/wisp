//! Declarative dynamic capabilities v0
//! (`docs/design/dynamic-capabilities-v0.md`).
//!
//! A rule is a markdown asset under `.wisp-chat/dynamics/*.md`: frontmatter
//! conditions over a closed input vocabulary and a small target set (model,
//! advertised tools, skill allowlist, instruction fragment). Discovery and
//! evaluation are pure reads; nothing here loads code, spawns a process, or
//! touches the network. The session loop applies a matched rule at the model
//! call seam and journals `eve/dynamic-resolution-v0`.

use std::path::{Path, PathBuf};

/// Directory every project's dynamic capability rules live in.
pub const DYNAMICS_DIR: &str = ".wisp-chat/dynamics";
/// Largest complete rule file accepted, in bytes.
pub const MAX_RULE_FILE_BYTES: u64 = 32 * 1024;
/// Largest rule name accepted, in bytes.
pub const MAX_NAME_BYTES: usize = 64;
/// Largest one-line description accepted, in bytes.
pub const MAX_DESCRIPTION_BYTES: usize = 200;
/// Largest notes body accepted, in bytes (never executed).
pub const MAX_BODY_BYTES: usize = 8192;
/// Most condition clauses a rule may carry.
pub const MAX_CLAUSES: usize = 8;
/// Largest condition value accepted, in bytes.
pub const MAX_VALUE_BYTES: usize = 128;
/// Most entries in one target list.
pub const MAX_TARGET_ITEMS: usize = 8;
/// Largest target name (tool or skill), in bytes.
pub const MAX_TARGET_NAME_BYTES: usize = 64;
/// Largest instruction fragment accepted, in bytes.
pub const MAX_INSTRUCTIONS_BYTES: usize = 240;
/// Largest resolution fact payload accepted, in bytes.
pub const MAX_FACT_BYTES: usize = 4096;
const MIN_PRIORITY: i32 = -1000;
const MAX_PRIORITY: i32 = 1000;
const MAX_MODEL_PART_BYTES: usize = 128;
const MAX_REASON_BYTES: usize = 512;

/// The closed input vocabulary a condition may name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputName {
    TurnText,
    TurnBytes,
    SessionId,
    ProjectName,
    ModelProvider,
    ModelModel,
    CallerChannel,
}

impl InputName {
    fn parse(name: &str) -> Option<Self> {
        match name {
            "turn.text" => Some(Self::TurnText),
            "turn.bytes" => Some(Self::TurnBytes),
            "session.id" => Some(Self::SessionId),
            "project.name" => Some(Self::ProjectName),
            "model.provider" => Some(Self::ModelProvider),
            "model.model" => Some(Self::ModelModel),
            "caller.channel" => Some(Self::CallerChannel),
            _ => None,
        }
    }

    fn is_numeric(self) -> bool {
        matches!(self, Self::TurnBytes)
    }
}

/// The closed comparison set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Comparison {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Contains,
    StartsWith,
}

impl Comparison {
    fn parse(text: &str) -> Option<Self> {
        match text {
            "==" => Some(Self::Eq),
            "!=" => Some(Self::Ne),
            "<" => Some(Self::Lt),
            "<=" => Some(Self::Le),
            ">" => Some(Self::Gt),
            ">=" => Some(Self::Ge),
            "contains" => Some(Self::Contains),
            "starts-with" => Some(Self::StartsWith),
            _ => None,
        }
    }

    fn is_numeric(self) -> bool {
        matches!(self, Self::Lt | Self::Le | Self::Gt | Self::Ge)
    }
}

/// One condition clause: `<input> <op> <value>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Condition {
    pub input: InputName,
    pub op: Comparison,
    pub value: String,
}

/// A model target: optional provider plus model id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelTarget {
    pub provider: Option<String>,
    pub model: String,
}

/// One parsed dynamic capability rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DynamicRule {
    pub name: String,
    pub priority: i32,
    pub conditions: Vec<Condition>,
    pub model: Option<ModelTarget>,
    pub tools_allow: Vec<String>,
    pub tools_deny: Vec<String>,
    pub skills: Option<Vec<String>>,
    pub instructions: Option<String>,
    pub description: String,
    pub enabled: bool,
    pub body: String,
    pub path: PathBuf,
}

/// What one discovery pass found.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DynamicsDiscovery {
    pub rules: Vec<DynamicRule>,
    pub invalid: Vec<String>,
}

/// The values a resolution reads at the model call seam.
#[derive(Debug, Clone, Copy)]
pub struct ResolutionInputs<'a> {
    pub turn_text: &'a str,
    pub session_id: &'a str,
    pub project_name: &'a str,
    pub model_provider: &'a str,
    pub model_model: &'a str,
    pub caller_channel: &'a str,
}

impl ResolutionInputs<'_> {
    fn value(&self, input: InputName) -> &str {
        match input {
            InputName::TurnText => self.turn_text,
            InputName::TurnBytes => "",
            InputName::SessionId => self.session_id,
            InputName::ProjectName => self.project_name,
            InputName::ModelProvider => self.model_provider,
            InputName::ModelModel => self.model_model,
            InputName::CallerChannel => self.caller_channel,
        }
    }

    fn turn_bytes(&self) -> u64 {
        self.turn_text.len() as u64
    }
}

/// The result of resolving the rule set for one model call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Matched(Box<DynamicRule>),
    NoMatch,
    Error(String),
}

impl Condition {
    fn matches(&self, inputs: &ResolutionInputs<'_>) -> bool {
        if self.input.is_numeric() {
            let right = self.value.parse::<u64>().unwrap_or(u64::MAX);
            let left = inputs.turn_bytes();
            return match self.op {
                Comparison::Eq => left == right,
                Comparison::Ne => left != right,
                Comparison::Lt => left < right,
                Comparison::Le => left <= right,
                Comparison::Gt => left > right,
                Comparison::Ge => left >= right,
                Comparison::Contains | Comparison::StartsWith => false,
            };
        }
        let left = inputs.value(self.input);
        match self.op {
            Comparison::Eq => left == self.value,
            Comparison::Ne => left != self.value,
            Comparison::Contains => left.contains(self.value.as_str()),
            Comparison::StartsWith => left.starts_with(self.value.as_str()),
            Comparison::Lt | Comparison::Le | Comparison::Gt | Comparison::Ge => false,
        }
    }
}

/// Resolves the rule set for one turn: fail-closed on invalid declarations,
/// first match in precedence order otherwise.
pub fn resolve(
    rules: &[DynamicRule],
    invalid: &[String],
    inputs: &ResolutionInputs<'_>,
) -> Decision {
    if let Some(reason) = invalid.first() {
        return Decision::Error(format!("invalid dynamic declaration: {reason}"));
    }
    let mut ordered: Vec<&DynamicRule> = rules.iter().filter(|rule| rule.enabled).collect();
    ordered.sort_by(|left, right| {
        right
            .priority
            .cmp(&left.priority)
            .then_with(|| left.name.cmp(&right.name))
    });
    for rule in ordered {
        if rule
            .conditions
            .iter()
            .all(|condition| condition.matches(inputs))
        {
            return Decision::Matched(Box::new(rule.clone()));
        }
    }
    Decision::NoMatch
}

/// Discovers and validates every declaration under a project root.
pub fn discover_all(root: &Path) -> DynamicsDiscovery {
    discover_dir(&root.join(DYNAMICS_DIR))
}

/// Discovers every declaration file directly under `dir`. Missing
/// directories are empty.
pub fn discover_dir(dir: &Path) -> DynamicsDiscovery {
    let mut discovery = DynamicsDiscovery::default();
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return discovery,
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
    let mut seen: Vec<(String, PathBuf)> = Vec::new();
    for path in files {
        match read_rule(&path) {
            Ok(rule) => {
                if let Some((_, first)) = seen.iter().find(|(name, _)| name == &rule.name) {
                    discovery.invalid.push(format!(
                        "rule {:?} declared twice: {} and {}",
                        rule.name,
                        first.display(),
                        path.display()
                    ));
                    continue;
                }
                seen.push((rule.name.clone(), path.clone()));
                discovery.rules.push(rule);
            }
            Err(reason) => discovery
                .invalid
                .push(format!("{}: {reason}", path.display())),
        }
    }
    discovery
}

/// Reads and validates one rule declaration file.
pub fn read_rule(path: &Path) -> Result<DynamicRule, String> {
    let metadata = std::fs::metadata(path).map_err(|error| format!("unreadable: {error}"))?;
    if metadata.len() > MAX_RULE_FILE_BYTES {
        return Err(format!("file is over the {MAX_RULE_FILE_BYTES}-byte cap"));
    }
    let text = std::fs::read_to_string(path).map_err(|error| format!("unreadable: {error}"))?;
    parse_rule(path, &text)
}

/// Parses one dynamic capability rule from its file text.
pub fn parse_rule(path: &Path, text: &str) -> Result<DynamicRule, String> {
    let normalized = text.replace("\r\n", "\n");
    if !normalized.starts_with("---\n") {
        return Err("document must start with `---`".to_string());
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
        return Err("missing closing `---`".to_string());
    };
    let frontmatter = &rest[..frontmatter_end];
    let body = rest[body_start..].trim().to_string();
    if body.len() > MAX_BODY_BYTES {
        return Err(format!("body must be at most {MAX_BODY_BYTES} bytes"));
    }
    let fields = parse_fields(frontmatter)?;
    let allowed = [
        "name",
        "priority",
        "when",
        "model",
        "tools_allow",
        "tools_deny",
        "skills",
        "instructions",
        "description",
        "enabled",
    ];
    for key in fields.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(format!("unknown frontmatter field {key:?}"));
        }
    }
    let name = fields
        .get("name")
        .cloned()
        .ok_or_else(|| "missing frontmatter field `name`".to_string())?;
    if name.is_empty() || name.len() > MAX_NAME_BYTES {
        return Err(format!("name must be 1..={MAX_NAME_BYTES} bytes"));
    }
    if !name
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
    {
        return Err(format!(
            "name {name:?} has a character outside [A-Za-z0-9._-]"
        ));
    }
    let when_text = fields
        .get("when")
        .cloned()
        .ok_or_else(|| "missing frontmatter field `when`".to_string())?;
    let conditions = parse_conditions(&when_text)?;
    let priority = match fields.get("priority") {
        Some(raw) => {
            let parsed = raw
                .trim()
                .parse::<i32>()
                .map_err(|_| format!("priority must be an integer, got {raw:?}"))?;
            if !(MIN_PRIORITY..=MAX_PRIORITY).contains(&parsed) {
                return Err(format!(
                    "priority must be in {MIN_PRIORITY}..={MAX_PRIORITY}, got {parsed}"
                ));
            }
            parsed
        }
        None => 0,
    };
    let model = match fields.get("model") {
        Some(raw) => Some(parse_model_target(raw)?),
        None => None,
    };
    let tools_allow = match fields.get("tools_allow") {
        Some(raw) => parse_target_list("tools_allow", raw, true)?,
        None => Vec::new(),
    };
    let tools_deny = match fields.get("tools_deny") {
        Some(raw) => parse_target_list("tools_deny", raw, true)?,
        None => Vec::new(),
    };
    for name in &tools_allow {
        if tools_deny.contains(name) {
            return Err(format!(
                "tool {name:?} appears in both tools_allow and tools_deny"
            ));
        }
    }
    let skills = match fields.get("skills") {
        Some(raw) => Some(parse_target_list("skills", raw, false)?),
        None => None,
    };
    let instructions = match fields.get("instructions") {
        Some(raw) => {
            let value = raw.trim().to_string();
            if value.is_empty() || value.len() > MAX_INSTRUCTIONS_BYTES {
                return Err(format!(
                    "instructions must be 1..={MAX_INSTRUCTIONS_BYTES} bytes"
                ));
            }
            if value.chars().any(char::is_control) {
                return Err("instructions must be one line".to_string());
            }
            Some(value)
        }
        None => None,
    };
    if model.is_none()
        && tools_allow.is_empty()
        && tools_deny.is_empty()
        && skills.is_none()
        && instructions.is_none()
    {
        return Err(
            "rule selects no target (need one of model, tools_allow, tools_deny, skills, instructions)"
                .to_string(),
        );
    }
    let description = fields.get("description").cloned().unwrap_or_default();
    if description.len() > MAX_DESCRIPTION_BYTES {
        return Err(format!(
            "description must be at most {MAX_DESCRIPTION_BYTES} bytes"
        ));
    }
    if description.chars().any(char::is_control) {
        return Err("description must be one line".to_string());
    }
    let enabled = match fields
        .get("enabled")
        .cloned()
        .unwrap_or_else(|| "true".to_string())
        .as_str()
    {
        "true" => true,
        "false" => false,
        other => return Err(format!("enabled must be true or false, got {other:?}")),
    };
    Ok(DynamicRule {
        name,
        priority,
        conditions,
        model,
        tools_allow,
        tools_deny,
        skills,
        instructions,
        description,
        enabled,
        body,
        path: path.to_path_buf(),
    })
}

fn parse_conditions(text: &str) -> Result<Vec<Condition>, String> {
    let trimmed = text.trim();
    if trimmed == "*" {
        return Ok(Vec::new());
    }
    if trimmed.is_empty() {
        return Err("when must be `*` or at least one condition clause".to_string());
    }
    let mut conditions = Vec::new();
    for clause in trimmed.split(';') {
        let clause = clause.trim();
        if clause.is_empty() {
            return Err("empty condition clause".to_string());
        }
        conditions.push(parse_clause(clause)?);
        if conditions.len() > MAX_CLAUSES {
            return Err(format!("at most {MAX_CLAUSES} condition clauses"));
        }
    }
    Ok(conditions)
}

fn parse_clause(clause: &str) -> Result<Condition, String> {
    let shape = || format!("condition {clause:?}: expected `<input> <op> <value>`");
    let lhs_end = clause.find(char::is_whitespace).ok_or_else(shape)?;
    let lhs = &clause[..lhs_end];
    let rest = clause[lhs_end..].trim_start();
    let op_end = rest.find(char::is_whitespace).ok_or_else(shape)?;
    let op_text = &rest[..op_end];
    let value_raw = rest[op_end..].trim();
    if value_raw.is_empty() {
        return Err(format!("condition {clause:?}: missing value"));
    }
    let input = InputName::parse(lhs)
        .ok_or_else(|| format!("condition {clause:?}: unknown input {lhs:?}"))?;
    let op = Comparison::parse(op_text)
        .ok_or_else(|| format!("condition {clause:?}: unknown operator {op_text:?}"))?;
    let value = unquote(value_raw)?;
    if value.len() > MAX_VALUE_BYTES {
        return Err(format!(
            "condition {clause:?}: value must be at most {MAX_VALUE_BYTES} bytes"
        ));
    }
    if value.chars().any(char::is_control) {
        return Err(format!("condition {clause:?}: value must be one line"));
    }
    if input.is_numeric() {
        if !op.is_numeric() && !matches!(op, Comparison::Eq | Comparison::Ne) {
            return Err(format!(
                "condition {clause:?}: numeric input accepts comparison operators only"
            ));
        }
        if value.parse::<u64>().is_err() {
            return Err(format!(
                "condition {clause:?}: numeric input needs an unsigned integer, got {value:?}"
            ));
        }
    } else if op.is_numeric() {
        return Err(format!(
            "condition {clause:?}: only turn.bytes accepts numeric comparisons"
        ));
    }
    Ok(Condition { input, op, value })
}

fn parse_model_target(raw: &str) -> Result<ModelTarget, String> {
    let value = raw.trim();
    if value.is_empty() {
        return Err("model must not be empty".to_string());
    }
    if value
        .chars()
        .any(|character| character.is_whitespace() || character.is_control())
    {
        return Err("model must be one token without whitespace".to_string());
    }
    let (provider, model) = match value.split_once('/') {
        Some((provider, model)) => (Some(provider.to_string()), model.to_string()),
        None => (None, value.to_string()),
    };
    if let Some(provider) = &provider {
        if provider.is_empty()
            || provider.len() > MAX_MODEL_PART_BYTES
            || !provider.bytes().all(|byte| {
                byte.is_ascii_lowercase()
                    || byte.is_ascii_digit()
                    || matches!(byte, b'.' | b'-' | b'_')
            })
        {
            return Err(format!(
                "model provider {provider:?} is not a valid provider name"
            ));
        }
    }
    if model.is_empty()
        || model.len() > MAX_MODEL_PART_BYTES
        || !model.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_' | b':' | b'@' | b'+')
        })
    {
        return Err(format!("model id {model:?} has an invalid character"));
    }
    Ok(ModelTarget { provider, model })
}

fn parse_target_list(field: &str, raw: &str, allow_slash: bool) -> Result<Vec<String>, String> {
    let mut items: Vec<String> = Vec::new();
    for part in raw.split(',') {
        let item = part.trim();
        if item.is_empty() {
            return Err(format!("{field} has an empty entry"));
        }
        if item.len() > MAX_TARGET_NAME_BYTES {
            return Err(format!(
                "{field} entry {item:?} is over {MAX_TARGET_NAME_BYTES} bytes"
            ));
        }
        let valid = item.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(byte, b'_' | b'.' | b'-')
                || (allow_slash && byte == b'/')
        });
        if !valid {
            return Err(format!("{field} entry {item:?} has an invalid character"));
        }
        if items.iter().any(|existing| existing == item) {
            return Err(format!("{field} lists {item:?} twice"));
        }
        items.push(item.to_string());
    }
    if items.is_empty() || items.len() > MAX_TARGET_ITEMS {
        return Err(format!("{field} must have 1..={MAX_TARGET_ITEMS} entries"));
    }
    Ok(items)
}

fn parse_fields(frontmatter: &str) -> Result<std::collections::BTreeMap<String, String>, String> {
    let mut fields = std::collections::BTreeMap::new();
    for line in frontmatter.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            return Err(format!("expected `key: value`, got {trimmed:?}"));
        };
        let key = key.trim().to_string();
        if key.is_empty()
            || !key.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-' || byte == b'_'
            })
        {
            return Err(format!("invalid field name {key:?}"));
        }
        if fields.contains_key(&key) {
            return Err(format!("duplicate frontmatter field {key:?}"));
        }
        fields.insert(key, unquote(value.trim())?);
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

fn truncate_text(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut boundary = max;
    while boundary > 0 && !text.is_char_boundary(boundary) {
        boundary -= 1;
    }
    if boundary < max {
        boundary = boundary.saturating_sub(3);
        while boundary > 0 && !text.is_char_boundary(boundary) {
            boundary -= 1;
        }
        format!("{}...", &text[..boundary])
    } else {
        text[..max].to_string()
    }
}

fn json_array(items: &[String]) -> String {
    let mut out = String::from("[");
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str(&provider::esc(item));
    }
    out.push(']');
    out
}

/// The journaled fact body for a matched rule: the rule name and its choice.
pub fn fact_matched(rule: &DynamicRule) -> String {
    let model = rule.model.as_ref().map(|target| match &target.provider {
        Some(provider) => format!("{provider}/{}", target.model),
        None => target.model.clone(),
    });
    let model_json = model
        .map(|text| provider::esc(&text))
        .unwrap_or_else(|| "null".to_string());
    let skills_json = rule
        .skills
        .as_ref()
        .map(|names| json_array(names))
        .unwrap_or_else(|| "null".to_string());
    let instructions_json = rule
        .instructions
        .as_ref()
        .map(|text| provider::esc(&truncate_text(text, MAX_INSTRUCTIONS_BYTES)))
        .unwrap_or_else(|| "null".to_string());
    let fact = format!(
        "{{\"rule\":{},\"outcome\":\"matched\",\"model\":{},\"tools_allow\":{},\"tools_deny\":{},\"skills\":{},\"instructions\":{},\"reason\":null}}",
        provider::esc(&rule.name),
        model_json,
        json_array(&rule.tools_allow),
        json_array(&rule.tools_deny),
        skills_json,
        instructions_json,
    );
    truncate_fact(fact)
}

/// The journaled fact body for a turn with declarations and no matching rule.
pub fn fact_no_match() -> String {
    "{\"rule\":null,\"outcome\":\"no-match\",\"model\":null,\"tools_allow\":[],\"tools_deny\":[],\"skills\":null,\"instructions\":null,\"reason\":null}".to_string()
}

/// The journaled fact body for a fail-closed resolution.
pub fn fact_error(reason: &str) -> String {
    let bounded = truncate_text(reason, MAX_REASON_BYTES);
    truncate_fact(format!(
        "{{\"rule\":null,\"outcome\":\"error\",\"model\":null,\"tools_allow\":[],\"tools_deny\":[],\"skills\":null,\"instructions\":null,\"reason\":{}}}",
        provider::esc(&bounded)
    ))
}

fn truncate_fact(mut fact: String) -> String {
    if fact.len() <= MAX_FACT_BYTES {
        return fact;
    }
    // A well-formed fact is bounded by the parse caps; this is only a
    // last-resort guard so a journal write can never exceed the cap.
    fact.truncate(MAX_FACT_BYTES);
    while !fact.is_char_boundary(fact.len()) {
        fact.pop();
    }
    fact
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(body: &str) -> Result<DynamicRule, String> {
        parse_rule(Path::new("rule.md"), body)
    }

    fn base(extra: &str) -> String {
        format!("---\nname: fast\nwhen: \"*\"\n{extra}---\nNotes.\n")
    }

    #[test]
    fn parses_conditions_and_every_target() {
        let rule = parse(
            "---\nname: long-turn-fast-model\npriority: 10\nwhen: turn.bytes >= 120 ; model.provider == mock ; turn.text contains alpha\nmodel: mock/mock-model-2\ntools_allow: tool/search\ntools_deny: tool/shell\nskills: release-notes, review\ninstructions: Be brief.\ndescription: Route long mock turns\nenabled: true\n---\nOperator notes.\n",
        )
        .expect("rule parses");
        assert_eq!(rule.name, "long-turn-fast-model");
        assert_eq!(rule.priority, 10);
        assert_eq!(rule.conditions.len(), 3);
        assert_eq!(rule.conditions[0].input, InputName::TurnBytes);
        assert_eq!(rule.conditions[0].op, Comparison::Ge);
        assert_eq!(rule.conditions[1].input, InputName::ModelProvider);
        assert_eq!(rule.conditions[1].op, Comparison::Eq);
        assert_eq!(rule.conditions[2].input, InputName::TurnText);
        assert_eq!(rule.conditions[2].op, Comparison::Contains);
        assert_eq!(
            rule.model,
            Some(ModelTarget {
                provider: Some("mock".to_string()),
                model: "mock-model-2".to_string()
            })
        );
        assert_eq!(rule.tools_allow, vec!["tool/search".to_string()]);
        assert_eq!(rule.tools_deny, vec!["tool/shell".to_string()]);
        assert_eq!(
            rule.skills,
            Some(vec!["release-notes".to_string(), "review".to_string()])
        );
        assert_eq!(rule.instructions.as_deref(), Some("Be brief."));
        assert_eq!(rule.description, "Route long mock turns");
        assert!(rule.enabled);
        assert_eq!(rule.body, "Operator notes.");
    }

    #[test]
    fn refusals_name_the_offending_field_or_value() {
        let missing_name = "---\nwhen: \"*\"\nmodel: mock/x\n---\n";
        assert!(parse(missing_name)
            .expect_err("missing name refuses")
            .contains("name"));
        let missing_when = "---\nname: fast\nmodel: mock/x\n---\n";
        assert!(parse(missing_when)
            .expect_err("missing when refuses")
            .contains("when"));
        let no_target = "---\nname: fast\nwhen: \"*\"\n---\n";
        assert!(parse(no_target)
            .expect_err("no target refuses")
            .contains("no target"));
        let unknown_field = base("schedule: daily\nmodel: mock/x\n");
        assert!(parse(&unknown_field)
            .expect_err("unknown field refuses")
            .contains("unknown frontmatter field"));
        let duplicate = "---\nname: fast\nname: fast\nwhen: \"*\"\nmodel: mock/x\n---\n";
        assert!(parse(duplicate)
            .expect_err("duplicate field refuses")
            .contains("duplicate frontmatter field"));
        let bad_priority = base("priority: 2000\nmodel: mock/x\n");
        assert!(parse(&bad_priority)
            .expect_err("out of range priority refuses")
            .contains("priority"));
        let bad_clause = parse("---\nname: fast\nwhen: turn.bytes > many\nmodel: mock/x\n---\n");
        assert!(bad_clause
            .expect_err("bad numeric value refuses")
            .contains("unsigned integer"));
        assert!(
            parse("---\nname: fast\nwhen: turn.bytes contains 4\nmodel: mock/x\n---\n")
                .expect_err("string op on bytes refuses")
                .contains("numeric input")
        );
        assert!(
            parse("---\nname: fast\nwhen: turn.text >= 4\nmodel: mock/x\n---\n")
                .expect_err("numeric op on text refuses")
                .contains("only turn.bytes")
        );
        assert!(
            parse("---\nname: fast\nwhen: turn.mood == happy\nmodel: mock/x\n---\n")
                .expect_err("unknown input refuses")
                .contains("unknown input")
        );
        assert!(
            parse("---\nname: fast\nwhen: turn.text ~= happy\nmodel: mock/x\n---\n")
                .expect_err("unknown operator refuses")
                .contains("unknown operator")
        );
        assert!(
            parse("---\nname: fast\nwhen: turn.text == a ; turn.text == b ; turn.text == c ; turn.text == d ; turn.text == e ; turn.text == f ; turn.text == g ; turn.text == h ; turn.text == i\nmodel: mock/x\n---\n")
                .expect_err("too many clauses refuses")
                .contains("condition clauses")
        );
        assert!(
            parse(&base("tools_allow: tool/shell\ntools_deny: tool/shell\n"))
                .expect_err("allow/deny overlap refuses")
                .contains("both")
        );
        assert!(parse(&base("model: Not A Model\n"))
            .expect_err("whitespace model refuses")
            .contains("whitespace"));
    }

    fn rule(name: &str, priority: i32, when: &str, extra: &str) -> DynamicRule {
        parse(&format!(
            "---\nname: {name}\npriority: {priority}\nwhen: {when}\n{extra}---\n"
        ))
        .expect("rule parses")
    }

    fn inputs<'a>(
        text: &'a str,
        session: &'a str,
        provider: &'a str,
        model: &'a str,
        channel: &'a str,
    ) -> ResolutionInputs<'a> {
        ResolutionInputs {
            turn_text: text,
            session_id: session,
            project_name: "wisp",
            model_provider: provider,
            model_model: model,
            caller_channel: channel,
        }
    }

    #[test]
    fn conditions_read_every_closed_input_and_operator() {
        let text = "please deploy the release";
        let context = inputs(text, "tenant-a", "mock", "base-model", "slack:channel:eng");
        let rule = rule(
            "all-inputs",
            0,
            "turn.text starts-with please ; turn.bytes >= 10 ; turn.bytes < 1000 ; session.id == tenant-a ; project.name == wisp ; model.provider == mock ; model.model != other ; caller.channel contains eng",
            "model: mock/other-model\n",
        );
        assert_eq!(
            resolve(std::slice::from_ref(&rule), &[], &context),
            Decision::Matched(Box::new(rule.clone()))
        );
        let wrong_session = inputs(text, "tenant-b", "mock", "base-model", "slack:channel:eng");
        assert_eq!(
            resolve(std::slice::from_ref(&rule), &[], &wrong_session),
            Decision::NoMatch
        );
        let wrong_channel = inputs(text, "tenant-a", "mock", "base-model", "discord:dm:1");
        assert_eq!(
            resolve(std::slice::from_ref(&rule), &[], &wrong_channel),
            Decision::NoMatch
        );
        let wrong_size = inputs("hi", "tenant-a", "mock", "base-model", "slack:channel:eng");
        assert_eq!(
            resolve(std::slice::from_ref(&rule), &[], &wrong_size),
            Decision::NoMatch
        );
    }

    #[test]
    fn precedence_is_priority_descending_then_name_ascending() {
        let rules = vec![
            rule("zeta", 5, "\"*\"", "model: mock/a\n"),
            rule("alpha", 5, "\"*\"", "model: mock/b\n"),
            rule("low", -1, "\"*\"", "model: mock/c\n"),
        ];
        let context = inputs("x", "s", "mock", "m", "");
        match resolve(&rules, &[], &context) {
            Decision::Matched(rule) => assert_eq!(rule.name, "alpha"),
            other => panic!("expected alpha match, got {other:?}"),
        }
        let higher = vec![
            rule("low", 0, "\"*\"", "model: mock/a\n"),
            rule("high", 50, "\"*\"", "model: mock/b\n"),
        ];
        match resolve(&higher, &[], &context) {
            Decision::Matched(rule) => assert_eq!(rule.name, "high"),
            other => panic!("expected high match, got {other:?}"),
        }
    }

    #[test]
    fn disabled_rules_never_match_and_invalid_files_fail_closed() {
        let disabled = rule("off", 0, "\"*\"", "enabled: false\nmodel: mock/x\n");
        let context = inputs("x", "s", "mock", "m", "");
        assert_eq!(resolve(&[disabled], &[], &context), Decision::NoMatch);
        match resolve(&[], &["bad.md: unknown field".to_string()], &context) {
            Decision::Error(reason) => assert!(reason.contains("bad.md"), "{reason}"),
            other => panic!("expected error, got {other:?}"),
        }
    }

    #[test]
    fn fact_shapes_carry_rule_choice_and_error_reason() {
        let rule = rule(
            "fast",
            0,
            "\"*\"",
            "model: mock/fast-model\ntools_allow: tool/search\ntools_deny: tool/shell\nskills: alpha, beta\ninstructions: Be brief.\n",
        );
        let fact = fact_matched(&rule);
        assert!(fact.contains("\"rule\":\"fast\""), "{fact}");
        assert!(fact.contains("\"outcome\":\"matched\""), "{fact}");
        assert!(fact.contains("\"model\":\"mock/fast-model\""), "{fact}");
        assert!(fact.contains("\"tools_allow\":[\"tool/search\"]"), "{fact}");
        assert!(fact.contains("\"tools_deny\":[\"tool/shell\"]"), "{fact}");
        assert!(fact.contains("\"skills\":[\"alpha\",\"beta\"]"), "{fact}");
        assert!(fact.contains("\"instructions\":\"Be brief.\""), "{fact}");
        assert!(fact.contains("\"reason\":null"), "{fact}");
        assert!(fact.len() <= MAX_FACT_BYTES);
        let no_match = fact_no_match();
        assert!(no_match.contains("\"outcome\":\"no-match\""), "{no_match}");
        let error = fact_error("unknown tool \"tool/nope\"");
        assert!(error.contains("\"outcome\":\"error\""), "{error}");
        assert!(error.contains("tool/nope"), "{error}");
    }

    #[test]
    fn discovery_reads_sorted_rules_reports_invalid_and_duplicates() {
        let dir =
            std::env::temp_dir().join(format!("wisp-dynamics-discovery-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let dynamics = dir.join(DYNAMICS_DIR);
        std::fs::create_dir_all(&dynamics).expect("dirs");
        std::fs::write(dynamics.join("b.md"), base("model: mock/b\n")).expect("write");
        std::fs::write(
            dynamics.join("a.md"),
            "---\nname: fast\nwhen: \"*\"\nmodel: mock/a\n---\n",
        )
        .expect("write duplicate");
        std::fs::write(dynamics.join("broken.md"), "---\nname: broken\n---\n").expect("write");
        std::fs::write(dynamics.join(".hidden.md"), base("model: mock/x\n")).expect("write");
        let discovery = discover_all(&dir);
        assert_eq!(discovery.rules.len(), 1);
        assert_eq!(discovery.rules[0].name, "fast");
        assert!(discovery.invalid.len() >= 2, "{:?}", discovery.invalid);
        assert!(discovery
            .invalid
            .iter()
            .any(|item| item.contains("declared twice")));
        assert!(discovery
            .invalid
            .iter()
            .any(|item| item.contains("broken.md")));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
