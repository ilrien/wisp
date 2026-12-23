//! Persistent browser-companion state, project sources, search, branching,
//! and declarative UI contribution projection.

use crate::command_contrib::ContribIndex;
use crate::memory::MemoryStore;
use corelib::{EventKind, Sequence, SessionId};
use frontend::contrib::{ModeView, UiKind, UiRegistry, UiSpec, UI_SCHEMA_VERSION};
use frontend::{Capability, FrontendHello, FrontendKind, Session};
use provider::{parse_json, JVal};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read as _;
use std::path::{Path, PathBuf};

const MAX_STATE_FILE_BYTES: usize = 64 * 1024;
const MAX_SOURCES: usize = 24;
const MAX_SOURCE_TEXT_BYTES: usize = 4096;
const MAX_INSTRUCTION_BYTES: usize = 8192;
const MAX_FILE_PREVIEW_BYTES: usize = 16 * 1024;
const MAX_SEARCH_PROJECTS: usize = 64;
const MAX_SEARCH_SESSIONS: usize = 128;
const MAX_SEARCH_EVENTS_PER_SESSION: usize = 2000;
const MAX_SEARCH_HITS: usize = 40;
const MAX_CONTRIB_FIXTURE_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Default)]
pub(crate) struct StoredProjectPrefs {
    pub(crate) name: Option<String>,
    pub(crate) icon: Option<String>,
    pub(crate) color: Option<String>,
    pub(crate) pin: bool,
    pub(crate) hidden: bool,
    pub(crate) visited: u64,
    pub(crate) last: Option<String>,
    pub(crate) default_model: Option<String>,
    pub(crate) note: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct StoredSessionPrefs {
    pub(crate) name: Option<String>,
    pub(crate) pin: bool,
    pub(crate) archived: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct StoredSource {
    pub(crate) id: String,
    pub(crate) source: String,
    pub(crate) session: String,
    pub(crate) sequence: u64,
    pub(crate) saved_at: u64,
    pub(crate) text: String,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct StoredProjectData {
    pub(crate) prefs: StoredProjectPrefs,
    pub(crate) sessions: BTreeMap<String, StoredSessionPrefs>,
    pub(crate) sources: Vec<StoredSource>,
}

#[derive(Debug, Clone)]
pub(crate) struct WebContribItem {
    pub(crate) id: String,
    pub(crate) owner: String,
    pub(crate) name: String,
    pub(crate) kind: String,
    pub(crate) capability: String,
    pub(crate) available: bool,
    pub(crate) reason: String,
    pub(crate) title: String,
    pub(crate) body: String,
}

pub(crate) fn json_string(value: &str) -> String {
    let mut out = String::new();
    corelib::write_json_string(&mut out, value);
    out
}

fn fnv1a_hex(bytes: &[u8]) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

fn state_dir() -> Result<PathBuf, (u16, &'static str)> {
    if let Some(custom) = std::env::var_os("WISP_WEB_STATE_DIR").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(custom));
    }
    let creds = config::credentials::default_path()
        .map_err(|_| (500, "Web state directory unavailable"))?;
    let parent = creds
        .parent()
        .ok_or((500, "Web state directory unavailable"))?;
    Ok(parent.join("web-state"))
}

fn project_state_path(project_dir: &Path) -> Result<PathBuf, (u16, &'static str)> {
    let canonical =
        std::fs::canonicalize(project_dir).unwrap_or_else(|_| project_dir.to_path_buf());
    let key = fnv1a_hex(canonical.to_string_lossy().as_bytes());
    Ok(state_dir()?.join(format!("{key}.json")))
}

fn read_bounded_file(path: &Path, limit: usize) -> std::io::Result<(Vec<u8>, bool)> {
    let file = std::fs::File::open(path)?;
    let mut buf = Vec::new();
    file.take((limit + 1) as u64).read_to_end(&mut buf)?;
    let truncated = buf.len() > limit;
    if truncated {
        buf.truncate(limit);
    }
    Ok((buf, truncated))
}

fn jval_bool(val: Option<&JVal>) -> Option<bool> {
    match val {
        Some(JVal::Bool(b)) => Some(*b),
        _ => None,
    }
}

pub(crate) fn load_project_data(project_dir: &Path) -> StoredProjectData {
    let Ok(path) = project_state_path(project_dir) else {
        return StoredProjectData::default();
    };
    let Ok((bytes, truncated)) = read_bounded_file(&path, MAX_STATE_FILE_BYTES) else {
        return StoredProjectData::default();
    };
    if truncated {
        return StoredProjectData::default();
    }
    let Ok(doc) = parse_json(&bytes) else {
        return StoredProjectData::default();
    };
    let mut data = StoredProjectData::default();
    if let Some(prefs) = doc.get("prefs") {
        data.prefs = StoredProjectPrefs {
            name: prefs.get("name").and_then(JVal::as_str).map(str::to_owned),
            icon: prefs.get("icon").and_then(JVal::as_str).map(str::to_owned),
            color: prefs.get("color").and_then(JVal::as_str).map(str::to_owned),
            pin: jval_bool(prefs.get("pin")).unwrap_or(false),
            hidden: jval_bool(prefs.get("hidden")).unwrap_or(false),
            visited: prefs.get("visited").and_then(JVal::as_u64).unwrap_or(0),
            last: prefs.get("last").and_then(JVal::as_str).map(str::to_owned),
            default_model: prefs
                .get("default_model")
                .and_then(JVal::as_str)
                .map(str::to_owned),
            note: prefs.get("note").and_then(JVal::as_str).map(str::to_owned),
        };
    }
    if let Some(JVal::Obj(pairs)) = doc.get("sessions") {
        for (key, value) in pairs {
            data.sessions.insert(
                key.clone(),
                StoredSessionPrefs {
                    name: value.get("name").and_then(JVal::as_str).map(str::to_owned),
                    pin: jval_bool(value.get("pin")).unwrap_or(false),
                    archived: jval_bool(value.get("archived")).unwrap_or(false),
                },
            );
        }
    }
    if let Some(JVal::Arr(items)) = doc.get("sources") {
        for item in items.iter().take(MAX_SOURCES) {
            let Some(id) = item.get("id").and_then(JVal::as_str) else {
                continue;
            };
            let Some(source) = item.get("source").and_then(JVal::as_str) else {
                continue;
            };
            let Some(text) = item.get("text").and_then(JVal::as_str) else {
                continue;
            };
            data.sources.push(StoredSource {
                id: id.to_owned(),
                source: source.to_owned(),
                session: item
                    .get("session")
                    .and_then(JVal::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                sequence: item.get("sequence").and_then(JVal::as_u64).unwrap_or(0),
                saved_at: item.get("saved_at").and_then(JVal::as_u64).unwrap_or(0),
                text: truncate_utf8(text, MAX_SOURCE_TEXT_BYTES).0.to_owned(),
            });
        }
    }
    data
}

fn save_project_data(
    project_dir: &Path,
    data: &StoredProjectData,
) -> Result<(), (u16, &'static str)> {
    let path = project_state_path(project_dir)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|_| (500, "Cannot create web state directory"))?;
    }
    let json = serialize_project_data(data);
    if json.len() > MAX_STATE_FILE_BYTES {
        return Err((413, "Project web state exceeds budget"));
    }
    crate::session::write_file_atomic(&path, json.as_bytes())
        .map_err(|_| (500, "Cannot persist project web state"))
}

fn opt_json(value: &Option<String>) -> String {
    value
        .as_deref()
        .map(json_string)
        .unwrap_or_else(|| "null".to_string())
}

pub(crate) fn project_prefs_json(prefs: &StoredProjectPrefs) -> String {
    format!(
        r#"{{"name":{},"icon":{},"color":{},"pin":{},"hidden":{},"visited":{},"last":{},"default_model":{},"note":{}}}"#,
        opt_json(&prefs.name),
        opt_json(&prefs.icon),
        opt_json(&prefs.color),
        prefs.pin,
        prefs.hidden,
        prefs.visited,
        opt_json(&prefs.last),
        opt_json(&prefs.default_model),
        opt_json(&prefs.note),
    )
}

