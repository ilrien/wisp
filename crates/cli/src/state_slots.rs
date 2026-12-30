//! Durable session state slots and the opt-in built-in `tool/state`
//! (`docs/design/session-state-v0.md`).
//!
//! Slots are declared as markdown assets under `.wisp-chat/state/*.md`
//! with a JSON initial value and a per-slot byte bound. The optional
//! built-in lets a turn `get`, `set`, or shallow-`update` a declared
//! slot and read a bounded `view` projection of the session context and
//! slots. Every successful mutation journals an `eve/state-set-v0` fact
//! through the loop's schema-tagged custom envelope; a reopened session
//! reconstructs each declared slot from the journal, last fact wins.

use provider::JVal;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// The optional built-in host tool shipped by this module.
pub(crate) const TOOL: &str = "tool/state";
/// The `tools.builtins` name that enables this capability.
pub(crate) const BUILTIN_NAME: &str = config::BUILTIN_STATE;
/// Provider-facing description; kept short because it rides every
/// request whenever the optional built-in is enabled.
pub(crate) const TOOL_DESCRIPTION: &str = "read or mutate declared durable session state slots; op is get, set, update, or view; get needs slot; set needs slot and value JSON; update needs slot and patch JSON object (shallow merge, null removes a key); view returns the session context and every declared slot";
/// Directory every project's state slot declarations live in.
pub(crate) const STATE_DIR: &str = ".wisp-chat/state";
/// Largest complete declaration file accepted, in bytes.
pub(crate) const MAX_DECL_FILE_BYTES: u64 = 16 * 1024;
/// Largest slot name accepted, in bytes.
pub(crate) const MAX_NAME_BYTES: usize = 64;
/// Most declarations one project may carry.
pub(crate) const MAX_SLOTS: usize = 16;
/// Default per-slot value bound, in bytes.
pub(crate) const DEFAULT_SLOT_BYTES: usize = 4096;
/// Smallest accepted per-slot value bound, in bytes.
pub(crate) const MIN_SLOT_BYTES: usize = 64;
/// Hard ceiling for a per-slot value bound, in bytes.
pub(crate) const MAX_SLOT_BYTES: usize = 16 * 1024;
/// Largest one-line description accepted, in bytes.
pub(crate) const MAX_DESCRIPTION_BYTES: usize = 200;
/// Largest notes body accepted, in bytes (never executed).
pub(crate) const MAX_BODY_BYTES: usize = 8192;
/// Largest view result accepted, in bytes.
pub(crate) const MAX_VIEW_BYTES: usize = 65536;
const MAX_REASON_BYTES: usize = 512;

/// One declared session state slot.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct StateSlot {
    pub(crate) name: String,
    pub(crate) initial: JVal,
    pub(crate) max_bytes: usize,
    pub(crate) description: String,
    pub(crate) body: String,
    pub(crate) path: PathBuf,
}

/// What one discovery pass found.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct StateDiscovery {
    pub(crate) slots: Vec<StateSlot>,
    pub(crate) invalid: Vec<String>,
}

/// One slot's current value and revision.
#[derive(Debug, Clone, PartialEq)]
struct SlotValue {
    revision: u64,
    value: JVal,
}

/// A state fact waiting for the session to append it to the journal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PendingStateFact {
    pub(crate) slot: String,
    pub(crate) payload: String,
}

/// The session's state-slot runtime, shared between the session (which
/// owns the journal) and the executor (which runs `tool/state`).
#[derive(Debug, Clone, Default)]
pub(crate) struct StateRuntime {
    slots: Vec<StateSlot>,
    invalid: Vec<String>,
    values: BTreeMap<String, SlotValue>,
    persisted: BTreeMap<String, SlotValue>,
    pending: Vec<PendingStateFact>,
}

/// Shared handle installed on both sides of one session.
pub(crate) type SharedState = Rc<RefCell<StateRuntime>>;

