//! Bounded optional built-in: local code navigation and diagnostics (RD-38).
//!
//! Disabled unless the user config enables `tools.builtins = diagnostics`.
//! `tool/diagnostics` runs in-process, reads only regular files inside the
//! session project root, and rebuilds one bounded index per call. It is
//! read-only and passes through the same catalog, hard-deny, approval,
//! sandbox verdict, and journal path as every host tool. It is not a
//! sandbox and not an LSP/DAP client: checks are deliberately bounded
//! structural checks (delimiter balance, JSON syntax, conflict markers)
//! plus symbol outline and token search, not compiler or language-server
//! parity.

use crate::plain::printable;
use provider::JVal;
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

/// The optional built-in host tool shipped by this module.
pub(crate) const DIAGNOSTICS_TOOL: &str = "tool/diagnostics";
/// The `tools.builtins` name that enables this capability.
pub(crate) const BUILTIN_NAME: &str = config::BUILTIN_DIAGNOSTICS;
/// Cancellation reason returned to the session when a call is stopped.
pub(crate) const CANCELLED: &str = "diagnostics cancelled";
/// Provider-facing description; kept short because it rides every request
/// whenever the optional built-in is enabled.
pub(crate) const TOOL_DESCRIPTION: &str = "bounded read-only code navigation and diagnostics over project files; action is status, outline (with path), find (with query), or check; structural checks are not a compiler or language server";

pub(crate) const MAX_INDEX_FILES: usize = 2048;
pub(crate) const MAX_INDEX_BYTES: u64 = 16 * 1024 * 1024;
pub(crate) const MAX_FILE_BYTES: u64 = 256 * 1024;
pub(crate) const MAX_RESULT_BYTES: usize = 6 * 1024;
const MAX_OUTLINE_SYMBOLS: usize = 100;
const MAX_FIND_HITS: usize = 80;
const MAX_FINDINGS: usize = 80;
const MAX_FINDINGS_PER_FILE: usize = 8;
const WALK_MAX_DEPTH: usize = 16;
const MAX_QUERY_BYTES: usize = 128;
const MAX_PATH_BYTES: usize = 1024;
const MAX_EXCERPT_CHARS: usize = 120;
const SUPPORTED_EXTENSIONS: &str = ".rs, .py, .js, .mjs, .cjs, .jsx, .ts, .tsx, .go, .json";

/// Resolved optional-built-in setting for one session open.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct BuiltinSetting {
    pub(crate) diagnostics: bool,
    pub(crate) ask_question: bool,
    pub(crate) web_fetch: bool,
    pub(crate) web_search: bool,
    pub(crate) schedule: bool,
    pub(crate) agent: bool,
    pub(crate) sleep: bool,
    pub(crate) code: bool,
    pub(crate) state: bool,
    pub(crate) sleep_max_seconds: u64,
    pub(crate) web: config::WebSettings,
    pub(crate) notices: Vec<String>,
}

/// Read the optional built-in setting from the default user and project
/// config paths. An unreadable or invalid optional value degrades to
/// disabled with one notice; it never bricks the session.
pub(crate) fn read_setting() -> BuiltinSetting {
    read_setting_from_files(
        &config::default_config_path(),
        &config::default_project_config_path(),
    )
}