pub(crate) fn session_prefs_json(map: &BTreeMap<String, StoredSessionPrefs>) -> String {
    let entries = map
        .iter()
        .map(|(key, value)| {
            format!(
                r#"{}:{{"name":{},"pin":{},"archived":{}}}"#,
                json_string(key),
                opt_json(&value.name),
                value.pin,
                value.archived
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    format!("{{{entries}}}")
}

fn serialize_project_data(data: &StoredProjectData) -> String {
    let sources = data
        .sources
        .iter()
        .map(source_json)
        .collect::<Vec<_>>()
        .join(",");
    format!(
        r#"{{"prefs":{},"sessions":{},"sources":[{sources}]}}"#,
        project_prefs_json(&data.prefs),
        session_prefs_json(&data.sessions)
    )
}

fn source_json(item: &StoredSource) -> String {
    format!(
        r#"{{"id":{},"source":{},"session":{},"sequence":{},"saved_at":{},"text":{}}}"#,
        json_string(&item.id),
        json_string(&item.source),
        json_string(&item.session),
        item.sequence,
        item.saved_at,
        json_string(&item.text)
    )
}

fn clean_text(
    raw: &str,
    max_bytes: usize,
    allow_newlines: bool,
) -> Result<String, (u16, &'static str)> {
    if raw.len() > max_bytes || raw.contains('\0') {
        return Err((400, "Preference value invalid or too large"));
    }
    if raw
        .chars()
        .any(|c| c.is_control() && (!allow_newlines || !matches!(c, '\n' | '\t')))
    {
        return Err((400, "Preference value contains control characters"));
    }
    Ok(raw.to_owned())
}

fn valid_color(raw: &str) -> bool {
    raw.is_empty()
        || (raw.len() == 7
            && raw.starts_with('#')
            && raw[1..].bytes().all(|b| b.is_ascii_hexdigit()))
}

pub(crate) fn update_prefs(
    project_dir: &Path,
    session_key: Option<&str>,
    body: &str,
) -> Result<String, (u16, &'static str)> {
    let doc = parse_json(body.as_bytes()).map_err(|_| (400, "Invalid preferences JSON"))?;
    let mut data = load_project_data(project_dir);
    if let Some(key) = session_key {
        let entry = data.sessions.entry(key.to_owned()).or_default();
        if let Some(val) = doc.get("name") {
            entry.name = match val {
                JVal::Null => None,
                JVal::Str(s) => {
                    let s = clean_text(s.trim(), 120, false)?;
                    (!s.is_empty()).then_some(s)
                }
                _ => return Err((400, "Invalid session name")),
            };
        }
        if let Some(pin) = jval_bool(doc.get("pin")) {
            entry.pin = pin;
        }
        if let Some(archived) = jval_bool(doc.get("archived")) {
            entry.archived = archived;
        }
    } else {
        if let Some(val) = doc.get("name") {
            data.prefs.name = match val {
                JVal::Null => None,
                JVal::Str(s) => {
                    let s = clean_text(s.trim(), 120, false)?;
                    (!s.is_empty()).then_some(s)
                }
                _ => return Err((400, "Invalid project name")),
            };
        }
        if let Some(val) = doc.get("icon") {
            data.prefs.icon = match val {
                JVal::Null => None,
                JVal::Str(s) => {
                    let s = clean_text(s.trim(), 16, false)?;
                    (!s.is_empty()).then_some(s)
                }
                _ => return Err((400, "Invalid project icon")),
            };
        }
        if let Some(val) = doc.get("color") {
            data.prefs.color = match val {
                JVal::Null => None,
                JVal::Str(s) if valid_color(s.trim()) => {
                    let s = s.trim();
                    (!s.is_empty()).then_some(s.to_owned())
                }
                _ => return Err((400, "Color must be #rrggbb")),
            };
        }
        if let Some(pin) = jval_bool(doc.get("pin")) {
            data.prefs.pin = pin;
        }
        if let Some(hidden) = jval_bool(doc.get("hidden")) {
            data.prefs.hidden = hidden;
        }
        if let Some(visited) = doc.get("visited").and_then(JVal::as_u64) {
            data.prefs.visited = visited;
        }
        if let Some(val) = doc.get("last") {
            data.prefs.last = match val {
                JVal::Null => None,
                JVal::Str(s) => {
                    let s = clean_text(s.trim(), 120, false)?;
                    (!s.is_empty()).then_some(s)
                }
                _ => return Err((400, "Invalid last session")),
            };
        }
        if let Some(val) = doc.get("default_model") {
            data.prefs.default_model = match val {
                JVal::Null => None,
                JVal::Str(s) => {
                    let s = clean_text(s.trim(), 160, false)?;
                    (!s.is_empty()).then_some(s)
                }
                _ => return Err((400, "Invalid default model")),
            };
        }
        if let Some(val) = doc.get("note") {
            data.prefs.note = match val {
                JVal::Null => None,
                JVal::Str(s) => {
                    let s = clean_text(s.trim(), 1024, true)?;
                    (!s.is_empty()).then_some(s)
                }
                _ => return Err((400, "Invalid project note")),
            };
        }
    }
    save_project_data(project_dir, &data)?;
    Ok(r#"{"saved":true}"#.to_string())
}

pub(crate) fn project_trust(dir: &Path) -> &'static str {
    let Ok(key) = config::trust::canonical_key(dir) else {
        return "undecided";
    };
    let Ok(path) = config::trust::default_path() else {
        return "undecided";
    };
    let Ok(store) = config::trust::TrustStore::load(&path) else {
        return "undecided";
    };
    match store.decide(&key) {
        Some(config::trust::Trust::Always) => "always",
        Some(config::trust::Trust::Never) => "never",
        None => "undecided",
    }
}

fn is_secret_filename(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower == ".env"
        || lower.starts_with(".env.")
        || lower.ends_with(".pem")
        || lower.ends_with(".key")
        || lower.ends_with(".p12")
        || lower.ends_with(".pfx")
        || lower == "id_rsa"
        || lower == "id_ed25519"
        || lower.starts_with("credentials")
}

pub(crate) fn read_project_file(
    project_dir: &Path,
    name: &str,
) -> Result<String, (u16, &'static str)> {
    if name.is_empty()
        || name.len() > 160
        || name.starts_with('.')
        || name.contains(['/', '\\', '\0'])
        || name == ".."
        || is_secret_filename(name)
    {
        return Err((400, "Unsupported project file name"));
    }
    let path = project_dir.join(name);
    let meta = std::fs::symlink_metadata(&path).map_err(|_| (404, "File not found"))?;
    if !meta.file_type().is_file() {
        return Err((400, "Only regular project files can be opened"));
    }
    let (bytes, truncated) =
        read_bounded_file(&path, MAX_FILE_PREVIEW_BYTES).map_err(|_| (500, "Cannot read file"))?;
    if bytes.contains(&0) {
        return Err((400, "Binary files cannot be opened as text"));
    }
    let text = String::from_utf8(bytes).map_err(|_| (400, "Non-UTF-8 files cannot be opened"))?;
    Ok(format!(
        r#"{{"name":{},"text":{},"truncated":{truncated}}}"#,
        json_string(name),
        json_string(&text)
    ))
}

fn read_instruction_entry(dir: &Path, name: &str) -> Option<String> {
    let path = dir.join(name);
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    let (bytes, truncated) = read_bounded_file(&path, MAX_INSTRUCTION_BYTES).ok()?;
    if bytes.contains(&0) {
        return None;
    }
    let text = String::from_utf8(bytes).ok()?;
    Some(format!(
        r#"{{"name":{},"provenance":{},"text":{},"truncated":{truncated}}}"#,
        json_string(name),
        json_string(&path.to_string_lossy()),
        json_string(&text)
    ))
}

fn memory_dir(project_dir: &Path) -> Result<PathBuf, (u16, &'static str)> {
    if let Some(custom) = std::env::var_os("WISP_CHAT_MEMORY_DIR").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(custom));
    }
    let canonical =
        std::fs::canonicalize(project_dir).unwrap_or_else(|_| project_dir.to_path_buf());
    let key = fnv1a_hex(canonical.to_string_lossy().as_bytes());
    Ok(state_dir()?.join("memory").join(key))
}

pub(crate) fn project_files_json(dir: &Path) -> String {
    let mut names = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| !name.starts_with('.'))
        .collect::<Vec<_>>();
    names.sort_by_key(|name| {
        (
            !matches!(name.as_str(), "AGENTS.md" | "CLAUDE.md"),
            name.clone(),
        )
    });
    names
        .iter()
        .take(60)
        .map(|name| json_string(name))
        .collect::<Vec<_>>()
        .join(",")
}

pub(crate) fn project_sources_json(project_dir: &Path, direct: bool) -> String {
    let trust = project_trust(project_dir);
    let mut instructions = Vec::new();
    if let Some(entry) = read_instruction_entry(project_dir, "AGENTS.md") {
        instructions.push(entry);
    }
    if trust != "never" {
        if let Some(entry) = read_instruction_entry(project_dir, "CLAUDE.md") {
            instructions.push(entry);
        }
    }
    let mut memory_facts = Vec::new();
    if trust != "never" {
        if let Ok(dir) = memory_dir(project_dir) {
            if let Ok(store) = MemoryStore::open(&dir) {
                memory_facts.extend(store.facts());
            }
        }
        if !direct {
            let legacy_dir = project_dir.join(".wisp-chat").join("memory");
            if legacy_dir.join("facts.log").is_file() {
                if let Ok(store) = MemoryStore::open(&legacy_dir) {
                    memory_facts.extend(store.facts());
                }
            }
        }
    }
    let memory = memory_facts
        .into_iter()
        .take(100)
        .map(|fact| {
            format!(
                r#"{{"seq":{},"text":{}}}"#,
                fact.seq,
                json_string(&fact.text)
            )
        })
        .collect::<Vec<_>>();
    let data = load_project_data(project_dir);
    let saved = data
        .sources
        .iter()
        .map(source_json)
        .collect::<Vec<_>>()
        .join(",");
    format!(
        r#"{{"trust":{},"instructions":[{}],"memory":[{}],"saved":[{saved}],"files":[{}]}}"#,
        json_string(trust),
        instructions.join(","),
        memory.join(","),
        project_files_json(project_dir)
    )
}