impl StateRuntime {
    /// Discovers and validates declarations under a project root. Missing
    /// directories are an empty slot set; an untrusted project skips
    /// declarations without an error.
    pub(crate) fn load(project_dir: &Path, trust: Option<config::trust::Trust>) -> Self {
        if trust == Some(config::trust::Trust::Never) {
            return Self::default();
        }
        let discovery = discover_all(project_dir);
        let mut runtime = Self {
            slots: discovery.slots,
            invalid: discovery.invalid,
            values: BTreeMap::new(),
            persisted: BTreeMap::new(),
            pending: Vec::new(),
        };
        runtime.reset_to_initial();
        runtime
    }

    /// Replaces declarations in place from the current project directory
    /// (used by `/reload`, `/new`, and restore). Journal values are
    /// rebuilt separately by [`Self::reconstruct`].
    pub(crate) fn reload_declarations(
        &mut self,
        project_dir: &Path,
        trust: Option<config::trust::Trust>,
    ) {
        let fresh = Self::load(project_dir, trust);
        *self = fresh;
    }

    fn reset_to_initial(&mut self) {
        self.values.clear();
        self.persisted.clear();
        self.pending.clear();
        for slot in &self.slots {
            let initial = SlotValue {
                revision: 0,
                value: slot.initial.clone(),
            };
            self.values.insert(slot.name.clone(), initial.clone());
            self.persisted.insert(slot.name.clone(), initial);
        }
    }

    /// Rebuilds every declared slot from the session journal, last
    /// well-formed `eve/state-set-v0` fact per declared slot wins.
    /// Undeclared slots are ignored; malformed facts leave the previous
    /// value in place.
    pub(crate) fn reconstruct(
        &mut self,
        root: &Path,
        session: &corelib::SessionId,
    ) -> Result<(), String> {
        self.reset_to_initial();
        let segments = root.join("segments");
        corelib::segments::replay_session_dir(&segments, session, |item| {
            let corelib::journal::ReplayItem::Record(record) = item else {
                return true;
            };
            let event = record.event();
            if event.kind != corelib::EventKind::Custom {
                return true;
            }
            let text = String::from_utf8_lossy(&event.payload);
            let Some(body) = text
                .strip_prefix(looplib::STATE_SET_SCHEMA)
                .and_then(|body| body.strip_prefix('\n'))
            else {
                return true;
            };
            if let Some((slot, revision, value)) = parse_fact(body) {
                if self.slots.iter().any(|declared| declared.name == slot) {
                    let applied = SlotValue { revision, value };
                    self.values.insert(slot.clone(), applied.clone());
                    self.persisted.insert(slot, applied);
                }
            }
            true
        })
        .map_err(|error| format!("state journal replay failed: {error:?}"))?;
        Ok(())
    }

    /// Whether any declaration file exists (valid or invalid).
    pub(crate) fn has_declarations(&self) -> bool {
        !self.slots.is_empty() || !self.invalid.is_empty()
    }

    /// The pending journal facts the session has not appended yet.
    pub(crate) fn take_pending(&mut self) -> Vec<PendingStateFact> {
        std::mem::take(&mut self.pending)
    }

    /// Marks a fact committed: the live value becomes the persisted truth.
    pub(crate) fn confirm_fact(&mut self, fact: &PendingStateFact) {
        if let Some(value) = self.values.get(&fact.slot).cloned() {
            self.persisted.insert(fact.slot.clone(), value);
        }
    }

    /// Rolls a slot back to its last journaled value after the journal
    /// refused the mutation's fact.
    pub(crate) fn rollback_fact(&mut self, fact: &PendingStateFact) {
        if let Some(persisted) = self.persisted.get(&fact.slot).cloned() {
            self.values.insert(fact.slot.clone(), persisted);
        }
    }