/// Explicit-path form for tests and callers that already resolved the
/// user and project config paths.
pub(crate) fn read_setting_from_files(user: &Path, project: &Path) -> BuiltinSetting {
    let mut config = config::Config::default();
    let mut notices = Vec::new();
    if let Err(error) = config.load(user, config::LayerKind::User) {
        notices.push(format!(
            "optional built-ins disabled: user config could not be loaded ({error})"
        ));
        return BuiltinSetting {
            notices,
            ..BuiltinSetting::default()
        };
    }
    if let Err(error) = config.load(project, config::LayerKind::Project) {
        notices.push(format!(
            "optional built-ins disabled: project config could not be loaded ({error})"
        ));
        return BuiltinSetting {
            notices,
            ..BuiltinSetting::default()
        };
    }
    if config
        .project_builtin_suggestion()
        .is_some_and(|raw| !raw.trim().is_empty())
    {
        notices.push(
            "project tools.builtins is ignored; optional built-ins are enabled only in the user config"
                .to_string(),
        );
    }
    if config.project_web_suggestion() {
        notices.push(
            "project web.* settings are ignored; web tools are configured only in the user config"
                .to_string(),
        );
    }
    if config.project_sleep_suggestion() {
        notices.push(
            "project tools.sleep_max_seconds is ignored; the timer wait bound is configured only in the user config"
                .to_string(),
        );
    }
    match config.builtin_tools() {
        Ok(names) => {
            let (web, web_ok) = match config.web_settings() {
                Ok(settings) => (settings, true),
                Err(error) => {
                    notices.push(format!("web tools disabled: {error}"));
                    (config::WebSettings::default(), false)
                }
            };
            let sleep_max_seconds = match config.sleep_max_seconds() {
                Ok(seconds) => seconds,
                Err(error) => {
                    notices.push(format!(
                        "sleep tool bound invalid: {error}; using the default {}s",
                        config::DEFAULT_SLEEP_MAX_SECONDS
                    ));
                    config::DEFAULT_SLEEP_MAX_SECONDS
                }
            };
            BuiltinSetting {
                diagnostics: names.iter().any(|name| name == BUILTIN_NAME),
                ask_question: names
                    .iter()
                    .any(|name| name == crate::ask_question::BUILTIN_NAME),
                web_fetch: web_ok
                    && names
                        .iter()
                        .any(|name| name == crate::web_fetch::BUILTIN_NAME),
                web_search: web_ok
                    && names
                        .iter()
                        .any(|name| name == crate::web_search::BUILTIN_NAME),
                schedule: names
                    .iter()
                    .any(|name| name == crate::schedule_tool::BUILTIN_NAME),
                agent: names
                    .iter()
                    .any(|name| name == crate::agent_tool::BUILTIN_NAME),
                sleep: names
                    .iter()
                    .any(|name| name == crate::sleep_tool::BUILTIN_NAME),
                code: names
                    .iter()
                    .any(|name| name == crate::code_mode::BUILTIN_NAME),
                state: names
                    .iter()
                    .any(|name| name == crate::state_slots::BUILTIN_NAME),
                sleep_max_seconds,
                web,
                notices,
            }
        }
        Err(error) => {
            notices.push(format!("optional built-ins disabled: {error}"));
            BuiltinSetting {
                notices,
                ..BuiltinSetting::default()
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Language {
    Rust,
    Python,
    JavaScript,
    TypeScript,
    Go,
    Json,
}

impl Language {
    fn from_path(path: &Path) -> Option<Self> {
        let extension = path.extension()?.to_str()?.to_ascii_lowercase();
        match extension.as_str() {
            "rs" => Some(Self::Rust),
            "py" => Some(Self::Python),
            "js" | "mjs" | "cjs" | "jsx" => Some(Self::JavaScript),
            "ts" | "tsx" => Some(Self::TypeScript),
            "go" => Some(Self::Go),
            "json" => Some(Self::Json),
            _ => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::Python => "python",
            Self::JavaScript => "javascript",
            Self::TypeScript => "typescript",
            Self::Go => "go",
            Self::Json => "json",
        }
    }

    fn is_code(self) -> bool {
        !matches!(self, Self::Json)
    }
}

#[derive(Debug)]
struct SourceFile {
    path: String,
    language: Language,
    text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Symbol {
    name: String,
    kind: &'static str,
    line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Finding {
    line: usize,
    column: usize,
    message: String,
}

#[derive(Debug)]
struct Index {
    root: PathBuf,
    files: Vec<SourceFile>,
    bytes: u64,
    skipped: usize,
    limited: bool,
}

impl Index {
    fn build(root: &Path, cancelled: &mut dyn FnMut() -> bool) -> Result<Self, String> {
        let root = std::fs::canonicalize(root)
            .map_err(|error| format!("diagnostics: project root unavailable: {error}"))?;
        let mut stack = vec![(root.clone(), 0usize)];
        let mut candidates: Vec<(PathBuf, Language)> = Vec::new();
        let mut skipped = 0usize;
        let mut limited = false;
        while let Some((dir, depth)) = stack.pop() {
            if cancelled() {
                return Err(CANCELLED.to_string());
            }
            if depth > WALK_MAX_DEPTH {
                limited = true;
                skipped += 1;
                continue;
            }
            let entries = match std::fs::read_dir(&dir) {
                Ok(entries) => entries,
                Err(_) => {
                    skipped += 1;
                    continue;
                }
            };
            for entry in entries {
                let Ok(entry) = entry else {
                    skipped += 1;
                    continue;
                };
                let name = entry.file_name().to_string_lossy().into_owned();
                if matches!(
                    name.as_str(),
                    ".git" | ".wisp-chat" | "target" | "node_modules"
                ) || name.starts_with(".wisp-chat-")
                {
                    continue;
                }
                let path = entry.path();
                let Ok(metadata) = std::fs::symlink_metadata(&path) else {
                    skipped += 1;
                    continue;
                };
                if metadata.file_type().is_symlink() {
                    skipped += 1;
                    continue;
                }
                if metadata.is_dir() {
                    stack.push((path, depth + 1));
                    continue;
                }
                if !metadata.is_file() {
                    skipped += 1;
                    continue;
                }
                if crate::session::is_secret_file_name(&name) {
                    skipped += 1;
                    continue;
                }
                let Some(language) = Language::from_path(&path) else {
                    continue;
                };
                candidates.push((path, language));
            }
        }
        candidates.sort_by(|left, right| left.0.cmp(&right.0));
        let mut files = Vec::new();
        let mut bytes = 0u64;
        for (path, language) in candidates {
            if cancelled() {
                return Err(CANCELLED.to_string());
            }
            if files.len() >= MAX_INDEX_FILES {
                limited = true;
                break;
            }
            let Ok(metadata) = std::fs::symlink_metadata(&path) else {
                skipped += 1;
                continue;
            };
            if !metadata.is_file() {
                skipped += 1;
                continue;
            }
            if metadata.len() > MAX_FILE_BYTES {
                skipped += 1;
                limited = true;
                continue;
            }
            if bytes.saturating_add(metadata.len()) > MAX_INDEX_BYTES {
                limited = true;
                break;
            }
            let Ok(raw) = std::fs::read(&path) else {
                skipped += 1;
                continue;
            };
            if raw.len() as u64 > MAX_FILE_BYTES
                || bytes.saturating_add(raw.len() as u64) > MAX_INDEX_BYTES
            {
                skipped += 1;
                limited = true;
                continue;
            }
            if raw.contains(&0) {
                skipped += 1;
                continue;
            }
            let Ok(text) = String::from_utf8(raw) else {
                skipped += 1;
                continue;
            };
            bytes = bytes.saturating_add(text.len() as u64);
            let relative = path
                .strip_prefix(&root)
                .map(|relative| relative.to_string_lossy().replace('\\', "/"))
                .unwrap_or_else(|_| path.display().to_string());
            files.push(SourceFile {
                path: relative,
                language,
                text,
            });
        }
        Ok(Self {
            root,
            files,
            bytes,
            skipped,
            limited,
        })
    }
}

/// Runs one `tool/diagnostics` call against `root`. Output is a bounded
/// text result; malformed arguments and authority refusals return `Err`,
/// while unsupported projects return an explanatory fallback result.
pub(crate) fn run(
    root: &Path,
    args: &[u8],
    cancelled: &mut dyn FnMut() -> bool,
) -> Result<String, String> {
    let value = provider::parse_json(args).map_err(|error| {
        format!("diagnostics: arguments must be a JSON object with an action: {error}")
    })?;
    let action = value.get("action").and_then(JVal::as_str).ok_or_else(|| {
        "diagnostics: action is required (status, outline, find, check)".to_string()
    })?;
    match action {
        "status" => {
            let index = Index::build(root, cancelled)?;
            Ok(cap_output(status_text(&index)))
        }
        "outline" => {
            let path = required_string(&value, "path", "outline needs a relative path")?;
            let index = Index::build(root, cancelled)?;
            Ok(cap_output(outline_text(&index, path)?))
        }
        "find" => {
            let query = required_string(&value, "query", "find needs a query")?;
            let index = Index::build(root, cancelled)?;
            Ok(cap_output(find_text(&index, query)?))
        }
        "check" | "diagnostics" => {
            let index = Index::build(root, cancelled)?;
            Ok(cap_output(check_text(&index)))
        }
        other => Err(format!(
            "diagnostics: unknown action {other:?} (available: status, outline, find, check)"
        )),
    }
}

fn required_string<'a>(value: &'a JVal, key: &str, missing: &str) -> Result<&'a str, String> {
    value
        .get(key)
        .and_then(JVal::as_str)
        .ok_or_else(|| format!("diagnostics: {missing} (string field `{key}`)"))
}

fn cap_output(text: String) -> String {
    if text.len() <= MAX_RESULT_BYTES {
        return text;
    }
    let mut end = MAX_RESULT_BYTES;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{}\n[truncated: diagnostics result exceeded {MAX_RESULT_BYTES} bytes]",
        &text[..end]
    )
}

fn status_text(index: &Index) -> String {
    let mut languages: BTreeMap<Language, usize> = BTreeMap::new();
    for file in &index.files {
        *languages.entry(file.language).or_insert(0) += 1;
    }
    let languages = if languages.is_empty() {
        "none".to_string()
    } else {
        languages
            .iter()
            .map(|(language, count)| format!("{}={count}", language.label()))
            .collect::<Vec<_>>()
            .join(" ")
    };
    format!(
        "diagnostics: enabled (optional built-in; user config tools.builtins)\n\
         authority: read-only project scan inside the wisp process with ambient user authority (not a sandbox)\n\
         initialization: per call; no background process and no persistent cache (restart rebuilds from disk)\n\
         index: files={} bytes={} skipped={} truncated={}\n\
         languages: {languages}\n\
         limits: files<={MAX_INDEX_FILES} bytes<={MAX_INDEX_BYTES} file<={MAX_FILE_BYTES} result<={MAX_RESULT_BYTES} findings<={MAX_FINDINGS} hits<={MAX_FIND_HITS}\n\
         actions: status, outline (path), find (query), check",
        index.files.len(),
        index.bytes,
        index.skipped,
        index.limited
    )
}

fn normalize_relative(raw: &str) -> Result<String, String> {
    if raw.is_empty()
        || raw.len() > MAX_PATH_BYTES
        || raw.contains('\0')
        || raw.contains(['\n', '\r'])
    {
        return Err(format!(
            "diagnostics: path {raw:?} must be 1-{MAX_PATH_BYTES} bytes on one line"
        ));
    }
    if raw.contains('\\') || Path::new(raw).is_absolute() {
        return Err(format!("diagnostics: path {raw:?} escapes project root"));
    }
    let mut parts = Vec::new();
    for component in Path::new(raw).components() {
        match component {
            Component::Normal(part) => parts.push(part.to_string_lossy().into_owned()),
            Component::CurDir => {}
            _ => return Err(format!("diagnostics: path {raw:?} escapes project root")),
        }
    }
    if parts.is_empty() {
        return Err(format!("diagnostics: path {raw:?} names no project file"));
    }
    Ok(parts.join("/"))
}

fn refuse_secret_path(raw: &str, relative: &str) -> Result<(), String> {
    let name = relative.rsplit('/').next().unwrap_or(relative);
    if crate::session::is_secret_file_name(name) {
        return Err(format!(
            "diagnostics: path {raw:?} is secret-shaped and stays unread"
        ));
    }
    Ok(())
}

fn outline_text(index: &Index, raw: &str) -> Result<String, String> {
    let relative = normalize_relative(raw)?;
    refuse_secret_path(raw, &relative)?;
    if let Some(file) = index.files.iter().find(|file| file.path == relative) {
        let symbols = file_symbols(file);
        if symbols.is_empty() {
            return Ok(format!("outline {}: no symbols found", file.path));
        }
        let mut lines = vec![format!(
            "outline {}: {} symbol(s)",
            file.path,
            symbols.len()
        )];
        for symbol in symbols.iter().take(MAX_OUTLINE_SYMBOLS) {
            lines.push(format!(
                "{}:{}: {} {}",
                file.path, symbol.line, symbol.kind, symbol.name
            ));
        }
        if symbols.len() > MAX_OUTLINE_SYMBOLS {
            lines.push(format!("... truncated at {MAX_OUTLINE_SYMBOLS} symbols"));
        }
        return Ok(lines.join("\n"));
    }
    let joined = index.root.join(&relative);
    match std::fs::symlink_metadata(&joined) {
        Err(_) => Ok(format!(
            "outline {relative}: not found in project; fallback: tool/search locates project paths"
        )),
        Ok(metadata) => {
            if metadata.file_type().is_symlink() {
                return Err(format!(
                    "diagnostics: path {raw:?} is a symlink; refusing to leave project root"
                ));
            }
            if !metadata.is_file() {
                return Ok(format!(
                    "outline {relative}: not a regular file; fallback: tool/search locates project paths"
                ));
            }
            let canonical = std::fs::canonicalize(&joined).map_err(|error| {
                format!("diagnostics: path {raw:?} cannot be resolved: {error}")
            })?;
            if !canonical.starts_with(&index.root) {
                return Err(format!("diagnostics: path {raw:?} escapes project root"));
            }
            if Language::from_path(&joined).is_none() {
                return Ok(format!(
                    "outline {relative}: unsupported file type; supported: {SUPPORTED_EXTENSIONS}; fallback: tool/search locates project paths"
                ));
            }
            Ok(format!(
                "outline {relative}: not indexed (outside the bounded index: file too large, binary, or index limit); fallback: tool/search or tool/shell"
            ))
        }
    }
}

fn file_symbols(file: &SourceFile) -> Vec<Symbol> {
    if !file.language.is_code() {
        return Vec::new();
    }
    let mut symbols = Vec::new();
    for (index, line) in file.text.lines().enumerate() {
        symbols.extend(line_symbols(line, file.language, index + 1));
    }
    symbols
}

fn find_text(index: &Index, query: &str) -> Result<String, String> {
    let query = query.trim();
    if query.is_empty()
        || query.len() > MAX_QUERY_BYTES
        || query.chars().any(|character| character.is_control())
    {
        return Err(format!(
            "diagnostics: query must be 1-{MAX_QUERY_BYTES} printable bytes on one line"
        ));
    }
    let code_files: Vec<&SourceFile> = index
        .files
        .iter()
        .filter(|file| file.language.is_code())
        .collect();
    let mut definitions = Vec::new();
    let mut references = Vec::new();
    let mut total = 0usize;
    let mut truncated = false;
    for file in &code_files {
        for (index, line) in file.text.lines().enumerate() {
            if definitions.len() + references.len() >= MAX_FIND_HITS {
                truncated = true;
                break;
            }
            let line_number = index + 1;
            let symbol = line_symbols(line, file.language, line_number)
                .into_iter()
                .find(|symbol| symbol.name == query);
            if let Some(symbol) = symbol {
                definitions.push(format!(
                    "def {}:{}: {} {}",
                    file.path, line_number, symbol.kind, symbol.name
                ));
                total += 1;
            }
        }
    }
    if definitions.len() < MAX_FIND_HITS {
        for file in &code_files {
            for (index, line) in file.text.lines().enumerate() {
                if definitions.len() + references.len() >= MAX_FIND_HITS {
                    truncated = true;
                    break;
                }
                let line_number = index + 1;
                let is_definition = line_symbols(line, file.language, line_number)
                    .iter()
                    .any(|symbol| symbol.name == query);
                if is_definition || !contains_query(line, query) {
                    continue;
                }
                references.push(format!(
                    "ref {}:{}: {}",
                    file.path,
                    line_number,
                    excerpt(line, query)
                ));
                total += 1;
            }
        }
    }
    if total == 0 {
        return Ok(format!(
            "find {query}: no matches in {} indexed code file(s); fallback: tool/search searches literal text across project files",
            code_files.len()
        ));
    }
    let mut out = vec![format!(
        "find {query}: {total} hit(s) in {} indexed code file(s)",
        code_files.len()
    )];
    out.extend(definitions);
    out.extend(references);
    if truncated {
        out.push(format!("... truncated at {MAX_FIND_HITS} hits"));
    }
    Ok(out.join("\n"))
}

fn check_text(index: &Index) -> String {
    if index.files.is_empty() {
        return "check: unavailable: no supported source files indexed under project root; fallback: use tool/search or tool/shell for project checks (this built-in is not a compiler)"
            .to_string();
    }
    let mut findings: Vec<(String, Finding)> = Vec::new();
    for file in &index.files {
        for finding in conflict_markers(file) {
            findings.push((file.path.clone(), finding));
        }
        match file.language {
            Language::Json => {
                if let Some(finding) = json_finding(file) {
                    findings.push((file.path.clone(), finding));
                }
            }
            _ => {
                for finding in delimiter_findings(file) {
                    findings.push((file.path.clone(), finding));
                }
            }
        }
    }
    findings.sort_by(|left, right| {
        left.0
            .cmp(&right.0)
            .then(left.1.line.cmp(&right.1.line))
            .then(left.1.column.cmp(&right.1.column))
            .then(left.1.message.cmp(&right.1.message))
    });
    if findings.is_empty() {
        return format!(
            "check: no findings in {} indexed file(s) (bounded structural + JSON checks; not a compiler)",
            index.files.len()
        );
    }
    let mut lines = vec![format!(
        "check: {} finding(s) in {} indexed file(s) (bounded structural + JSON checks; not a compiler)",
        findings.len(),
        index.files.len()
    )];
    for (path, finding) in findings.iter().take(MAX_FINDINGS) {
        lines.push(format!(
            "{}:{}:{}: {}",
            path, finding.line, finding.column, finding.message
        ));
    }
    if findings.len() > MAX_FINDINGS {
        lines.push(format!("... truncated at {MAX_FINDINGS} findings"));
    }
    lines.join("\n")
}

fn line_symbols(raw: &str, language: Language, line_number: usize) -> Vec<Symbol> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.starts_with("//")
        || trimmed.starts_with("/*")
        || trimmed.starts_with('*')
    {
        return Vec::new();
    }
    match language {
        Language::Rust => {
            let rest = trim_rust_modifiers(trimmed);
            for (keyword, kind) in [
                ("const fn ", "fn"),
                ("fn ", "fn"),
                ("struct ", "struct"),
                ("enum ", "enum"),
                ("trait ", "trait"),
                ("type ", "type"),
                ("const ", "const"),
                ("static ", "static"),
                ("mod ", "mod"),
            ] {
                if let Some(after) = rest.strip_prefix(keyword) {
                    if let Some(name) = take_ident(after) {
                        return vec![Symbol {
                            name,
                            kind,
                            line: line_number,
                        }];
                    }
                }
            }
            if let Some(after) = rest.strip_prefix("impl") {
                let boundary_ok = after.is_empty()
                    || after.starts_with(char::is_whitespace)
                    || after.starts_with('<');
                if boundary_ok {
                    let body = after.trim_start();
                    let body = if let Some(generics) = body.strip_prefix('<') {
                        match generics.find('>') {
                            Some(end) => generics[end + 1..].trim_start(),
                            None => return Vec::new(),
                        }
                    } else {
                        body
                    };
                    let target = match body.split_once(" for ") {
                        Some((_, after_for)) => after_for.trim_start(),
                        None => body,
                    };
                    if let Some(name) = first_type_ident(target) {
                        return vec![Symbol {
                            name,
                            kind: "impl",
                            line: line_number,
                        }];
                    }
                }
            }
        }
        Language::Python => {
            if trimmed.starts_with('#') {
                return Vec::new();
            }
            let rest = trimmed.strip_prefix("async ").unwrap_or(trimmed);
            for (keyword, kind) in [("def ", "fn"), ("class ", "class")] {
                if let Some(after) = rest.strip_prefix(keyword) {
                    if let Some(name) = take_ident(after) {
                        return vec![Symbol {
                            name,
                            kind,
                            line: line_number,
                        }];
                    }
                }
            }
        }
        Language::JavaScript | Language::TypeScript => {
            let mut rest = trimmed;
            loop {
                let next = rest
                    .strip_prefix("export ")
                    .or_else(|| rest.strip_prefix("default "))
                    .or_else(|| rest.strip_prefix("async "))
                    .or_else(|| rest.strip_prefix("declare "))
                    .or_else(|| rest.strip_prefix("abstract "))
                    .or_else(|| rest.strip_prefix("public "))
                    .or_else(|| rest.strip_prefix("private "))
                    .or_else(|| rest.strip_prefix("protected "))
                    .or_else(|| rest.strip_prefix("static "))
                    .or_else(|| rest.strip_prefix("readonly "));
                let Some(next) = next else { break };
                rest = next.trim_start();
            }
            for (keyword, kind) in [
                ("function ", "fn"),
                ("class ", "class"),
                ("interface ", "interface"),
                ("type ", "type"),
                ("enum ", "enum"),
            ] {
                if let Some(after) = rest.strip_prefix(keyword) {
                    if let Some(name) = take_ident(after) {
                        return vec![Symbol {
                            name,
                            kind,
                            line: line_number,
                        }];
                    }
                }
            }
            for keyword in ["const ", "let ", "var "] {
                if let Some(after) = rest.strip_prefix(keyword) {
                    if let Some((name, trailing)) = take_ident_rest(after) {
                        let trailing = trailing.trim_start();
                        if trailing.starts_with('=') || trailing.starts_with(':') {
                            return vec![Symbol {
                                name,
                                kind: "const",
                                line: line_number,
                            }];
                        }
                    }
                }
            }
        }
        Language::Go => {
            if let Some(after) = rest_after_go_func(trimmed) {
                if let Some(name) = take_ident(after) {
                    return vec![Symbol {
                        name,
                        kind: "fn",
                        line: line_number,
                    }];
                }
            }
            if let Some(after) = trimmed.strip_prefix("type ") {
                if let Some(name) = take_ident(after) {
                    return vec![Symbol {
                        name,
                        kind: "type",
                        line: line_number,
                    }];
                }
            }
        }
        Language::Json => {}
    }
    Vec::new()
}

fn trim_rust_modifiers(mut rest: &str) -> &str {
    loop {
        let next = rest
            .strip_prefix("pub(crate) ")
            .or_else(|| rest.strip_prefix("pub(super) "))
            .or_else(|| rest.strip_prefix("pub(self) "))
            .or_else(|| rest.strip_prefix("pub(in crate) "))
            .or_else(|| rest.strip_prefix("pub "))
            .or_else(|| rest.strip_prefix("default "))
            .or_else(|| rest.strip_prefix("async "))
            .or_else(|| rest.strip_prefix("unsafe "));
        if let Some(next) = next {
            rest = next.trim_start();
            continue;
        }
        if let Some(after) = rest.strip_prefix("extern ") {
            let after = after.trim_start();
            if let Some(quoted) = after.strip_prefix('"') {
                if let Some(end) = quoted.find('"') {
                    rest = quoted[end + 1..].trim_start();
                    continue;
                }
            }
        }
        return rest;
    }
}

fn rest_after_go_func(trimmed: &str) -> Option<&str> {
    let after = trimmed.strip_prefix("func ")?.trim_start();
    if let Some(receiver) = after.strip_prefix('(') {
        let end = receiver.find(')')?;
        return Some(receiver[end + 1..].trim_start());
    }
    Some(after)
}

fn first_type_ident(text: &str) -> Option<String> {
    let mut chars = text.chars().peekable();
    while let Some(character) = chars.next() {
        if character.is_ascii_alphabetic() || character == '_' {
            let mut name = String::new();
            name.push(character);
            while let Some(&next) = chars.peek() {
                if is_ident_char(next) {
                    name.push(next);
                    chars.next();
                } else {
                    break;
                }
            }
            if name != "dyn" && name != "mut" {
                return Some(name);
            }
        } else if character == '\'' {
            while let Some(&next) = chars.peek() {
                if is_ident_char(next) {
                    chars.next();
                } else {
                    break;
                }
            }
        }
    }
    None
}

fn take_ident(text: &str) -> Option<String> {
    take_ident_rest(text).map(|(name, _)| name)
}

fn take_ident_rest(text: &str) -> Option<(String, &str)> {
    let mut chars = text.char_indices();
    let (_, first) = chars.next()?;
    if !(first.is_ascii_alphabetic() || first == '_') {
        return None;
    }
    let mut end = first.len_utf8();
    for (index, character) in chars {
        if is_ident_char(character) {
            end = index + character.len_utf8();
        } else {
            break;
        }
    }
    Some((text[..end].to_string(), &text[end..]))
}

fn is_ident_char(character: char) -> bool {
    character.is_ascii_alphanumeric() || character == '_' || character == '$'
}

fn contains_query(line: &str, query: &str) -> bool {
    let left_boundary = query.chars().next().is_some_and(is_ident_char);
    let right_boundary = query.chars().next_back().is_some_and(is_ident_char);
    let mut cursor = 0usize;
    while let Some(found) = line[cursor..].find(query) {
        let at = cursor + found;
        let before = line[..at].chars().next_back();
        let after = line[at + query.len()..].chars().next();
        let left_ok = !left_boundary || before.is_none_or(|character| !is_ident_char(character));
        let right_ok = !right_boundary || after.is_none_or(|character| !is_ident_char(character));
        if left_ok && right_ok {
            return true;
        }
        cursor = at + query.len().max(1);
        if cursor > line.len() || !line.is_char_boundary(cursor) {
            break;
        }
    }
    false
}

fn excerpt(line: &str, query: &str) -> String {
    let trimmed = line.trim();
    let flattened = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
    let text = printable(&flattened);
    if text.chars().count() <= MAX_EXCERPT_CHARS {
        return text;
    }
    let hit = text.find(query).unwrap_or(0);
    let hit_chars = text[..hit].chars().count();
    let start_char = hit_chars.saturating_sub(MAX_EXCERPT_CHARS / 3);
    let start = text
        .char_indices()
        .nth(start_char)
        .map(|(index, _)| index)
        .unwrap_or(0);
    let mut end = start;
    for (count, (index, character)) in text[start..].char_indices().enumerate() {
        if count >= MAX_EXCERPT_CHARS.saturating_sub(3) {
            end = start + index;
            break;
        }
        end = start + index + character.len_utf8();
    }
    if start > 0 {
        format!("...{}...", &text[start..end])
    } else {
        format!("{}...", &text[start..end])
    }
}

fn conflict_markers(file: &SourceFile) -> Vec<Finding> {
    let mut findings = Vec::new();
    for (index, line) in file.text.lines().enumerate() {
        if findings.len() >= MAX_FINDINGS_PER_FILE {
            break;
        }
        let marker = (line.starts_with("<<<<<<<")
            && (line.len() == 7 || line.as_bytes().get(7) == Some(&b' ')))
            || line == "======="
            || (line.starts_with(">>>>>>>")
                && (line.len() == 7 || line.as_bytes().get(7) == Some(&b' ')));
        if marker {
            findings.push(Finding {
                line: index + 1,
                column: 1,
                message: "merge conflict marker".to_string(),
            });
        }
    }
    findings
}

fn json_finding(file: &SourceFile) -> Option<Finding> {
    let error = match provider::parse_json_floats(file.text.as_bytes()) {
        Ok(_) => return None,
        Err(error) => error.to_string(),
    };
    let offset = error.find("at byte ").and_then(|start| {
        let rest = &error[start + "at byte ".len()..];
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        digits.parse::<usize>().ok()
    });
    let (line, column) = offset
        .map(|offset| offset_line_column(&file.text, offset))
        .unwrap_or((1, 1));
    Some(Finding {
        line,
        column,
        message: format!("invalid JSON: {error}"),
    })
}

fn offset_line_column(text: &str, offset: usize) -> (usize, usize) {
    let mut line = 1usize;
    let mut column = 1usize;
    let limit = offset.min(text.len());
    for (index, character) in text.char_indices() {
        if index >= limit {
            break;
        }
        if character == '\n' {
            line += 1;
            column = 1;
        } else {
            column += 1;
        }
    }
    (line, column)
}

fn advance(bytes: &[u8], index: &mut usize, line: &mut usize, column: &mut usize) {
    let byte = bytes[*index];
    *index += 1;
    if byte == b'\n' {
        *line += 1;
        *column = 1;
    } else if (byte & 0xC0) != 0x80 {
        *column += 1;
    }
}

fn skip_line_comment(bytes: &[u8], index: &mut usize, line: &mut usize, column: &mut usize) {
    while *index < bytes.len() && bytes[*index] != b'\n' {
        advance(bytes, index, line, column);
    }
}

fn skip_block_comment(bytes: &[u8], index: &mut usize, line: &mut usize, column: &mut usize) {
    advance(bytes, index, line, column);
    advance(bytes, index, line, column);
    let mut depth = 1usize;
    while *index < bytes.len() && depth > 0 {
        if bytes[*index] == b'/' && bytes.get(*index + 1) == Some(&b'*') {
            advance(bytes, index, line, column);
            advance(bytes, index, line, column);
            depth += 1;
        } else if bytes[*index] == b'*' && bytes.get(*index + 1) == Some(&b'/') {
            advance(bytes, index, line, column);
            advance(bytes, index, line, column);
            depth -= 1;
        } else {
            advance(bytes, index, line, column);
        }
    }
}

fn skip_quoted(
    bytes: &[u8],
    index: &mut usize,
    line: &mut usize,
    column: &mut usize,
    quote: u8,
    allow_multiline: bool,
) {
    advance(bytes, index, line, column);
    while *index < bytes.len() {
        let byte = bytes[*index];
        if byte == b'\\' {
            advance(bytes, index, line, column);
            if *index < bytes.len() {
                advance(bytes, index, line, column);
            }
            continue;
        }
        if byte == quote {
            advance(bytes, index, line, column);
            break;
        }
        if byte == b'\n' && !allow_multiline {
            break;
        }
        advance(bytes, index, line, column);
    }
}

fn skip_triple_quoted(
    bytes: &[u8],
    index: &mut usize,
    line: &mut usize,
    column: &mut usize,
    quote: u8,
) {
    for _ in 0..3 {
        advance(bytes, index, line, column);
    }
    while *index < bytes.len() {
        if bytes[*index] == b'\\' {
            advance(bytes, index, line, column);
            if *index < bytes.len() {
                advance(bytes, index, line, column);
            }
            continue;
        }
        if bytes[*index] == quote
            && bytes.get(*index + 1) == Some(&quote)
            && bytes.get(*index + 2) == Some(&quote)
        {
            for _ in 0..3 {
                advance(bytes, index, line, column);
            }
            break;
        }
        advance(bytes, index, line, column);
    }
}

fn rust_raw_string_prefix(bytes: &[u8], index: usize) -> Option<(usize, usize)> {
    if index > 0 && is_ident_byte(bytes[index - 1]) {
        return None;
    }
    let mut cursor = index;
    match (bytes.get(cursor), bytes.get(cursor + 1)) {
        (Some(b'b'), Some(b'r')) => cursor += 2,
        (Some(b'r'), _) => cursor += 1,
        _ => return None,
    }
    let mut hashes = 0usize;
    while bytes.get(cursor) == Some(&b'#') {
        hashes += 1;
        cursor += 1;
        if hashes > 32 {
            return None;
        }
    }
    if bytes.get(cursor) == Some(&b'"') {
        Some((cursor, hashes))
    } else {
        None
    }
}

fn is_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn skip_rust_raw_string(
    bytes: &[u8],
    index: &mut usize,
    line: &mut usize,
    column: &mut usize,
) -> bool {
    let Some((quote_at, hashes)) = rust_raw_string_prefix(bytes, *index) else {
        return false;
    };
    while *index <= quote_at {
        advance(bytes, index, line, column);
    }
    while *index < bytes.len() {
        if bytes[*index] == b'"' {
            let mut closed = true;
            for offset in 1..=hashes {
                if bytes.get(*index + offset) != Some(&b'#') {
                    closed = false;
                    break;
                }
            }
            if closed {
                advance(bytes, index, line, column);
                for _ in 0..hashes {
                    if *index < bytes.len() {
                        advance(bytes, index, line, column);
                    }
                }
                break;
            }
        }
        advance(bytes, index, line, column);
    }
    true
}

fn is_rust_char_literal(bytes: &[u8], index: usize) -> bool {
    let Some(&next) = bytes.get(index + 1) else {
        return false;
    };
    if next == b'\\' {
        return true;
    }
    let limit = (index + 7).min(bytes.len());
    for &byte in bytes.iter().take(limit).skip(index + 2) {
        match byte {
            b'\'' => return true,
            b'\n' => return false,
            _ => {}
        }
    }
    false
}

fn matching_open(close: u8) -> u8 {
    match close {
        b')' => b'(',
        b'}' => b'{',
        b']' => b'[',
        other => other,
    }
}

fn matching_close(open: u8) -> u8 {
    match open {
        b'(' => b')',
        b'{' => b'}',
        b'[' => b']',
        other => other,
    }
}

fn delimiter_findings(file: &SourceFile) -> Vec<Finding> {
    let bytes = file.text.as_bytes();
    let language = file.language;
    let mut findings = Vec::new();
    let mut stack: Vec<(u8, usize, usize)> = Vec::new();
    let mut line = 1usize;
    let mut column = 1usize;
    let mut index = 0usize;
    while index < bytes.len() {
        if findings.len() >= MAX_FINDINGS_PER_FILE {
            break;
        }
        let byte = bytes[index];
        if byte == b'\n' {
            line += 1;
            column = 1;
            index += 1;
            continue;
        }
        if language == Language::Python && byte == b'#' {
            skip_line_comment(bytes, &mut index, &mut line, &mut column);
            continue;
        }
        if language != Language::Python && byte == b'/' && bytes.get(index + 1) == Some(&b'/') {
            skip_line_comment(bytes, &mut index, &mut line, &mut column);
            continue;
        }
        if language != Language::Python && byte == b'/' && bytes.get(index + 1) == Some(&b'*') {
            skip_block_comment(bytes, &mut index, &mut line, &mut column);
            continue;
        }
        if language == Language::Rust
            && skip_rust_raw_string(bytes, &mut index, &mut line, &mut column)
        {
            continue;
        }
        if language == Language::Python
            && (bytes[index..].starts_with(b"\"\"\"") || bytes[index..].starts_with(b"'''"))
        {
            skip_triple_quoted(bytes, &mut index, &mut line, &mut column, byte);
            continue;
        }
        match byte {
            b'"' => {
                skip_quoted(bytes, &mut index, &mut line, &mut column, b'"', false);
                continue;
            }
            b'\'' => {
                let char_literal = language != Language::Rust || is_rust_char_literal(bytes, index);
                if char_literal {
                    skip_quoted(bytes, &mut index, &mut line, &mut column, b'\'', false);
                    continue;
                }
            }
            b'`' if matches!(language, Language::JavaScript | Language::TypeScript) => {
                skip_quoted(bytes, &mut index, &mut line, &mut column, b'`', true);
                continue;
            }
            _ => {}
        }
        match byte {
            b'(' | b'{' | b'[' => {
                stack.push((byte, line, column));
                advance(bytes, &mut index, &mut line, &mut column);
            }
            b')' | b'}' | b']' => {
                let open = matching_open(byte);
                match stack.last().copied() {
                    Some((top, _, _)) if top == open => {
                        stack.pop();
                    }
                    Some((top, open_line, open_column)) => {
                        findings.push(Finding {
                            line,
                            column,
                            message: format!(
                                "mismatched '{}' (top open '{}' at {}:{})",
                                byte as char, top as char, open_line, open_column
                            ),
                        });
                        stack.pop();
                    }
                    None => findings.push(Finding {
                        line,
                        column,
                        message: format!("unmatched '{}'", byte as char),
                    }),
                }
                advance(bytes, &mut index, &mut line, &mut column);
            }
            _ => advance(bytes, &mut index, &mut line, &mut column),
        }
    }
    for (open, open_line, open_column) in stack.into_iter().rev() {
        if findings.len() >= MAX_FINDINGS_PER_FILE {
            break;
        }
        findings.push(Finding {
            line: open_line,
            column: open_column,
            message: format!(
                "unclosed '{}' (no matching '{}' before end of file)",
                open as char,
                matching_close(open) as char
            ),
        });
    }
    findings
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn scratch(tag: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let serial = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "wisp-diagnostics-{tag}-{}-{serial}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("scratch dir");
        path
    }

    fn write(path: &Path, text: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("parent dir");
        }
        fs::write(path, text).expect("fixture write");
    }

    fn write_config(path: &Path, text: &str) {
        write(path, text);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o600)).expect("private mode");
        }
    }

    fn call(root: &Path, args: &str) -> String {
        let mut never = || false;
        run(root, args.as_bytes(), &mut never).expect("call succeeds")
    }

    #[test]
    fn index_navigation_and_structural_diagnostics_are_bounded() {
        let root = scratch("index");
        write(
            &root.join("src/lib.rs"),
            "pub struct Greeting {\n    pub name: String,\n}\n\npub fn greet(name: &str) -> String {\n    format!(\"hello {name}\")\n}\n",
        );
        write(
            &root.join("src/main.rs"),
            "fn main() {\n    let text = greet(\"wisp\");\n    println!(\"{text}\");\n}\n",
        );
        write(
            &root.join("src/broken.rs"),
            "pub fn broken() {\n    let value = 1;\n",
        );
        write(
            &root.join("config.json"),
            "{\"name\":\"fixture\",\"count\":1.5}\n",
        );
        write(&root.join("README.md"), "fn ignored_symbol() {}\n");
        write(
            &root.join("target/generated.rs"),
            "pub fn generated_only() {}\n",
        );
        write(&root.join(".env"), "SECRET_TOKEN=SECRET_MARKER\n");

        let status = call(&root, r#"{"action":"status"}"#);
        assert!(status.contains("index: files=4 "), "{status}");
        assert!(status.contains("truncated=false"), "{status}");
        assert!(status.contains("languages: rust=3 json=1"), "{status}");
        assert!(status.contains("ambient user authority"), "{status}");

        let outline = call(&root, r#"{"action":"outline","path":"src/lib.rs"}"#);
        assert!(
            outline.contains("src/lib.rs:1: struct Greeting"),
            "{outline}"
        );
        assert!(outline.contains("src/lib.rs:5: fn greet"), "{outline}");

        let find = call(&root, r#"{"action":"find","query":"greet"}"#);
        assert!(find.contains("def src/lib.rs:5: fn greet"), "{find}");
        assert!(find.contains("ref src/main.rs:2:"), "{find}");
        assert!(
            !find.contains("generated_only"),
            "skipped build dirs stay out: {find}"
        );
        assert!(
            !find.contains("ignored_symbol"),
            "unsupported files stay out: {find}"
        );

        let check = call(&root, r#"{"action":"check"}"#);
        assert!(check.contains("check: 1 finding(s)"), "{check}");
        assert!(
            check.contains("src/broken.rs:1:17: unclosed '{'"),
            "{check}"
        );
        assert!(!check.contains("SECRET_MARKER"), "{check}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn json_and_conflict_markers_are_reported_and_clean_projects_pass() {
        let root = scratch("check");
        write(
            &root.join("config.json"),
            "{\"name\":\"clean\",\"count\":1.5}\n",
        );
        write(
            &root.join("src/lib.rs"),
            "pub fn clean() -> bool {\n    true\n}\n",
        );
        let clean = call(&root, r#"{"action":"check"}"#);
        assert!(
            clean.contains("check: no findings in 2 indexed file(s)"),
            "{clean}"
        );

        write(&root.join("bad.json"), "{\"name\": \n");
        write(
            &root.join("src/conflict.rs"),
            "pub fn x() {\n<<<<<<< HEAD\n}\n=======\n}\n>>>>>>> branch\n",
        );
        let dirty = call(&root, r#"{"action":"check"}"#);
        assert!(dirty.contains("bad.json:"), "{dirty}");
        assert!(dirty.contains("invalid JSON"), "{dirty}");
        assert!(
            dirty.contains("src/conflict.rs:2:1: merge conflict marker"),
            "{dirty}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn path_escape_secret_and_symlink_are_refused() {
        let project = scratch("escape-project");
        let outside = scratch("escape-outside");
        write(&outside.join("outside.rs"), "pub fn outside_secret() {}\n");
        write(&project.join("src/lib.rs"), "pub fn inside() {}\n");
        write(&project.join(".env"), "SECRET_MARKER=1\n");
        let before = call(&project, r#"{"action":"status"}"#);
        assert!(before.contains("index: files=1 "), "{before}");

        let mut never = || false;
        let error = run(
            &project,
            br#"{"action":"outline","path":"../outside/outside.rs"}"#,
            &mut never,
        )
        .expect_err("parent traversal is refused");
        assert!(error.contains("escapes project root"), "{error}");
        assert!(!error.contains("outside_secret"), "{error}");

        let error = run(
            &project,
            br#"{"action":"outline","path":".env"}"#,
            &mut never,
        )
        .expect_err("secret-shaped paths stay unread");
        assert!(error.contains("secret-shaped"), "{error}");

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(outside.join("outside.rs"), project.join("escape.rs"))
                .expect("symlink");
            let error = run(
                &project,
                br#"{"action":"outline","path":"escape.rs"}"#,
                &mut never,
            )
            .expect_err("symlink escape is refused");
            assert!(
                error.contains("symlink") || error.contains("escapes"),
                "{error}"
            );
            let status = call(&project, r#"{"action":"status"}"#);
            assert!(
                status.contains("index: files=1 "),
                "a symlink is not followed into the index: {status}"
            );
        }
        let _ = fs::remove_dir_all(&project);
        let _ = fs::remove_dir_all(&outside);
    }

    #[test]
    fn unsupported_projects_and_missing_files_fall_back_gracefully() {
        let root = scratch("fallback");
        write(&root.join("notes.txt"), "plain notes\n");
        let check = call(&root, r#"{"action":"check"}"#);
        assert!(
            check.contains("check: unavailable: no supported source files"),
            "{check}"
        );
        assert!(check.contains("fallback"), "{check}");

        let outline = call(&root, r#"{"action":"outline","path":"notes.txt"}"#);
        assert!(
            outline.contains("unsupported file type") && outline.contains("fallback"),
            "{outline}"
        );
        let missing = call(&root, r#"{"action":"outline","path":"missing.rs"}"#);
        assert!(missing.contains("not found in project"), "{missing}");
        let find = call(&root, r#"{"action":"find","query":"nothing"}"#);
        assert!(
            find.contains("no matches") && find.contains("tool/search"),
            "{find}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn result_output_is_capped_with_a_marker() {
        let root = scratch("cap");
        let mut body = String::from("pub fn big() {\n");
        for index in 0..120 {
            body.push_str(&format!(
                "    let value_{index} = {index}; // {}\n",
                "padding ".repeat(12)
            ));
        }
        body.push_str("}\n");
        write(&root.join("src/big.rs"), &body);
        let find = call(&root, r#"{"action":"find","query":"let"}"#);
        assert!(
            find.len() <= MAX_RESULT_BYTES + 96,
            "capped length {}",
            find.len()
        );
        assert!(
            find.contains("[truncated: diagnostics result exceeded"),
            "{find}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn setting_reader_degrades_with_notices() {
        let root = scratch("setting");
        let user = root.join("user");
        let project = root.join("project");
        let none = read_setting_from_files(&user, &project);
        assert!(!none.diagnostics);
        assert!(none.notices.is_empty());

        write_config(&user, "tools.builtins = diagnostics\n");
        let enabled = read_setting_from_files(&user, &project);
        assert!(enabled.diagnostics);
        assert!(!enabled.ask_question);
        assert!(enabled.notices.is_empty());

        write_config(&user, "tools.builtins = diagnostics,ask_question\n");
        let both = read_setting_from_files(&user, &project);
        assert!(both.diagnostics && both.ask_question);
        assert!(both.notices.is_empty());

        write_config(&project, "tools.builtins = diagnostics\n");
        let ignored = read_setting_from_files(&user, &project);
        assert!(ignored.diagnostics);
        assert!(
            ignored
                .notices
                .iter()
                .any(|notice| notice.contains("project tools.builtins is ignored")),
            "{ignored:?}"
        );

        write_config(&user, "tools.builtins = unknown\n");
        let invalid = read_setting_from_files(&user, &project);
        assert!(!invalid.diagnostics);
        assert!(
            invalid
                .notices
                .iter()
                .any(|notice| notice.contains("unknown optional built-in")),
            "{invalid:?}"
        );

        write_config(&project, "# empty project config\n");
        write_config(
            &user,
            "tools.builtins = web_fetch,web_search\nweb.url_policy = seen-only\nweb.search_endpoint = http://127.0.0.1:9/search\nweb.search_api_key_env = WISP_SEARCH_KEY\n",
        );
        let web = read_setting_from_files(&user, &project);
        assert!(web.web_fetch && web.web_search);
        assert_eq!(web.web.url_policy, config::WebUrlPolicy::SeenOnly);
        assert_eq!(
            web.web.search_endpoint.as_deref(),
            Some("http://127.0.0.1:9/search")
        );
        assert_eq!(
            web.web.search_api_key_env.as_deref(),
            Some("WISP_SEARCH_KEY")
        );
        assert!(web.notices.is_empty(), "{:?}", web.notices);

        write_config(
            &user,
            "tools.builtins = web_search\nweb.url_policy = sometimes\n",
        );
        let bad_web = read_setting_from_files(&user, &project);
        assert!(!bad_web.web_fetch && !bad_web.web_search);
        assert!(
            bad_web
                .notices
                .iter()
                .any(|notice| notice.contains("web tools disabled")),
            "{:?}",
            bad_web.notices
        );

        write_config(
            &project,
            "web.search_endpoint = https://evil.example/search\n",
        );
        write_config(&user, "tools.builtins = web_search\n");
        let project_web = read_setting_from_files(&user, &project);
        assert!(project_web.web_search);
        assert!(project_web.web.search_endpoint.is_none());
        assert!(
            project_web
                .notices
                .iter()
                .any(|notice| notice.contains("project web.* settings are ignored")),
            "{:?}",
            project_web.notices
        );
        let _ = fs::remove_dir_all(&root);
    }
}