fn now_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub(crate) fn mutate_sources(
    project_dir: &Path,
    direct: bool,
    body: &str,
) -> Result<String, (u16, &'static str)> {
    let doc = parse_json(body.as_bytes()).map_err(|_| (400, "Invalid sources JSON"))?;
    let op = doc
        .get("op")
        .and_then(JVal::as_str)
        .ok_or((400, "Missing op"))?;
    match op {
        "save" => {
            let source = doc
                .get("source")
                .and_then(JVal::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.len() <= 160)
                .ok_or((400, "Source provenance is required"))?;
            let text = doc
                .get("text")
                .and_then(JVal::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or((400, "Source text is required"))?;
            let (bounded, _) = truncate_utf8(text, MAX_SOURCE_TEXT_BYTES);
            let session = doc
                .get("session")
                .and_then(JVal::as_str)
                .unwrap_or_default()
                .chars()
                .take(80)
                .collect::<String>();
            let sequence = doc.get("sequence").and_then(JVal::as_u64).unwrap_or(0);
            let saved_at = now_unix_secs();
            let id = format!(
                "src-{}-{}",
                fnv1a_hex(format!("{source}:{sequence}:{bounded}").as_bytes()),
                saved_at
            );
            let mut data = load_project_data(project_dir);
            data.sources
                .retain(|item| item.text != bounded || item.source != source);
            data.sources.insert(
                0,
                StoredSource {
                    id: id.clone(),
                    source: source.to_owned(),
                    session,
                    sequence,
                    saved_at,
                    text: bounded.to_owned(),
                },
            );
            data.sources.truncate(MAX_SOURCES);
            save_project_data(project_dir, &data)?;
            Ok(format!(r#"{{"saved":true,"id":{}}}"#, json_string(&id)))
        }
        "remove" => {
            let id = doc
                .get("id")
                .and_then(JVal::as_str)
                .ok_or((400, "Missing source id"))?;
            let mut data = load_project_data(project_dir);
            let before = data.sources.len();
            data.sources.retain(|item| item.id != id);
            if data.sources.len() == before {
                return Err((404, "Source not found"));
            }
            save_project_data(project_dir, &data)?;
            Ok(r#"{"removed":true}"#.to_string())
        }
        "remember" => {
            if project_trust(project_dir) == "never" {
                return Err((403, "Project trust is set to never"));
            }
            let _ = direct;
            let text = doc
                .get("text")
                .and_then(JVal::as_str)
                .ok_or((400, "Fact text is required"))?;
            let dir = memory_dir(project_dir)?;
            let mut store =
                MemoryStore::open(&dir).map_err(|_| (500, "Cannot open project memory"))?;
            let seq = store
                .remember(text)
                .map_err(|_| (400, "Could not save project fact"))?;
            Ok(format!(r#"{{"saved":true,"seq":{seq}}}"#))
        }
        _ => Err((400, "Unknown source operation")),
    }
}

fn truncate_utf8(text: &str, max_bytes: usize) -> (&str, bool) {
    if text.len() <= max_bytes {
        return (text, false);
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    (&text[..end], true)
}

#[derive(Debug, Clone)]
pub(crate) struct SearchProject {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) dir: PathBuf,
    pub(crate) sessions: Vec<(String, SessionId)>,
}

pub(crate) fn search_workspace(
    projects: &[SearchProject],
    query: &str,
) -> Result<String, (u16, &'static str)> {
    let q = query.trim();
    if q.is_empty() || q.len() > 200 {
        return Err((400, "Search query must be 1 to 200 bytes"));
    }
    let needle = q.to_ascii_lowercase();
    let mut hits = Vec::new();
    let mut truncated = false;
    let mut scanned_sessions = 0usize;
    let hello = FrontendHello {
        name: "eve-web-search".into(),
        kind: FrontendKind::Rpc,
        contract_version: frontend::CONTRACT_VERSION,
        want: vec![Capability::History],
    };
    'outer: for project in projects.iter().take(MAX_SEARCH_PROJECTS) {
        let project_id = &project.id;
        let project_name = &project.name;
        let dir = &project.dir;
        for (key, id) in &project.sessions {
            if scanned_sessions >= MAX_SEARCH_SESSIONS {
                truncated = true;
                break 'outer;
            }
            scanned_sessions += 1;
            let session_dir = dir.join(key);
            let cached_name = corelib::session_state::load(&session_dir)
                .ok()
                .flatten()
                .and_then(|s| s.name);
            let title = cached_name.unwrap_or_else(|| {
                if key == "." {
                    id.as_str().to_owned()
                } else {
                    key.trim_start_matches(".wisp-").to_owned()
                }
            });
            let Ok((reader, _)) =
                Session::handshake(&session_dir.join("segments"), id.clone(), &hello)
            else {
                continue;
            };
            let Ok(replay) = reader.replay(None) else {
                continue;
            };
            if replay.truncated {
                truncated = true;
            }
            for event in replay.events.iter().take(MAX_SEARCH_EVENTS_PER_SESSION) {
                let Some((role, text)) = searchable_event_text(event) else {
                    continue;
                };
                let lower = text.to_ascii_lowercase();
                let Some(pos) = lower.find(&needle) else {
                    continue;
                };
                let snippet = make_snippet(&text, pos, needle.len());
                hits.push(format!(
                    r#"{{"project":{},"project_name":{},"key":{},"session":{},"title":{},"sequence":{},"role":{},"snippet":{}}}"#,
                    json_string(project_id),
                    json_string(project_name),
                    json_string(key),
                    json_string(id.as_str()),
                    json_string(&title),
                    event.sequence,
                    json_string(role),
                    json_string(&snippet),
                ));
                if hits.len() >= MAX_SEARCH_HITS {
                    truncated = true;
                    break 'outer;
                }
            }
        }
    }
    Ok(format!(
        r#"{{"query":{},"hits":[{}],"truncated":{truncated}}}"#,
        json_string(q),
        hits.join(",")
    ))
}

fn searchable_event_text(event: &frontend::FrontendEvent) -> Option<(&'static str, String)> {
    let raw = std::str::from_utf8(&event.payload).ok()?;
    if event.kind == "message" {
        let role = if event.call.is_some() {
            "tool"
        } else {
            "assistant"
        };
        return Some((role, raw.to_owned()));
    }
    if event.kind == "custom" {
        if let Some(body) = raw
            .strip_prefix(looplib::USER_NOTE_SCHEMA)
            .and_then(|s| s.strip_prefix('\n'))
        {
            return Some(("user", body.to_owned()));
        }
        if let Some(body) = raw
            .strip_prefix(looplib::STEER_NOTE_SCHEMA)
            .and_then(|s| s.strip_prefix('\n'))
        {
            let text = body.split_once('\n').map_or(body, |(_, msg)| msg);
            return Some(("user", text.to_owned()));
        }
    }
    None
}

fn make_snippet(text: &str, match_byte: usize, match_len: usize) -> String {
    let mut start = match_byte.saturating_sub(48);
    while start > 0 && !text.is_char_boundary(start) {
        start -= 1;
    }
    let mut end = (match_byte + match_len + 72).min(text.len());
    while end < text.len() && !text.is_char_boundary(end) {
        end += 1;
    }
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.push_str(text[start..end].replace('\n', " ").trim());
    if end < text.len() {
        out.push('…');
    }
    out
}

/// Extends a selected transcript sequence through the trailing turn marker
/// and settled phase event for that same turn, stopping before any next turn.
pub(crate) fn settle_turn_boundary(
    segments: &Path,
    session: &SessionId,
    upto: Sequence,
) -> Result<Sequence, (u16, &'static str)> {
    let mut bound = upto;
    let mut saw_target = false;
    corelib::segments::replay_session_dir(segments, session, |item| {
        let corelib::journal::ReplayItem::Record(record) = item else {
            return true;
        };
        let event = record.event();
        if event.sequence < upto {
            return true;
        }
        if event.sequence == upto {
            saw_target = true;
            bound = event.sequence;
            return true;
        }
        match event.kind {
            EventKind::Usage => {
                bound = event.sequence;
                true
            }
            EventKind::Custom => {
                let text = String::from_utf8_lossy(&event.payload);
                if text.starts_with(looplib::TURN_MARKER_SCHEMA) {
                    bound = event.sequence;
                    return true;
                }
                if text.starts_with("eve/session-phase-v0\n") {
                    bound = event.sequence;
                    if text.contains("\"DONE\"") || text.contains("\"FAILED\"") {
                        return false;
                    }
                    return true;
                }
                false
            }
            _ => false,
        }
    })
    .map_err(|_| (500, "Cannot inspect source journal"))?;
    if !saw_target {
        return Err((404, "Selected sequence not found in source session"));
    }
    Ok(bound)
}

#[derive(Debug, Clone)]
pub(crate) struct ContribFixtureEntry {
    pub(crate) owner: String,
    pub(crate) name: String,
    pub(crate) kind: String,
    pub(crate) title: String,
    pub(crate) body: String,
}

/// Projects `frontend::contrib::UiRegistry` rows and explicit unknown/command
/// contributions into deterministic, text-only browser descriptors.
pub(crate) fn project_contrib_rows(
    entries: &[ContribFixtureEntry],
    granted_capabilities: &[&str],
) -> Vec<WebContribItem> {
    let owners: BTreeSet<corelib::ids::PluginId> = entries
        .iter()
        .filter_map(|e| corelib::ids::PluginId::new(&e.owner).ok())
        .collect();
    let mut registry = UiRegistry::new(move |id| owners.contains(id));
    let mut rejected = Vec::new();
    for entry in entries {
        let Ok(owner) = corelib::ids::PluginId::new(&entry.owner) else {
            rejected.push(WebContribItem {
                id: format!("{}/{}", entry.owner, entry.name),
                owner: entry.owner.clone(),
                name: entry.name.clone(),
                kind: entry.kind.clone(),
                capability: "unknown".to_string(),
                available: false,
                reason: "Invalid plugin identifier".to_string(),
                title: entry.title.clone(),
                body: String::new(),
            });
            continue;
        };
        match UiKind::parse(&entry.kind) {
            Ok(kind) => {
                let spec = UiSpec {
                    title: entry.title.clone(),
                    body: entry.body.as_bytes().to_vec(),
                };
                if let Err(err) = registry.register(owner, &entry.name, kind, spec) {
                    rejected.push(WebContribItem {
                        id: format!("{}/{}", entry.owner, entry.name),
                        owner: entry.owner.clone(),
                        name: entry.name.clone(),
                        kind: entry.kind.clone(),
                        capability: format!("ui.{}", entry.kind),
                        available: false,
                        reason: err.to_string(),
                        title: entry.title.clone(),
                        body: String::new(),
                    });
                }
            }
            Err(_) => {
                rejected.push(WebContribItem {
                    id: format!("{}/{}", entry.owner, entry.name),
                    owner: entry.owner.clone(),
                    name: entry.name.clone(),
                    kind: entry.kind.clone(),
                    capability: format!("ui.{}", entry.kind),
                    available: false,
                    reason: format!("Unknown contribution kind {:?}", entry.kind),
                    title: entry.title.clone(),
                    body: String::new(),
                });
            }
        }
    }
    let mut items = Vec::new();
    if let ModeView::Rows(rows) = registry.render(FrontendKind::Rpc) {
        for row in rows {
            let capability = format!("ui.{}", row.kind);
            let available = granted_capabilities.contains(&capability.as_str());
            let reason = if available {
                String::new()
            } else {
                format!("Capability {capability} is not granted")
            };
            let body = if available {
                String::from_utf8_lossy(&row.body).into_owned()
            } else {
                String::new()
            };
            items.push(WebContribItem {
                id: format!("{}/{}", row.owner.as_str(), row.name),
                owner: row.owner.as_str().to_owned(),
                name: row.name,
                kind: row.kind.to_owned(),
                capability,
                available,
                reason,
                title: row.title,
                body,
            });
        }
    }
    items.extend(rejected);
    items
}

fn load_contrib_fixture() -> Vec<ContribFixtureEntry> {
    let Some(path) = std::env::var_os("WISP_WEB_CONTRIB_FIXTURE").filter(|v| !v.is_empty()) else {
        return Vec::new();
    };
    let Ok((bytes, truncated)) = read_bounded_file(Path::new(&path), MAX_CONTRIB_FIXTURE_BYTES)
    else {
        return Vec::new();
    };
    if truncated {
        return Vec::new();
    }
    let Ok(JVal::Arr(arr)) = parse_json(&bytes) else {
        return Vec::new();
    };
    arr.into_iter()
        .filter_map(|item| {
            Some(ContribFixtureEntry {
                owner: item.get("owner")?.as_str()?.to_owned(),
                name: item.get("name")?.as_str()?.to_owned(),
                kind: item.get("kind")?.as_str()?.to_owned(),
                title: item.get("title")?.as_str()?.to_owned(),
                body: item
                    .get("body")
                    .and_then(JVal::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            })
        })
        .collect()
}

pub(crate) fn extensions_json(project_dir: &Path) -> String {
    let trust = project_trust(project_dir);
    let granted = ["ui.panel", "ui.status-item"];
    let fixture_entries = load_contrib_fixture();
    let mut items = project_contrib_rows(&fixture_entries, &granted);

    let commands_dir = std::env::var_os("WISP_CHAT_COMMANDS_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| project_dir.join(".wisp-chat").join("commands"));
    let index = ContribIndex::from_directory(&commands_dir);
    for entry in index.help_entries() {
        let (owner, name) = entry
            .name
            .split_once('/')
            .unwrap_or(("commands", entry.name.as_str()));
        let available = trust != "never";
        items.push(WebContribItem {
            id: entry.name.clone(),
            owner: owner.to_owned(),
            name: name.to_owned(),
            kind: "command".to_owned(),
            capability: "commands.contrib".to_owned(),
            available,
            reason: if available {
                String::new()
            } else {
                "Project trust is set to never".to_owned()
            },
            title: format!("/{}", entry.name),
            body: if available {
                entry.summary
            } else {
                String::new()
            },
        });
    }

    let rendered = items
        .iter()
        .map(|item| {
            format!(
                r#"{{"id":{},"owner":{},"name":{},"kind":{},"capability":{},"available":{},"reason":{},"title":{},"body":{}}}"#,
                json_string(&item.id),
                json_string(&item.owner),
                json_string(&item.name),
                json_string(&item.kind),
                json_string(&item.capability),
                item.available,
                json_string(&item.reason),
                json_string(&item.title),
                json_string(&item.body),
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    format!(
        r#"{{"schema":"eve/web-extensions-v0","version":{UI_SCHEMA_VERSION},"trust":{},"items":[{rendered}]}}"#,
        json_string(trust)
    )
}

const OPENAI_PRESETS: &[(&str, &str)] = &[
    ("gpt-5.4", "GPT-5.4"),
    ("gpt-5", "GPT-5"),
    ("gpt-4.1", "GPT-4.1"),
    ("gpt-4o", "GPT-4o"),
    ("gpt-4o-mini", "GPT-4o mini"),
    ("o3", "o3"),
    ("o4-mini", "o4-mini"),
];

const GEMINI_PRESETS: &[(&str, &str)] = &[
    ("gemini-2.5-pro", "Gemini 2.5 Pro"),
    ("gemini-2.5-flash", "Gemini 2.5 Flash"),
    ("gemini-2.0-flash", "Gemini 2.0 Flash"),
];

const ANTHROPIC_PRESETS: &[(&str, &str)] = &[
    ("claude-sonnet-4-6", "Claude Sonnet 4.6"),
    ("claude-opus-4-6", "Claude Opus 4.6"),
    ("claude-haiku-4-5", "Claude Haiku 4.5"),
    ("claude-sonnet-4-5", "Claude Sonnet 4.5"),
    ("claude-opus-4-5", "Claude Opus 4.5"),
];

const SUBQ_PRESETS: &[(&str, &str)] = &[
    ("subq-savant-latest", "SubQ Savant Latest"),
    ("subq-savant-1.4", "SubQ Savant 1.4"),
    ("subq-snap-latest", "SubQ Snap Latest"),
    ("subq-snap-1.1", "SubQ Snap 1.1"),
];

const PRIMARY_PROVIDERS: &[&str] = &["openai", "gemini", "anthropic", "subq"];
const MAX_WEB_MODELS_PER_PROVIDER: usize = 120;
const SECONDARY_PROVIDERS: &[&str] = &[
    "deepseek", "xai", "ollama", "lmstudio", "llamacpp", "loopback",
];

pub(crate) fn validate_model_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 160
        || trimmed.starts_with('-')
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    Some(trimmed.to_owned())
}

pub(crate) fn parse_project_default_model(raw: &str) -> Option<(String, String)> {
    let trimmed = raw.trim();
    let (raw_provider, raw_model) = trimmed.split_once('/')?;
    let provider = config::credentials::normalize_provider(raw_provider.trim())?;
    let model = validate_model_id(raw_model)?;
    Some((provider, model))
}

#[derive(Debug, Clone)]
struct OfflineProviderAuth {
    configured: bool,
    auth_source: &'static str,
    status_note: String,
}

fn load_credentials_offline() -> (config::credentials::CredentialEntries, Option<String>) {
    match config::credentials::default_path().and_then(|path| config::credentials::load_file(&path))
    {
        Ok(entries) => (entries, None),
        Err(error) => (
            config::credentials::CredentialEntries::default(),
            Some(error.to_string()),
        ),
    }
}

fn inspect_provider_auth_offline(
    id: &str,
    entries: &config::credentials::CredentialEntries,
    store_err: Option<&str>,
) -> OfflineProviderAuth {
    use config::credentials::{keyless_base_url, oauth_grant, AuthSource, CredentialsError};

    match crate::external_auth::resolve(entries, id) {
        Ok(creds) => {
            if creds.base_url.trim().is_empty() && provider::default_base_url(id).is_none() {
                return OfflineProviderAuth {
                    configured: false,
                    auth_source: "error",
                    status_note: "Credentials found but no base URL configured".to_string(),
                };
            }
            match creds.auth {
                AuthSource::ApiKey => OfflineProviderAuth {
                    configured: true,
                    auth_source: "api_key",
                    status_note: if creds.from_env {
                        "API key configured via environment".to_string()
                    } else {
                        "API key configured in credentials.env".to_string()
                    },
                },
                AuthSource::OAuth => OfflineProviderAuth {
                    configured: true,
                    auth_source: "oauth",
                    status_note: if creds.from_env {
                        "OAuth token configured via environment".to_string()
                    } else {
                        "OAuth grant active".to_string()
                    },
                },
                AuthSource::External => OfflineProviderAuth {
                    configured: true,
                    auth_source: "external",
                    status_note: if id == "subq" {
                        "Bridged read-only from ~/.config/subq/key (or SUBQ_API_KEY)".to_string()
                    } else {
                        "Bridged read-only from Pi / external harness auth".to_string()
                    },
                },
                AuthSource::Keyless => OfflineProviderAuth {
                    configured: true,
                    auth_source: "keyless",
                    status_note: "Keyless local endpoint configured".to_string(),
                },
            }
        }
        Err(CredentialsError::TokenExpired { .. }) => {
            let has_refresh = oauth_grant(entries, id).is_some();
            OfflineProviderAuth {
                configured: false,
                auth_source: "expired",
                status_note: if has_refresh {
                    "OAuth token expired (refresh grant stored; run a CLI command or re-login)"
                        .to_string()
                } else {
                    "OAuth token expired; re-login required".to_string()
                },
            }
        }
        Err(CredentialsError::UnknownProvider { .. }) => {
            if provider::key_optional(id) && keyless_base_url(entries, id).is_some() {
                return OfflineProviderAuth {
                    configured: true,
                    auth_source: "keyless",
                    status_note: "Keyless local endpoint configured".to_string(),
                };
            }
            if let Some(err) = store_err {
                return OfflineProviderAuth {
                    configured: false,
                    auth_source: "error",
                    status_note: err.to_string(),
                };
            }
            OfflineProviderAuth {
                configured: false,
                auth_source: "unconfigured",
                status_note: "Not configured".to_string(),
            }
        }
        Err(other) => OfflineProviderAuth {
            configured: false,
            auth_source: "error",
            status_note: other.to_string(),
        },
    }
}

fn provider_display_name(id: &str) -> String {
    match id {
        "openai" => "OpenAI (ChatGPT)".to_string(),
        "gemini" => "Google (Gemini)".to_string(),
        "google" => "Google (Gemini API)".to_string(),
        "subq" => "SubQ (Savant)".to_string(),
        "anthropic" => "Anthropic (Claude)".to_string(),
        "deepseek" => "DeepSeek".to_string(),
        "xai" => "xAI (Grok)".to_string(),
        "ollama" => "Ollama (Local)".to_string(),
        "lmstudio" => "LM Studio (Local)".to_string(),
        "llamacpp" => "llama.cpp (Local)".to_string(),
        "loopback" => "Loopback (Local)".to_string(),
        "groq" => "Groq".to_string(),
        "mistral" => "Mistral".to_string(),
        "openrouter" => "OpenRouter".to_string(),
        "opencode" => "OpenCode".to_string(),
        "opencode_go" => "OpenCode Go".to_string(),
        "vercel_ai_gateway" => "Vercel AI Gateway".to_string(),
        "kilocode" => "Kilo Code".to_string(),
        "cline" => "Cline".to_string(),
        "agnes" => "Agnes AI".to_string(),
        "agnes_cn" => "Agnes AI (CN)".to_string(),
        "qwen_token_plan" => "Qwen Token Plan".to_string(),
        "kimi_coding" => "Kimi Coding".to_string(),
        "baseten" => "Baseten".to_string(),
        "huggingface" => "Hugging Face".to_string(),
        "together" => "Together".to_string(),
        "fireworks" => "Fireworks".to_string(),
        "cerebras" => "Cerebras".to_string(),
        "moonshot" => "Moonshot (Kimi)".to_string(),
        "minimax" => "MiniMax".to_string(),
        "minimax_coding_plan" => "MiniMax Coding Plan".to_string(),
        "qwen" => "Qwen".to_string(),
        "zai" => "ZAI".to_string(),
        "nvidia" => "NVIDIA NIM".to_string(),
        other => other.to_string(),
    }
}

fn provider_family(id: &str) -> &'static str {
    match id {
        "openai" => "chatgpt",
        "gemini" | "google" => "gemini",
        "anthropic" => "claude",
        "subq" => "subq",
        _ => "other",
    }
}

fn provider_cli_name(id: &str) -> String {
    match id {
        "opencode_go" => "opencode-go".to_string(),
        "minimax_coding_plan" => "minimax-coding-plan".to_string(),
        "vercel_ai_gateway" => "vercel-ai-gateway".to_string(),
        "qwen_token_plan" => "qwen-token-plan".to_string(),
        "agnes_cn" => "agnes-cn".to_string(),
        "kimi_coding" => "kimi-coding".to_string(),
        other => other.to_string(),
    }
}

fn provider_setup_hint(id: &str, configured: bool) -> String {
    let cli = provider_cli_name(id);
    if configured {
        return format!("wisp models {cli}");
    }
    match id {
        "openai" => "wisp login openai".to_string(),
        "gemini" | "google" => {
            format!("wisp login {id} (or wisp login --oauth {id} --client-id <id>)")
        }
        "subq" => "Set ~/.config/subq/key, SUBQ_API_KEY, or run wisp login subq".to_string(),
        "loopback" => "wisp login loopback <base-url>".to_string(),
        _ => format!("wisp login {cli}"),
    }
}

fn provider_short_login_hint(id: &str) -> String {
    let cli = provider_cli_name(id);
    match id {
        "loopback" => "wisp login loopback <base-url>".to_string(),
        _ => format!("wisp login {cli}"),
    }
}

struct ModelEntryView {
    id: String,
    label: String,
    preset: bool,
    cached: bool,
    image_input: bool,
    thinking: bool,
    context_tokens: Option<u64>,
    destructive: bool,
}

struct ProviderEntryView {
    id: String,
    display_name: String,
    family: &'static str,
    configured: bool,
    auth_source: &'static str,
    status_note: String,
    setup_hint: String,
    file_stored: bool,
    external_available: bool,
    keyless_supported: bool,
    default_base_url: Option<&'static str>,
    catalog_ids: Vec<String>,
    models: Vec<ModelEntryView>,
}

fn build_provider_entries(
    entries: &config::credentials::CredentialEntries,
    store_err: Option<&str>,
) -> Vec<ProviderEntryView> {
    use config::credentials::{
        env_providers, keyless_providers, list_providers, normalize_provider,
    };

    let mut ordered_ids: Vec<String> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut push_id = |raw: &str| {
        if let Some(norm) = normalize_provider(raw) {
            if seen.insert(norm.clone()) {
                ordered_ids.push(norm);
            }
        }
    };

    for id in PRIMARY_PROVIDERS {
        push_id(id);
    }

    let google_auth = inspect_provider_auth_offline("google", entries, store_err);
    let google_catalog = crate::session::read_catalog("google");
    if google_auth.configured || google_auth.auth_source == "expired" || !google_catalog.is_empty()
    {
        push_id("google");
    }

    for id in SECONDARY_PROVIDERS {
        push_id(id);
    }

    for id in list_providers(entries) {
        push_id(&id);
    }
    for id in env_providers() {
        push_id(&id);
    }
    for id in crate::external_auth::providers() {
        push_id(&id);
    }
    for id in keyless_providers(entries)
        .into_iter()
        .filter(|name| provider::key_optional(name))
    {
        push_id(&id);
    }

    let mut views: Vec<ProviderEntryView> = ordered_ids
        .into_iter()
        .map(|id| {
            let auth = inspect_provider_auth_offline(&id, entries, store_err);
            let mut catalog_ids = crate::session::read_catalog(&id);
            let catalog_set: BTreeSet<String> = catalog_ids.iter().cloned().collect();
            let pi_models = crate::external_auth::pi_catalog_models(&id);
            let destructive_set = crate::session::read_catalog_destructive(&id);
            let shape = provider::shape_for_provider(&id);

            let presets: &[(&str, &str)] = match id.as_str() {
                "openai" => OPENAI_PRESETS,
                "gemini" | "google" => GEMINI_PRESETS,
                "anthropic" => ANTHROPIC_PRESETS,
                "subq" => SUBQ_PRESETS,
                _ => &[],
            };

            let mut models = Vec::new();
            let mut model_seen: BTreeSet<String> = BTreeSet::new();

            for (preset_id, preset_label) in presets {
                if model_seen.insert((*preset_id).to_string()) {
                    models.push(ModelEntryView {
                        id: (*preset_id).to_string(),
                        label: (*preset_label).to_string(),
                        preset: true,
                        cached: catalog_set.contains(*preset_id),
                        image_input: provider::image_supported(shape, preset_id),
                        thinking: provider::thinking_supported(shape, preset_id),
                        context_tokens: crate::session::model_context_window(&id, preset_id),
                        destructive: destructive_set.contains(*preset_id),
                    });
                }
            }

            // Surface Pi `models.json`/`models-store.json` models right after presets so
            // bridged Pi providers work immediately without manual `wisp models <p>`.
            for pm in &pi_models {
                if models.len() >= MAX_WEB_MODELS_PER_PROVIDER {
                    break;
                }
                if model_seen.insert(pm.id.clone()) {
                    models.push(ModelEntryView {
                        id: pm.id.clone(),
                        label: pm.label.clone(),
                        preset: false,
                        cached: catalog_set.contains(&pm.id),
                        image_input: pm.image_input || provider::image_supported(shape, &pm.id),
                        thinking: pm.reasoning || provider::thinking_supported(shape, &pm.id),
                        context_tokens: pm
                            .context_tokens
                            .or_else(|| crate::session::model_context_window(&id, &pm.id)),
                        destructive: destructive_set.contains(&pm.id),
                    });
                }
                if !catalog_set.contains(&pm.id) {
                    catalog_ids.push(pm.id.clone());
                }
            }

            for cat_id in &catalog_ids {
                if models.len() >= MAX_WEB_MODELS_PER_PROVIDER {
                    break;
                }
                if model_seen.insert(cat_id.clone()) {
                    models.push(ModelEntryView {
                        id: cat_id.clone(),
                        label: cat_id.clone(),
                        preset: false,
                        cached: true,
                        image_input: provider::image_supported(shape, cat_id),
                        thinking: provider::thinking_supported(shape, cat_id),
                        context_tokens: crate::session::model_context_window(&id, cat_id),
                        destructive: destructive_set.contains(cat_id),
                    });
                }
            }

            let file_stored = matches!(
                config::credentials::resolve(entries, &id),
                Ok(ref creds) if !creds.from_env && !matches!(creds.auth, config::credentials::AuthSource::External)
            ) || (provider::key_optional(&id)
                && config::credentials::keyless_base_url(entries, &id).is_some());
            let external_available = crate::external_auth::external_credentials(&id).is_some();

            ProviderEntryView {
                display_name: provider_display_name(&id),
                family: provider_family(&id),
                setup_hint: provider_setup_hint(&id, auth.configured),
                configured: auth.configured,
                auth_source: auth.auth_source,
                status_note: auth.status_note,
                file_stored,
                external_available,
                keyless_supported: provider::key_optional(&id),
                default_base_url: provider::default_base_url(&id),
                catalog_ids,
                models,
                id,
            }
        })
        .collect();

    // Configured providers first (ChatGPT -> Gemini -> Claude -> SubQ -> Pi/other),
    // followed by unconfigured providers in the same priority order.
    views.sort_by_key(|p| {
        let tier = match p.id.as_str() {
            "openai" => 0usize,
            "gemini" | "google" => 1,
            "anthropic" => 2,
            "subq" => 3,
            _ => 4,
        };
        (!p.configured, tier, p.display_name.clone())
    });
    views
}

struct ActiveModelView {
    source: &'static str,
    provider: Option<String>,
    model: Option<String>,
    configured: bool,
    note: String,
}

fn resolve_active_model(
    demo: bool,
    project_dir: Option<&Path>,
    session_dir: Option<&Path>,
    providers: &[ProviderEntryView],
    entries: &config::credentials::CredentialEntries,
    store_err: Option<&str>,
) -> ActiveModelView {
    if demo {
        return ActiveModelView {
            source: "demo",
            provider: None,
            model: None,
            configured: true,
            note: "Demo echo mode (--demo)".to_string(),
        };
    }

    let is_provider_configured = |provider: &str| -> bool {
        let norm = config::credentials::normalize_provider(provider)
            .unwrap_or_else(|| provider.to_string());
        if let Some(found) = providers.iter().find(|p| p.id == norm) {
            found.configured
        } else {
            inspect_provider_auth_offline(&norm, entries, store_err).configured
        }
    };

    if let Some(sdir) = session_dir {
        if let Ok(Some(state)) = corelib::session_state::load(sdir) {
            if let (Some(p), Some(m)) = (state.provider, state.model) {
                if !p.trim().is_empty() && !m.trim().is_empty() {
                    let norm =
                        config::credentials::normalize_provider(&p).unwrap_or_else(|| p.clone());
                    let configured = is_provider_configured(&norm);
                    let note = if configured {
                        "Selected for this session".to_string()
                    } else {
                        format!(
                            "Selected for this session ({} not configured; run `{}`)",
                            norm,
                            provider_short_login_hint(&norm)
                        )
                    };
                    return ActiveModelView {
                        source: "session",
                        provider: Some(norm),
                        model: Some(m),
                        configured,
                        note,
                    };
                }
            }
        }

        if let Some((p, m)) = crate::session::recall_model(sdir) {
            let norm = config::credentials::normalize_provider(&p).unwrap_or_else(|| p.clone());
            let configured = is_provider_configured(&norm);
            let note = if configured {
                "Remembered for this session".to_string()
            } else {
                format!(
                    "Remembered for this session ({} not configured; run `{}`)",
                    norm,
                    provider_short_login_hint(&norm)
                )
            };
            return ActiveModelView {
                source: "remembered",
                provider: Some(norm),
                model: Some(m),
                configured,
                note,
            };
        }
    }

    if let Some(pdir) = project_dir {
        let data = load_project_data(pdir);
        if let Some(raw_default) = data.prefs.default_model.as_deref() {
            if let Some((p, m)) = parse_project_default_model(raw_default) {
                let configured = is_provider_configured(&p);
                let note = if configured {
                    "Project default model".to_string()
                } else {
                    format!(
                        "Project default model ({} not configured; run `{}`)",
                        p,
                        provider_short_login_hint(&p)
                    )
                };
                return ActiveModelView {
                    source: "project_default",
                    provider: Some(p),
                    model: Some(m),
                    configured,
                    note,
                };
            }
        }
    }

    let configured_providers: Vec<&ProviderEntryView> =
        providers.iter().filter(|p| p.configured).collect();
    if configured_providers.len() == 1 {
        let only = configured_providers[0];
        if let Some(first_model) = only
            .catalog_ids
            .first()
            .or_else(|| only.models.first().map(|m| &m.id))
        {
            return ActiveModelView {
                source: "auto",
                provider: Some(only.id.clone()),
                model: Some(first_model.clone()),
                configured: true,
                note: format!("Auto-selected single configured provider ({})", only.id),
            };
        }
        return ActiveModelView {
            source: "none",
            provider: None,
            model: None,
            configured: false,
            note: format!(
                "Provider {} configured without cached catalog; select a model or run `wisp models {}`",
                only.id,
                provider_cli_name(&only.id)
            ),
        };
    }

    if configured_providers.is_empty() {
        ActiveModelView {
            source: "none",
            provider: None,
            model: None,
            configured: false,
            note: "No live provider configured; run `wisp login <provider>`".to_string(),
        }
    } else {
        ActiveModelView {
            source: "none",
            provider: None,
            model: None,
            configured: false,
            note: "Multiple providers configured; select a model".to_string(),
        }
    }
}

pub(crate) fn models_json(
    demo: bool,
    project_dir: Option<&Path>,
    session_dir: Option<&Path>,
) -> String {
    let (entries, store_err) = load_credentials_offline();
    let providers = build_provider_entries(&entries, store_err.as_deref());
    let active = resolve_active_model(
        demo,
        project_dir,
        session_dir,
        &providers,
        &entries,
        store_err.as_deref(),
    );

    let providers_rendered = providers
        .iter()
        .map(|p| {
            let models_rendered = p
                .models
                .iter()
                .map(|m| {
                    let ctx = m
                        .context_tokens
                        .map(|n| n.to_string())
                        .unwrap_or_else(|| "null".to_string());
                    format!(
                        r#"{{"id":{},"label":{},"preset":{},"cached":{},"image_input":{},"thinking":{},"context_tokens":{},"destructive":{}}}"#,
                        json_string(&m.id),
                        json_string(&m.label),
                        m.preset,
                        m.cached,
                        m.image_input,
                        m.thinking,
                        ctx,
                        m.destructive
                    )
                })
                .collect::<Vec<_>>()
                .join(",");
            let default_url_json = p
                .default_base_url
                .map(json_string)
                .unwrap_or_else(|| "null".to_string());
            format!(
                r#"{{"id":{},"display_name":{},"family":{},"configured":{},"auth_source":{},"status_note":{},"setup_hint":{},"file_stored":{},"external_available":{},"keyless_supported":{},"default_base_url":{},"has_catalog":{},"models":[{}]}}"#,
                json_string(&p.id),
                json_string(&p.display_name),
                json_string(p.family),
                p.configured,
                json_string(p.auth_source),
                json_string(&p.status_note),
                json_string(&p.setup_hint),
                p.file_stored,
                p.external_available,
                p.keyless_supported,
                default_url_json,
                !p.catalog_ids.is_empty(),
                models_rendered
            )
        })
        .collect::<Vec<_>>()
        .join(",");

    format!(
        r#"{{"schema":"eve/web-models-v0","demo":{},"active":{{"source":{},"provider":{},"model":{},"configured":{},"note":{}}},"providers":[{}]}}"#,
        demo,
        json_string(active.source),
        opt_json(&active.provider),
        opt_json(&active.model),
        active.configured,
        json_string(&active.note),
        providers_rendered
    )
}

pub(crate) fn set_session_model(
    project_dir: &Path,
    session_dir: Option<&Path>,
    body: &str,
) -> Result<String, (u16, String)> {
    let doc = parse_json(body.as_bytes())
        .map_err(|_| (400, "Invalid model selection JSON".to_string()))?;
    let save_project_default = match doc.get("save_project_default") {
        None => false,
        Some(JVal::Bool(b)) => *b,
        Some(_) => return Err((400, "Invalid save_project_default flag".to_string())),
    };
    let clear = match doc.get("clear") {
        None => false,
        Some(JVal::Bool(b)) => *b,
        Some(_) => return Err((400, "Invalid clear flag".to_string())),
    };

    if clear {
        if let Some(dir) = session_dir {
            let mut state = corelib::session_state::load(dir)
                .ok()
                .flatten()
                .unwrap_or_else(|| corelib::session_state::SessionState {
                    approval_default: "allow-explicit".to_string(),
                    ..Default::default()
                });
            if state.approval_default.is_empty() {
                state.approval_default = "allow-explicit".to_string();
            }
            state.provider = None;
            state.model = None;
            corelib::session_state::save(dir, &state)
                .map_err(|_| (500, "Cannot save session state".to_string()))?;
            let remembered_path = crate::session::last_model_path(dir);
            if let Err(err) = std::fs::remove_file(&remembered_path) {
                if err.kind() != std::io::ErrorKind::NotFound {
                    return Err((500, "Cannot clear remembered model".to_string()));
                }
            }
        }
        if save_project_default {
            let mut data = load_project_data(project_dir);
            data.prefs.default_model = None;
            save_project_data(project_dir, &data)
                .map_err(|(status, msg)| (status, msg.to_string()))?;
        }
        return Ok(r#"{"saved":true,"cleared":true}"#.to_string());
    }

    let raw_provider = doc
        .get("provider")
        .and_then(JVal::as_str)
        .ok_or_else(|| (400, "Provider is required".to_string()))?;
    let raw_model = doc
        .get("model")
        .and_then(JVal::as_str)
        .ok_or_else(|| (400, "Model is required".to_string()))?;

    let provider_trimmed = raw_provider.trim();
    if provider_trimmed.is_empty() || provider_trimmed.starts_with('-') {
        return Err((400, "Invalid provider".to_string()));
    }
    let provider = config::credentials::normalize_provider(provider_trimmed)
        .ok_or_else(|| (400, "Unknown or invalid provider".to_string()))?;
    let model =
        validate_model_id(raw_model).ok_or_else(|| (400, "Invalid model id".to_string()))?;

    let (entries, store_err) = load_credentials_offline();
    let auth = inspect_provider_auth_offline(&provider, &entries, store_err.as_deref());
    if !auth.configured {
        let msg = if auth.auth_source == "expired" {
            format!(
                "Provider {} credentials expired. Run `{}` first.",
                provider,
                provider_short_login_hint(&provider)
            )
        } else {
            format!(
                "Provider {} is not configured. Run `{}` first.",
                provider,
                provider_short_login_hint(&provider)
            )
        };
        return Err((409, msg));
    }

    if save_project_default {
        let mut data = load_project_data(project_dir);
        data.prefs.default_model = Some(format!("{provider}/{model}"));
        save_project_data(project_dir, &data).map_err(|(status, msg)| (status, msg.to_string()))?;
    }

    if let Some(dir) = session_dir {
        let mut state = corelib::session_state::load(dir)
            .ok()
            .flatten()
            .unwrap_or_else(|| corelib::session_state::SessionState {
                approval_default: "allow-explicit".to_string(),
                ..Default::default()
            });
        if state.approval_default.is_empty() {
            state.approval_default = "allow-explicit".to_string();
        }
        state.provider = Some(provider.clone());
        state.model = Some(model.clone());
        corelib::session_state::save(dir, &state)
            .map_err(|_| (500, "Cannot save session state".to_string()))?;
        crate::session::remember_model(dir, &provider, &model);
    }

    let cached = crate::session::read_catalog(&provider)
        .iter()
        .any(|id| id == &model);
    Ok(format!(
        r#"{{"saved":true,"provider":{},"model":{},"cached":{cached},"configured":true}}"#,
        json_string(&provider),
        json_string(&model)
    ))
}

pub(crate) fn parse_session_policy(body: &str) -> Result<&'static str, (u16, String)> {
    let doc = parse_json(body.as_bytes()).map_err(|_| (400, "Invalid policy JSON".to_string()))?;
    let raw_policy = doc
        .get("policy")
        .and_then(JVal::as_str)
        .ok_or_else(|| (400, "Policy is required".to_string()))?;
    let canonical = match raw_policy.trim().to_ascii_lowercase().as_str() {
        "allow-explicit" | "yolo" | "allow" => "allow-explicit",
        "ask" => "ask",
        "deny" => "deny",
        _ => {
            return Err((
                400,
                "Policy must be allow-explicit (YOLO), ask, or deny".to_string(),
            ));
        }
    };

    Ok(canonical)
}

pub(crate) fn save_session_policy(dir: &Path, canonical: &str) -> Result<(), (u16, String)> {
    let mut state = corelib::session_state::load(dir)
        .map_err(|_| (500, "Cannot read session policy".to_string()))?
        .unwrap_or_default();
    state.approval_default = canonical.to_string();
    if canonical != "allow-explicit" {
        state.session_grants.clear();
    }
    corelib::session_state::save(dir, &state)
        .map_err(|_| (500, "Cannot save session policy".to_string()))
}

#[derive(Debug, Clone)]
pub(crate) struct StoredProfile {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) accent: String,
    pub(crate) theme: String,
    pub(crate) approval_policy: String,
    pub(crate) default_model: Option<String>,
    pub(crate) setup_complete: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct StoredProfilesData {
    pub(crate) active_id: String,
    pub(crate) items: Vec<StoredProfile>,
}

fn default_profiles() -> StoredProfilesData {
    StoredProfilesData {
        active_id: "default".to_string(),
        items: vec![
            StoredProfile {
                id: "default".to_string(),
                name: "Default".to_string(),
                accent: "#14b8c4".to_string(),
                theme: "prism".to_string(),
                approval_policy: "allow-explicit".to_string(),
                default_model: None,
                setup_complete: false,
            },
            StoredProfile {
                id: "review".to_string(),
                name: "Reviewer".to_string(),
                accent: "#3b82f6".to_string(),
                theme: "quiet".to_string(),
                approval_policy: "ask".to_string(),
                default_model: None,
                setup_complete: false,
            },
        ],
    }
}

fn normalize_profile_theme(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "eclipse" => Some("eclipse"),
        "orbit" => Some("orbit"),
        "prism" => Some("prism"),
        "dusk" => Some("dusk"),
        "sunset" => Some("sunset"),
        "quiet" => Some("quiet"),
        _ => None,
    }
}

fn normalize_profile_policy(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "allow-explicit" | "yolo" => Some("allow-explicit"),
        "ask" => Some("ask"),
        "deny" => Some("deny"),
        _ => None,
    }
}

fn profiles_state_path() -> Result<PathBuf, (u16, &'static str)> {
    Ok(state_dir()?.join("profiles.json"))
}

fn load_profiles_data() -> StoredProfilesData {
    let Ok(path) = profiles_state_path() else {
        return default_profiles();
    };
    let Ok((bytes, truncated)) = read_bounded_file(&path, MAX_STATE_FILE_BYTES) else {
        return default_profiles();
    };
    if truncated {
        return default_profiles();
    }
    let Ok(doc) = parse_json(&bytes) else {
        return default_profiles();
    };
    let mut items = Vec::new();
    let mut seen = BTreeSet::new();
    if let Some(JVal::Arr(arr)) = doc.get("items") {
        for item in arr.iter().take(24) {
            let Some(id) = item
                .get("id")
                .and_then(JVal::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.len() <= 40)
            else {
                continue;
            };
            if !seen.insert(id.to_string()) {
                continue;
            }
            let name = item
                .get("name")
                .and_then(JVal::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.len() <= 60)
                .unwrap_or(id)
                .to_string();
            let accent = item
                .get("accent")
                .and_then(JVal::as_str)
                .filter(|c| !c.is_empty() && valid_color(c))
                .unwrap_or("#14b8c4")
                .to_string();
            let theme = item
                .get("theme")
                .and_then(JVal::as_str)
                .and_then(normalize_profile_theme)
                .unwrap_or("eclipse")
                .to_string();
            let approval_policy = item
                .get("approval_policy")
                .and_then(JVal::as_str)
                .and_then(normalize_profile_policy)
                .unwrap_or("allow-explicit")
                .to_string();
            let default_model = item
                .get("default_model")
                .and_then(JVal::as_str)
                .and_then(|raw| parse_project_default_model(raw).map(|(p, m)| format!("{p}/{m}")));
            // Profiles saved before setup was introduced already have a chosen policy.
            let setup_complete = !matches!(item.get("setup_complete"), Some(JVal::Bool(false)));
            items.push(StoredProfile {
                id: id.to_string(),
                name,
                accent,
                theme,
                approval_policy,
                default_model,
                setup_complete,
            });
        }
    }
    if items.is_empty() {
        return default_profiles();
    }
    let active_id = doc
        .get("active_id")
        .and_then(JVal::as_str)
        .filter(|id| items.iter().any(|p| p.id == *id))
        .map(str::to_string)
        .unwrap_or_else(|| items[0].id.clone());
    StoredProfilesData { active_id, items }
}

fn serialize_profiles_data(data: &StoredProfilesData) -> String {
    let items_json = data
        .items
        .iter()
        .map(|p| {
            format!(
                r#"{{"id":{},"name":{},"accent":{},"theme":{},"approval_policy":{},"default_model":{},"setup_complete":{}}}"#,
                json_string(&p.id),
                json_string(&p.name),
                json_string(&p.accent),
                json_string(&p.theme),
                json_string(&p.approval_policy),
                opt_json(&p.default_model),
                p.setup_complete
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    format!(
        r#"{{"active_id":{},"items":[{items_json}]}}"#,
        json_string(&data.active_id)
    )
}

fn save_profiles_data(data: &StoredProfilesData) -> Result<(), (u16, String)> {
    let path = profiles_state_path().map_err(|(s, m)| (s, m.to_string()))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|_| (500, "Cannot create web state directory".to_string()))?;
    }
    let json = serialize_profiles_data(data);
    if json.len() > MAX_STATE_FILE_BYTES {
        return Err((413, "Profiles state exceeds budget".to_string()));
    }
    crate::session::write_file_atomic(&path, json.as_bytes())
        .map_err(|_| (500, "Cannot persist profiles".to_string()))
}

pub(crate) fn profiles_json() -> String {
    serialize_profiles_data(&load_profiles_data())
}

fn slugify_profile_id(name: &str, existing: &[StoredProfile]) -> String {
    let mut base: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    while base.contains("--") {
        base = base.replace("--", "-");
    }
    let trimmed = base.trim_matches('-');
    let stem = if trimmed.is_empty() {
        "profile".to_string()
    } else {
        trimmed.chars().take(28).collect()
    };
    if !existing.iter().any(|p| p.id == stem) {
        return stem;
    }
    for n in 2..=100 {
        let candidate = format!("{stem}-{n}");
        if !existing.iter().any(|p| p.id == candidate) {
            return candidate;
        }
    }
    format!("profile-{}", existing.len() + 1)
}

pub(crate) fn mutate_profiles(body: &str) -> Result<String, (u16, String)> {
    let doc = parse_json(body.as_bytes()).map_err(|_| (400, "Invalid profile JSON".to_string()))?;
    let op = doc
        .get("op")
        .and_then(JVal::as_str)
        .ok_or_else(|| (400, "Profile op is required".to_string()))?;
    let mut data = load_profiles_data();

    match op {
        "select" => {
            let id = doc
                .get("id")
                .and_then(JVal::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| (400, "Profile id is required".to_string()))?;
            if !data.items.iter().any(|p| p.id == id) {
                return Err((404, "Profile not found".to_string()));
            }
            data.active_id = id.to_string();
        }
        "create" => {
            if data.items.len() >= 24 {
                return Err((409, "Maximum 24 profiles reached".to_string()));
            }
            let raw_name = doc
                .get("name")
                .and_then(JVal::as_str)
                .map(str::trim)
                .ok_or_else(|| (400, "Profile name is required".to_string()))?;
            let name = clean_text(raw_name, 60, false).map_err(|(s, m)| (s, m.to_string()))?;
            if name.is_empty() {
                return Err((400, "Profile name is required".to_string()));
            }
            let accent = match doc.get("accent").and_then(JVal::as_str) {
                Some(c) if !c.is_empty() && valid_color(c) => c.to_string(),
                Some(_) => return Err((400, "Invalid accent color".to_string())),
                None => "#14b8c4".to_string(),
            };
            let theme = match doc.get("theme").and_then(JVal::as_str) {
                Some(t) => normalize_profile_theme(t)
                    .ok_or_else(|| (400, "Invalid artwork theme".to_string()))?
                    .to_string(),
                None => "prism".to_string(),
            };
            let approval_policy = match doc.get("approval_policy").and_then(JVal::as_str) {
                Some(p) => normalize_profile_policy(p)
                    .ok_or_else(|| (400, "Invalid approval policy".to_string()))?
                    .to_string(),
                None => "allow-explicit".to_string(),
            };
            let default_model = match doc.get("default_model").and_then(JVal::as_str) {
                Some(m) if !m.trim().is_empty() => {
                    let (p, model) = parse_project_default_model(m).ok_or_else(|| {
                        (400, "Preferred model must use provider/model".to_string())
                    })?;
                    Some(format!("{p}/{model}"))
                }
                _ => None,
            };
            let id = slugify_profile_id(&name, &data.items);
            data.items.push(StoredProfile {
                id: id.clone(),
                name,
                accent,
                theme,
                approval_policy,
                default_model,
                setup_complete: doc.get("approval_policy").is_some(),
            });
            data.active_id = id;
        }
        "update" => {
            let target_id = doc
                .get("id")
                .and_then(JVal::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&data.active_id)
                .to_string();
            let Some(item) = data.items.iter_mut().find(|p| p.id == target_id) else {
                return Err((404, "Profile not found".to_string()));
            };
            if let Some(val) = doc.get("name") {
                let raw = val
                    .as_str()
                    .map(str::trim)
                    .ok_or_else(|| (400, "Invalid profile name".to_string()))?;
                let name = clean_text(raw, 60, false).map_err(|(s, m)| (s, m.to_string()))?;
                if name.is_empty() {
                    return Err((400, "Profile name cannot be empty".to_string()));
                }
                item.name = name;
            }
            if let Some(val) = doc.get("accent") {
                let c = val
                    .as_str()
                    .filter(|s| !s.is_empty() && valid_color(s))
                    .ok_or_else(|| (400, "Invalid accent color".to_string()))?;
                item.accent = c.to_string();
            }
            if let Some(val) = doc.get("theme") {
                let t = val
                    .as_str()
                    .and_then(normalize_profile_theme)
                    .ok_or_else(|| (400, "Invalid artwork theme".to_string()))?;
                item.theme = t.to_string();
            }
            if let Some(val) = doc.get("approval_policy") {
                let p = val
                    .as_str()
                    .and_then(normalize_profile_policy)
                    .ok_or_else(|| (400, "Invalid approval policy".to_string()))?;
                item.approval_policy = p.to_string();
                item.setup_complete = true;
            }
            if let Some(val) = doc.get("default_model") {
                item.default_model = match val {
                    JVal::Null => None,
                    JVal::Str(s) if s.trim().is_empty() => None,
                    JVal::Str(s) => {
                        let (p, m) = parse_project_default_model(s).ok_or_else(|| {
                            (400, "Preferred model must use provider/model".to_string())
                        })?;
                        Some(format!("{p}/{m}"))
                    }
                    _ => return Err((400, "Invalid default_model".to_string())),
                };
            }
        }
        "delete" => {
            if data.items.len() <= 1 {
                return Err((409, "Cannot delete the last profile".to_string()));
            }
            let id = doc
                .get("id")
                .and_then(JVal::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| (400, "Profile id is required".to_string()))?;
            let before = data.items.len();
            data.items.retain(|p| p.id != id);
            if data.items.len() == before {
                return Err((404, "Profile not found".to_string()));
            }
            if data.active_id == id {
                data.active_id = data.items[0].id.clone();
            }
        }
        _ => return Err((400, "Unsupported profile op".to_string())),
    }

    save_profiles_data(&data)?;
    Ok(serialize_profiles_data(&data))
}

fn validate_provider_base_url(raw: &str) -> Result<String, (u16, String)> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if !(trimmed.starts_with("https://") || trimmed.starts_with("http://"))
        || trimmed.len() > 512
        || trimmed.bytes().any(|b| b <= b' ' || b == 0x7f)
    {
        return Err((
            400,
            "Base URL must start with http:// or https:// without spaces".to_string(),
        ));
    }
    Ok(trimmed.to_string())
}

pub(crate) fn configure_provider(body: &str) -> Result<String, (u16, String)> {
    let doc = parse_json(body.as_bytes())
        .map_err(|_| (400, "Invalid provider configuration JSON".to_string()))?;
    let raw_provider = doc
        .get("provider")
        .and_then(JVal::as_str)
        .ok_or_else(|| (400, "Provider is required".to_string()))?;
    let provider_trimmed = raw_provider.trim();
    if provider_trimmed.is_empty() || provider_trimmed.starts_with('-') {
        return Err((400, "Invalid provider".to_string()));
    }
    let provider = config::credentials::normalize_provider(provider_trimmed)
        .ok_or_else(|| (400, "Unknown or invalid provider".to_string()))?;

    let op = doc.get("op").and_then(JVal::as_str).unwrap_or("connect");
    let creds_path = config::credentials::default_path()
        .map_err(|err| (500, format!("Cannot resolve credentials path: {err}")))?;

    match op {
        "disconnect" | "remove" => {
            match config::credentials::remove(&creds_path, &provider) {
                Ok(()) => {}
                Err(config::credentials::CredentialsError::UnknownProvider { .. }) => {
                    return Err((
                        404,
                        format!("No stored API key or endpoint override found for {provider}"),
                    ));
                }
                Err(err) => {
                    return Err((
                        500,
                        format!("Cannot remove stored credentials for {provider}: {err}"),
                    ));
                }
            }
            let (entries, store_err) = load_credentials_offline();
            let auth = inspect_provider_auth_offline(&provider, &entries, store_err.as_deref());
            Ok(format!(
                r#"{{"saved":true,"removed":true,"provider":{},"configured":{},"auth_source":{},"status_note":{}}}"#,
                json_string(&provider),
                auth.configured,
                json_string(auth.auth_source),
                json_string(&auth.status_note),
            ))
        }
        "connect" => {
            let keyless = match doc.get("keyless") {
                None => false,
                Some(JVal::Bool(flag)) => *flag,
                Some(_) => return Err((400, "Invalid keyless flag".to_string())),
            };
            let base_url = match doc.get("base_url") {
                None => String::new(),
                Some(JVal::Str(url)) => validate_provider_base_url(url)?,
                Some(_) => return Err((400, "Invalid base_url value".to_string())),
            };
            if keyless {
                if !provider::key_optional(&provider) {
                    return Err((
                        400,
                        format!("Provider {provider} requires an API key (not keyless)"),
                    ));
                }
                let effective_url = if base_url.is_empty() {
                    provider::default_base_url(&provider)
                        .ok_or_else(|| {
                            (
                                400,
                                "Base URL is required for keyless local endpoint".to_string(),
                            )
                        })?
                        .to_string()
                } else {
                    base_url
                };
                config::credentials::store_keyless(&creds_path, &provider, &effective_url)
                    .map_err(|err| (500, format!("Cannot save endpoint for {provider}: {err}")))?;
            } else {
                let raw_key = doc
                    .get("api_key")
                    .and_then(JVal::as_str)
                    .unwrap_or_default();
                let api_key = raw_key.trim();
                if api_key.is_empty() {
                    return Err((400, "API key is required".to_string()));
                }
                if api_key.contains(['\n', '\r']) || api_key.len() > 8192 {
                    return Err((400, "API key contains invalid characters".to_string()));
                }
                if base_url.is_empty() && provider::default_base_url(&provider).is_none() {
                    return Err((400, format!("Custom base URL is required for {provider}")));
                }
                config::credentials::store(&creds_path, &provider, api_key, &base_url)
                    .map_err(|err| (500, format!("Cannot save API key for {provider}: {err}")))?;
            }
            let (entries, store_err) = load_credentials_offline();
            let auth = inspect_provider_auth_offline(&provider, &entries, store_err.as_deref());
            Ok(format!(
                r#"{{"saved":true,"removed":false,"provider":{},"configured":{},"auth_source":{},"status_note":{}}}"#,
                json_string(&provider),
                auth.configured,
                json_string(auth.auth_source),
                json_string(&auth.status_note),
            ))
        }
        _ => Err((400, "Unsupported provider operation".to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contrib_projection_is_deterministic_and_marks_unavailable_capabilities() {
        let entries = vec![
            ContribFixtureEntry {
                owner: "lint-plugin".into(),
                name: "summary".into(),
                kind: "panel".into(),
                title: "Lint Summary".into(),
                body: "<script>alert(1)</script> 0 warnings".into(),
            },
            ContribFixtureEntry {
                owner: "lint-plugin".into(),
                name: "badge".into(),
                kind: "status-item".into(),
                title: "Lint: ok".into(),
                body: "clean".into(),
            },
            ContribFixtureEntry {
                owner: "lint-plugin".into(),
                name: "ask".into(),
                kind: "prompt-widget".into(),
                title: "Interactive Prompt".into(),
                body: "secret prompt".into(),
            },
            ContribFixtureEntry {
                owner: "lint-plugin".into(),
                name: "future".into(),
                kind: "custom-html".into(),
                title: "Custom Widget".into(),
                body: "<b>bad</b>".into(),
            },
        ];
        let projected = project_contrib_rows(&entries, &["ui.panel", "ui.status-item"]);
        assert_eq!(projected.len(), 4);
        assert!(projected[0].available);
        assert_eq!(projected[0].capability, "ui.panel");
        assert_eq!(projected[0].body, "<script>alert(1)</script> 0 warnings");
        assert!(projected[1].available);
        assert_eq!(projected[1].capability, "ui.status-item");
        assert!(!projected[2].available);
        assert!(projected[2].reason.contains("ui.prompt-widget"));
        assert!(projected[2].body.is_empty());
        assert!(!projected[3].available);
        assert!(projected[3].reason.contains("Unknown contribution kind"));
    }

    #[test]
    fn prefs_sources_and_file_preview_round_trip_and_enforce_bounds() {
        let scratch = testsupport::scratch::scratch("wisp-web-state");
        let dir = scratch.as_path();
        let state_dir = dir.join("state");
        let project = dir.join("proj");
        std::fs::create_dir_all(project.join(".wisp-chat")).unwrap();
        std::fs::write(project.join("AGENTS.md"), "Keep edits small\n").unwrap();
        std::fs::write(project.join("notes.txt"), "hello world\n").unwrap();
        std::fs::write(project.join(".env"), "SECRET=1\n").unwrap();
        std::fs::write(project.join("bin.dat"), b"abc\0def").unwrap();

        let previous = std::env::var_os("WISP_WEB_STATE_DIR");
        std::env::set_var("WISP_WEB_STATE_DIR", &state_dir);

        let updated = update_prefs(
            &project,
            None,
            r##"{"name":"Alpha","icon":"🟢","color":"#90edda","pin":true,"default_model":"openai/gpt-5","note":"Ship cleanly"}"##,
        )
        .expect("prefs update");
        assert!(updated.contains("saved"));
        let loaded = load_project_data(&project);
        assert_eq!(loaded.prefs.name.as_deref(), Some("Alpha"));
        assert_eq!(loaded.prefs.color.as_deref(), Some("#90edda"));
        assert!(loaded.prefs.pin);
        assert_eq!(loaded.prefs.default_model.as_deref(), Some("openai/gpt-5"));
        assert!(update_prefs(&project, None, r##"{"color":"red"}"##).is_err());

        let saved = mutate_sources(
            &project,
            false,
            r#"{"op":"save","source":"chat · #2","session":".wisp-chat","sequence":2,"text":"Important finding"}"#,
        )
        .expect("save excerpt");
        assert!(saved.contains("saved"));
        mutate_sources(
            &project,
            false,
            r#"{"op":"remember","text":"Use offline cargo"}"#,
        )
        .expect("remember fact");
        let sources = project_sources_json(&project, false);
        assert!(sources.contains("Keep edits small"));
        assert!(sources.contains("Important finding"));
        assert!(sources.contains("Use offline cargo"));

        let file_ok = read_project_file(&project, "notes.txt").expect("regular utf8 file");
        assert!(file_ok.contains("hello world"));
        assert!(read_project_file(&project, ".env").is_err());
        assert!(read_project_file(&project, "../escape").is_err());
        assert!(read_project_file(&project, "bin.dat").is_err());

        match previous {
            Some(v) => std::env::set_var("WISP_WEB_STATE_DIR", v),
            None => std::env::remove_var("WISP_WEB_STATE_DIR"),
        }
    }
}