    /// Runs one `tool/state` call. Every failure is a named reason the
    /// model reads as the call's failed result.
    pub(crate) fn run(
        &mut self,
        args: &[u8],
        ctx: Option<&looplib::SessionContext>,
    ) -> Result<String, String> {
        if let Some(reason) = self.invalid.first() {
            return Err(bounded_reason(&format!(
                "state declarations invalid: {reason}"
            )));
        }
        let value =
            provider::parse_json(args).map_err(|_| "state requires a JSON object".to_string())?;
        let JVal::Obj(fields) = value else {
            return Err("state requires a JSON object".to_string());
        };
        let op = fields
            .iter()
            .rev()
            .find(|(key, _)| key == "op")
            .and_then(|(_, value)| value.as_str())
            .ok_or_else(|| "op is required and must be a string".to_string())?;
        match op {
            "get" => {
                self.reject_extra(&fields, &["op", "slot"])?;
                let slot = required_string(&fields, "slot")?;
                let current = self.current(&slot)?;
                Ok(result_get_set("get", &slot, &current))
            }
            "set" => {
                self.reject_extra(&fields, &["op", "slot", "value"])?;
                let slot = required_string(&fields, "slot")?;
                let value = fields
                    .iter()
                    .rev()
                    .find(|(key, _)| key == "value")
                    .map(|(_, value)| value.clone())
                    .ok_or_else(|| "value is required".to_string())?;
                self.mutate("set", &slot, value)
            }
            "update" => {
                self.reject_extra(&fields, &["op", "slot", "patch"])?;
                let slot = required_string(&fields, "slot")?;
                let patch = fields
                    .iter()
                    .rev()
                    .find(|(key, _)| key == "patch")
                    .map(|(_, value)| value.clone())
                    .ok_or_else(|| "patch is required".to_string())?;
                let JVal::Obj(patch_fields) = patch else {
                    return Err("patch must be a JSON object".to_string());
                };
                let current = self.current(&slot)?;
                if !matches!(&current.value, JVal::Obj(_)) {
                    return Err(format!(
                        "update requires slot {slot:?} to hold a JSON object"
                    ));
                }
                let merged = merge_object(current.value, patch_fields);
                self.mutate("update", &slot, merged)
            }
            "view" => {
                self.reject_extra(&fields, &["op"])?;
                let mut out = String::from("{\"status\":\"ok\",\"op\":\"view\",");
                match ctx {
                    Some(ctx) => {
                        out.push_str(&format!(
                            "\"session\":{},\"branch\":{},\"turn\":{},",
                            provider::esc(ctx.session.as_str()),
                            provider::esc(ctx.branch.as_str()),
                            ctx.turn
                        ));
                    }
                    None => out.push_str("\"session\":null,\"branch\":null,\"turn\":0,"),
                }
                out.push_str("\"slots\":[");
                for (index, slot) in self.slots.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    let current = self.current(&slot.name)?;
                    out.push_str(&format!(
                        "{{\"slot\":{},\"revision\":{},\"value\":{}}}",
                        provider::esc(&slot.name),
                        current.revision,
                        crate::code_mode::encode_json(&current.value)
                    ));
                }
                out.push_str("]}");
                if out.len() > MAX_VIEW_BYTES {
                    return Err(format!(
                        "view exceeds the {MAX_VIEW_BYTES}-byte result bound"
                    ));
                }
                Ok(out)
            }
            other => Err(format!(
                "unknown op {other:?} (expected get, set, update, or view)"
            )),
        }
    }

    fn reject_extra(&self, fields: &[(String, JVal)], allowed: &[&str]) -> Result<(), String> {
        for (key, _) in fields {
            if !allowed.contains(&key.as_str()) {
                return Err(format!("unknown field {key:?} for this op"));
            }
        }
        Ok(())
    }

    fn current(&self, slot: &str) -> Result<SlotValue, String> {
        if !self.slots.iter().any(|declared| declared.name == slot) {
            return Err(format!("unknown state slot {slot:?}"));
        }
        self.values
            .get(slot)
            .cloned()
            .ok_or_else(|| format!("state slot {slot:?} has no value"))
    }

    fn mutate(&mut self, op: &str, slot: &str, value: JVal) -> Result<String, String> {
        let max_bytes = self
            .slots
            .iter()
            .find(|declared| declared.name == slot)
            .map(|declared| declared.max_bytes)
            .ok_or_else(|| format!("unknown state slot {slot:?}"))?;
        let current = self.current(slot)?;
        let encoded_value = crate::code_mode::encode_json(&value);
        if encoded_value.len() > max_bytes {
            return Err(format!(
                "value exceeds slot {slot:?} max_bytes ({} > {max_bytes})",
                encoded_value.len()
            ));
        }
        let revision = current.revision.saturating_add(1);
        let next = SlotValue {
            revision,
            value: value.clone(),
        };
        let payload = format!(
            "{{\"slot\":{},\"revision\":{revision},\"value\":{encoded_value}}}",
            provider::esc(slot)
        );
        if payload.len() > looplib::MAX_STATE_SET_BYTES {
            return Err(format!(
                "state fact exceeds the {}-byte bound",
                looplib::MAX_STATE_SET_BYTES
            ));
        }
        self.values.insert(slot.to_string(), next.clone());
        self.pending.push(PendingStateFact {
            slot: slot.to_string(),
            payload,
        });
        Ok(result_get_set(op, slot, &next))
    }
}

/// Discovers and validates every declaration under a project root.
pub(crate) fn discover_all(root: &Path) -> StateDiscovery {
    discover_dir(&root.join(STATE_DIR))
}

/// Discovers every declaration file directly under `dir`. A missing
/// directory is an empty slot set.
pub(crate) fn discover_dir(dir: &Path) -> StateDiscovery {
    let mut discovery = StateDiscovery::default();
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
        match read_slot(&path) {
            Ok(slot) => {
                if let Some((_, first)) = seen.iter().find(|(name, _)| name == &slot.name) {
                    discovery.invalid.push(format!(
                        "state slot {:?} declared twice: {} and {}",
                        slot.name,
                        first.display(),
                        path.display()
                    ));
                    continue;
                }
                seen.push((slot.name.clone(), path.clone()));
                discovery.slots.push(slot);
            }
            Err(reason) => discovery
                .invalid
                .push(format!("{}: {reason}", path.display())),
        }
    }
    if discovery.slots.len() > MAX_SLOTS {
        discovery.invalid.push(format!(
            "at most {MAX_SLOTS} state slots may be declared (found {})",
            discovery.slots.len()
        ));
    }
    discovery
}

/// Reads and validates one declaration file.
pub(crate) fn read_slot(path: &Path) -> Result<StateSlot, String> {
    let metadata = std::fs::metadata(path).map_err(|error| format!("unreadable: {error}"))?;
    if metadata.len() > MAX_DECL_FILE_BYTES {
        return Err(format!("file is over the {MAX_DECL_FILE_BYTES}-byte cap"));
    }
    let text = std::fs::read_to_string(path).map_err(|error| format!("unreadable: {error}"))?;
    parse_slot(path, &text)
}

/// Parses one slot declaration from its file text.
pub(crate) fn parse_slot(path: &Path, text: &str) -> Result<StateSlot, String> {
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
    let allowed = ["name", "initial", "max_bytes", "description"];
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
    let max_bytes = match fields.get("max_bytes") {
        Some(raw) => {
            let parsed = raw
                .trim()
                .parse::<usize>()
                .map_err(|_| format!("max_bytes must be an integer, got {raw:?}"))?;
            if !(MIN_SLOT_BYTES..=MAX_SLOT_BYTES).contains(&parsed) {
                return Err(format!(
                    "max_bytes must be in {MIN_SLOT_BYTES}..={MAX_SLOT_BYTES}, got {parsed}"
                ));
            }
            parsed
        }
        None => DEFAULT_SLOT_BYTES,
    };
    let initial = match fields.get("initial") {
        Some(raw) => {
            let parsed = provider::parse_json(raw.as_bytes())
                .map_err(|_| format!("initial is not valid JSON: {raw:?}"))?;
            let encoded = crate::code_mode::encode_json(&parsed);
            if encoded.len() > max_bytes {
                return Err(format!(
                    "initial value exceeds max_bytes ({} > {max_bytes})",
                    encoded.len()
                ));
            }
            parsed
        }
        None => JVal::Null,
    };
    let description = fields.get("description").cloned().unwrap_or_default();
    if description.len() > MAX_DESCRIPTION_BYTES {
        return Err(format!(
            "description must be at most {MAX_DESCRIPTION_BYTES} bytes"
        ));
    }
    if description.chars().any(char::is_control) {
        return Err("description must be one line".to_string());
    }
    Ok(StateSlot {
        name,
        initial,
        max_bytes,
        description,
        body,
        path: path.to_path_buf(),
    })
}

fn parse_fields(frontmatter: &str) -> Result<BTreeMap<String, String>, String> {
    let mut fields = BTreeMap::new();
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

fn required_string(fields: &[(String, JVal)], key: &str) -> Result<String, String> {
    fields
        .iter()
        .rev()
        .find(|(name, _)| name == key)
        .and_then(|(_, value)| value.as_str())
        .map(str::to_string)
        .ok_or_else(|| format!("{key} is required and must be a string"))
}

fn merge_object(current: JVal, patch: Vec<(String, JVal)>) -> JVal {
    let JVal::Obj(mut members) = current else {
        return current;
    };
    for (key, value) in patch {
        if matches!(value, JVal::Null) {
            members.retain(|(name, _)| name != &key);
        } else if let Some(existing) = members.iter_mut().find(|(name, _)| name == &key) {
            existing.1 = value;
        } else {
            members.push((key, value));
        }
    }
    JVal::Obj(members)
}

fn result_get_set(op: &str, slot: &str, value: &SlotValue) -> String {
    format!(
        "{{\"status\":\"ok\",\"op\":{},\"slot\":{},\"revision\":{},\"value\":{}}}",
        provider::esc(op),
        provider::esc(slot),
        value.revision,
        crate::code_mode::encode_json(&value.value)
    )
}

/// Parses a journaled `eve/state-set-v0` body into (slot, revision, value).
pub(crate) fn parse_fact(body: &str) -> Option<(String, u64, JVal)> {
    if body.len() > looplib::MAX_STATE_SET_BYTES {
        return None;
    }
    let value = provider::parse_json(body.as_bytes()).ok()?;
    let JVal::Obj(_) = &value else {
        return None;
    };
    let slot = value.get("slot")?.as_str()?.to_string();
    if slot.is_empty() || slot.len() > MAX_NAME_BYTES {
        return None;
    }
    let revision = value.get("revision")?.as_u64()?;
    if revision == 0 {
        return None;
    }
    let stored = value.get("value")?.clone();
    Some((slot, revision, stored))
}

fn bounded_reason(reason: &str) -> String {
    if reason.len() <= MAX_REASON_BYTES {
        return reason.to_string();
    }
    let mut boundary = MAX_REASON_BYTES;
    while boundary > 0 && !reason.is_char_boundary(boundary) {
        boundary -= 1;
    }
    reason[..boundary].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(body: &str) -> Result<StateSlot, String> {
        parse_slot(Path::new("slot.md"), body)
    }

    #[test]
    fn parses_declarations_and_refuses_bad_fields() {
        let slot = parse(
            "---\nname: progress\ninitial: {\"step\": 0, \"notes\": []}\nmax_bytes: 256\ndescription: Progress\n---\nNotes.\n",
        )
        .expect("slot parses");
        assert_eq!(slot.name, "progress");
        assert_eq!(slot.max_bytes, 256);
        assert_eq!(slot.description, "Progress");
        assert_eq!(slot.body, "Notes.");
        assert_eq!(
            crate::code_mode::encode_json(&slot.initial),
            "{\"step\":0,\"notes\":[]}"
        );
        assert!(parse("---\nname: x\nunknown: y\n---\n")
            .expect_err("unknown field")
            .contains("unknown frontmatter field"));
        assert!(parse("---\nname: bad name\n---\n")
            .expect_err("bad name")
            .contains("outside"));
        assert!(parse("---\nname: x\nmax_bytes: 10\n---\n")
            .expect_err("small bound")
            .contains("max_bytes"));
        assert!(parse("---\nname: x\nmax_bytes: 99999\n---\n")
            .expect_err("large bound")
            .contains("max_bytes"));
        assert!(parse("---\nname: x\ninitial: {not json\n---\n")
            .expect_err("invalid initial")
            .contains("initial"));
        assert!(parse("---\nname: x\nname: x\n---\n")
            .expect_err("duplicate")
            .contains("duplicate"));
        let missing = parse("---\ninitial: 1\n---\n").expect_err("missing name");
        assert!(missing.contains("name"));
        let default_null = parse("---\nname: x\n---\n").expect("default initial");
        assert_eq!(default_null.initial, JVal::Null);
        assert_eq!(default_null.max_bytes, DEFAULT_SLOT_BYTES);
    }

    #[test]
    fn discovery_reads_sorted_files_and_reports_invalid_and_duplicates() {
        let root = std::env::temp_dir().join(format!(
            "wisp-state-discovery-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let dir = root.join(STATE_DIR);
        std::fs::create_dir_all(&dir).expect("dirs");
        std::fs::write(dir.join("b.md"), "---\nname: beta\ninitial: 2\n---\n").expect("write");
        std::fs::write(dir.join("a.md"), "---\nname: beta\ninitial: 1\n---\n")
            .expect("write duplicate");
        std::fs::write(dir.join("broken.md"), "---\nname: broken\n---\n").expect("write");
        std::fs::write(dir.join(".hidden.md"), "---\nname: hidden\n---\n").expect("write");
        let discovery = discover_all(&root);
        assert_eq!(discovery.slots.len(), 1);
        assert_eq!(discovery.slots[0].name, "beta");
        assert!(discovery
            .invalid
            .iter()
            .any(|item| item.contains("declared twice")));
        assert!(discovery
            .invalid
            .iter()
            .any(|item| item.contains("broken.md")));
        let _ = std::fs::remove_dir_all(&root);
    }

    fn runtime(initial: &str) -> StateRuntime {
        let root = std::env::temp_dir().join(format!(
            "wisp-state-runtime-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let dir = root.join(STATE_DIR);
        std::fs::create_dir_all(&dir).expect("dirs");
        std::fs::write(
            dir.join("progress.md"),
            format!("---\nname: progress\ninitial: {initial}\nmax_bytes: 48\n---\n"),
        )
        .expect("write");
        let runtime = StateRuntime::load(&root, None);
        let _ = std::fs::remove_dir_all(&root);
        runtime
    }

    #[test]
    fn get_set_update_and_view_shapes_and_bounds() {
        let mut state = runtime("{\"count\":0}");
        let got = state
            .run(br#"{"op":"get","slot":"progress"}"#, None)
            .expect("get default");
        assert_eq!(
            got,
            "{\"status\":\"ok\",\"op\":\"get\",\"slot\":\"progress\",\"revision\":0,\"value\":{\"count\":0}}"
        );
        let set = state
            .run(
                br#"{"op":"set","slot":"progress","value":{"count":1,"tag":"a"}}"#,
                None,
            )
            .expect("set");
        assert!(set.contains("\"op\":\"set\""), "{set}");
        assert!(set.contains("\"revision\":1"), "{set}");
        let updated = state
            .run(
                br#"{"op":"update","slot":"progress","patch":{"count":2,"tag":null}}"#,
                None,
            )
            .expect("update");
        assert!(updated.contains("\"op\":\"update\""), "{updated}");
        assert!(updated.contains("\"value\":{\"count\":2}"), "{updated}");
        let pending = state.take_pending();
        assert_eq!(pending.len(), 2);
        assert!(pending[1].payload.contains("\"revision\":2"));
        let view = state.run(br#"{"op":"view"}"#, None).expect("view");
        assert!(view.contains(
            "\"slots\":[{\"slot\":\"progress\",\"revision\":2,\"value\":{\"count\":2}}]"
        ));
        assert!(state
            .run(br#"{"op":"get","slot":"missing"}"#, None)
            .expect_err("unknown slot")
            .contains("unknown state slot"));
        let big = format!(
            "{{\"op\":\"set\",\"slot\":\"progress\",\"value\":\"{}\"}}",
            "x".repeat(64)
        );
        assert!(state
            .run(big.as_bytes(), None)
            .expect_err("bound")
            .contains("max_bytes"));
        assert!(state
            .run(br#"{"op":"update","slot":"progress","patch":[]}"#, None)
            .expect_err("non-object patch")
            .contains("patch"));
        assert!(state
            .run(br#"{"op":"get","slot":"progress","extra":1}"#, None)
            .expect_err("extra field")
            .contains("unknown field"));
        assert!(state
            .run(br#"{"op":"bogus"}"#, None)
            .expect_err("unknown op")
            .contains("unknown op"));
    }

    #[test]
    fn update_requires_an_object_value_and_rollback_restores_persisted() {
        let mut state = runtime("3");
        assert!(state
            .run(
                br#"{"op":"update","slot":"progress","patch":{"a":1}}"#,
                None
            )
            .expect_err("non-object value")
            .contains("JSON object"));
        let mut obj = runtime("{\"a\":1}");
        obj.run(br#"{"op":"set","slot":"progress","value":{"a":2}}"#, None)
            .expect("set");
        let fact = obj.take_pending().remove(0);
        obj.rollback_fact(&fact);
        let got = obj
            .run(br#"{"op":"get","slot":"progress"}"#, None)
            .expect("get");
        assert!(got.contains("\"value\":{\"a\":1}"), "{got}");
        assert!(got.contains("\"revision\":0"), "{got}");
    }

    #[test]
    fn invalid_declarations_fail_every_operation_closed() {
        let root = std::env::temp_dir().join(format!(
            "wisp-state-invalid-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let dir = root.join(STATE_DIR);
        std::fs::create_dir_all(&dir).expect("dirs");
        std::fs::write(dir.join("broken.md"), "---\nname: broken\n---\n").expect("write");
        let mut state = StateRuntime::load(&root, None);
        let error = state
            .run(br#"{"op":"view"}"#, None)
            .expect_err("invalid set fails closed");
        assert!(error.contains("state declarations invalid"), "{error}");
        let trusted_skipped = StateRuntime::load(&root, Some(config::trust::Trust::Never));
        assert!(trusted_skipped.invalid.is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn parse_fact_accepts_well_formed_and_rejects_bad() {
        let parsed = parse_fact("{\"slot\":\"progress\",\"revision\":2,\"value\":{\"a\":1}}")
            .expect("fact parses");
        assert_eq!(parsed.0, "progress");
        assert_eq!(parsed.1, 2);
        assert_eq!(crate::code_mode::encode_json(&parsed.2), "{\"a\":1}");
        assert!(parse_fact("{\"slot\":\"progress\",\"revision\":0,\"value\":null}").is_none());
        assert!(parse_fact("not json").is_none());
        assert!(parse_fact("{\"slot\":\"progress\",\"revision\":1}").is_none());
    }
}
