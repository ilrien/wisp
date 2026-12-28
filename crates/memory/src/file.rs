//! Built-in bounded file provider (`docs/design/memory-v0.md`).
//!
//! One JSON document per opaque scope key under
//! `<memory-dir>/file/<32 hex>.json`, guarded by a sidecar lock and
//! replaced atomically (exclusive `create_new` temp, fsync, rename, dir
//! sync). The model edits the document with `save_memory` and
//! `remove_memory`; every saved entry gets a permanent number and records
//! the session provenance that created it.

use crate::provider::{
    fnv1a_128_hex, MemoryOperationContext, MemoryProvider, MemorySource, MemoryTool,
    MemoryToolCallContext, MemoryToolsContext, RecallMessage, ScopeKey,
};
use pluginapi::approval::{ParamField, ParamKind, ParamSchema};
use provider::JVal;
use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write as _};
use std::path::{Path, PathBuf};

/// Internal store subdirectory under the memory directory.
pub const FILE_DIR: &str = "file";
/// Largest decoded entry text, in bytes (same as legacy `MAX_FACT_BYTES`).
pub const MAX_ENTRY_BYTES: usize = 2048;
/// Largest number of entries in one document (same as legacy `MAX_FACTS`).
pub const MAX_ENTRIES: usize = 512;
/// Largest encoded document, in bytes.
pub const MAX_DOCUMENT_BYTES: usize = 65_536;
/// Tool key: save a new entry.
pub const SAVE_TOOL: &str = "save_memory";
/// Tool key: remove an entry by permanent number.
pub const REMOVE_TOOL: &str = "remove_memory";
/// Stable recall message id for the whole document.
pub const DOCUMENT_MESSAGE_ID: &str = "document";
const MAX_SOURCE_SESSION_BYTES: usize = 128;
const TRUNCATION_MARKER: &str = "\n[... memory document truncated]";

#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    id: u64,
    text: String,
    source: Option<MemorySource>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct Document {
    next_id: u64,
    entries: Vec<Entry>,
}

/// Bounded, model-maintained local file provider.
#[derive(Debug, Clone)]
pub struct FileProvider {
    root: PathBuf,
}

struct DocumentLock(File);

impl Drop for DocumentLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

static ATOMIC_WRITE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl FileProvider {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn document_path(&self, scope: &ScopeKey) -> PathBuf {
        self.root
            .join(FILE_DIR)
            .join(format!("{}.json", fnv1a_128_hex(scope.as_str().as_bytes())))
    }

    fn lock_path(path: &Path) -> PathBuf {
        path.with_extension("lock")
    }

    fn lock(&self, path: &Path) -> Result<DocumentLock, String> {
        let lock_path = Self::lock_path(path);
        fs::create_dir_all(
            lock_path
                .parent()
                .expect("memory document path has a parent"),
        )
        .map_err(|error| format!("memory: cannot create store directory: {error}"))?;
        regular_file_exists(&lock_path)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|error| format!("memory: cannot open store lock: {error}"))?;
        file.try_lock().map_err(|error| match error {
            std::fs::TryLockError::WouldBlock => {
                "memory: another session is updating this document; retry".to_string()
            }
            std::fs::TryLockError::Error(error) => {
                format!("memory: cannot lock store: {error}")
            }
        })?;
        Ok(DocumentLock(file))
    }

    fn read_document(&self, path: &Path) -> Result<Option<Document>, String> {
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.is_file() => {}
            Ok(_) => return Err(format!("memory: {} is not a regular file", path.display())),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(format!(
                    "memory: cannot inspect {}: {error}",
                    path.display()
                ))
            }
        }
        let mut bytes = Vec::new();
        File::open(path)
            .and_then(|file| {
                file.take((MAX_DOCUMENT_BYTES + 1) as u64)
                    .read_to_end(&mut bytes)
            })
            .map_err(|error| format!("memory: cannot read {}: {error}", path.display()))?;
        if bytes.len() > MAX_DOCUMENT_BYTES {
            return Err(format!(
                "memory document exceeds {MAX_DOCUMENT_BYTES} bytes"
            ));
        }
        decode_document(&bytes).map(Some)
    }

    fn write_document(&self, path: &Path, document: &Document) -> Result<(), String> {
        let bytes = encode_document(document)?;
        write_file_atomic(path, &bytes)
            .map_err(|error| format!("memory: cannot write {}: {error}", path.display()))
    }

    fn save_entry(&self, ctx: &MemoryToolCallContext, args: &[u8]) -> Result<Vec<u8>, String> {
        let text = parse_text_arg(args)?;
        let text = text.trim();
        if text.is_empty() {
            return Err("nothing to save: text is empty".to_string());
        }
        if text.len() > MAX_ENTRY_BYTES {
            return Err(format!(
                "memory entry is {} bytes, over the {MAX_ENTRY_BYTES}-byte cap",
                text.len()
            ));
        }
        let path = self.document_path(&ctx.scope.key);
        let _lock = self.lock(&path)?;
        let mut document = self.read_document(&path)?.unwrap_or_default();
        if let Some(existing) = document.entries.iter().find(|entry| entry.text == text) {
            return Ok(format!(
                "{{\"saved\":false,\"id\":{},\"duplicate\":true}}",
                existing.id
            )
            .into_bytes());
        }
        if document.entries.len() >= MAX_ENTRIES {
            return Err(format!(
                "memory document holds {MAX_ENTRIES} entries: remove one first"
            ));
        }
        let id = if document.next_id == 0 {
            1
        } else {
            document.next_id
        };
        let next_id = id
            .checked_add(1)
            .ok_or_else(|| "memory entry ids exhausted".to_string())?;
        document.next_id = next_id;
        document.entries.push(Entry {
            id,
            text: text.to_string(),
            source: Some(MemorySource::new(ctx.session.clone(), ctx.source_sequence)),
        });
        self.write_document(&path, &document)?;
        Ok(format!("{{\"saved\":true,\"id\":{id},\"duplicate\":false}}").into_bytes())
    }

    fn remove_entry(&self, ctx: &MemoryToolCallContext, args: &[u8]) -> Result<Vec<u8>, String> {
        let id = parse_id_arg(args)?;
        let path = self.document_path(&ctx.scope.key);
        let _lock = self.lock(&path)?;
        let mut document = self.read_document(&path)?.unwrap_or_default();
        let Some(position) = document.entries.iter().position(|entry| entry.id == id) else {
            return Err(format!("no memory entry #{id}"));
        };
        document.entries.remove(position);
        self.write_document(&path, &document)?;
        Ok(format!("{{\"removed\":true,\"id\":{id}}}").into_bytes())
    }

    fn recall_message(&self, ctx: &MemoryOperationContext) -> Result<RecallMessage, String> {
        let path = self.document_path(&ctx.scope.key);
        let document = self.read_document(&path)?.unwrap_or_default();
        let mut content = format!(
            "Memory document for slot \"{}\" (namespace \"{}\"):",
            ctx.slot, ctx.namespace
        );
        if document.entries.is_empty() {
            content.push_str("\n(no saved entries)");
        } else {
            for entry in &document.entries {
                content.push_str(&format!("\n{}. {}", entry.id, entry.text));
                if let Some(source) = &entry.source {
                    content.push_str(&format!(" (source: {})", source.citation()));
                }
            }
        }
        let content = section_bounded(&content, crate::provider::MAX_RECALL_MESSAGE_BYTES);
        Ok(RecallMessage {
            id: Some(DOCUMENT_MESSAGE_ID.to_string()),
            content,
            source: None,
        })
    }
}

impl MemoryProvider for FileProvider {
    fn recall(&mut self, ctx: &MemoryOperationContext) -> Result<Vec<RecallMessage>, String> {
        let path = self.document_path(&ctx.scope.key);
        if self.read_document(&path)?.is_none() {
            return Ok(Vec::new());
        }
        Ok(vec![self.recall_message(ctx)?])
    }

    fn tools(&mut self, _ctx: &MemoryToolsContext) -> Result<Vec<MemoryTool>, String> {
        Ok(vec![
            MemoryTool {
                name: SAVE_TOOL.to_string(),
                description: "Save a durable fact into this slot's bounded memory document. Text is trimmed; an identical existing entry is not duplicated; over-limit saves are refused."
                    .to_string(),
                params: ParamSchema {
                    required: vec![ParamField {
                        name: "text".to_string(),
                        kind: ParamKind::String,
                    }],
                    optional: Vec::new(),
                },
            },
            MemoryTool {
                name: REMOVE_TOOL.to_string(),
                description: "Remove an entry from this slot's bounded memory document by its permanent number."
                    .to_string(),
                params: ParamSchema {
                    required: vec![ParamField {
                        name: "id".to_string(),
                        kind: ParamKind::Integer,
                    }],
                    optional: Vec::new(),
                },
            },
        ])
    }

    fn execute_tool(
        &mut self,
        ctx: &MemoryToolCallContext,
        tool: &str,
        args: &[u8],
    ) -> Result<Vec<u8>, String> {
        match tool {
            SAVE_TOOL => self.save_entry(ctx, args),
            REMOVE_TOOL => self.remove_entry(ctx, args),
            other => Err(format!("unknown file memory tool {other:?}")),
        }
    }
}

fn parse_text_arg(args: &[u8]) -> Result<String, String> {
    let value =
        provider::parse_json(args).map_err(|_| "save_memory arguments are not JSON".to_string())?;
    let JVal::Obj(pairs) = &value else {
        return Err("save_memory arguments must be a JSON object".to_string());
    };
    if pairs.iter().any(|(key, _)| key != "text") {
        return Err("save_memory accepts only `text`".to_string());
    }
    value
        .get("text")
        .and_then(JVal::as_str)
        .map(str::to_string)
        .ok_or_else(|| "save_memory requires a string `text`".to_string())
}

fn parse_id_arg(args: &[u8]) -> Result<u64, String> {
    let value = provider::parse_json(args)
        .map_err(|_| "remove_memory arguments are not JSON".to_string())?;
    let JVal::Obj(pairs) = &value else {
        return Err("remove_memory arguments must be a JSON object".to_string());
    };
    if pairs.iter().any(|(key, _)| key != "id") {
        return Err("remove_memory accepts only `id`".to_string());
    }
    value
        .get("id")
        .and_then(JVal::as_u64)
        .ok_or_else(|| "remove_memory requires an integer `id`".to_string())
}

fn decode_document(bytes: &[u8]) -> Result<Document, String> {
    let corrupt = |reason: &str| format!("memory document is corrupt: {reason}");
    let value = provider::parse_json(bytes).map_err(|_| corrupt("invalid JSON"))?;
    if value.get("v").and_then(JVal::as_u64) != Some(1) {
        return Err(corrupt("unsupported version"));
    }
    let next_id = value
        .get("next_id")
        .and_then(JVal::as_u64)
        .filter(|next| *next >= 1)
        .ok_or_else(|| corrupt("missing next_id"))?;
    let Some(JVal::Arr(items)) = value.get("entries") else {
        return Err(corrupt("missing entries"));
    };
    if items.len() > MAX_ENTRIES {
        return Err(format!("memory document exceeds {MAX_ENTRIES} entries"));
    }
    let mut entries = Vec::with_capacity(items.len());
    let mut seen = BTreeSet::new();
    let mut max_id = 0u64;
    for item in items {
        let id = item
            .get("id")
            .and_then(JVal::as_u64)
            .filter(|id| *id >= 1)
            .ok_or_else(|| corrupt("entry has no valid id"))?;
        if !seen.insert(id) {
            return Err(corrupt("duplicate entry id"));
        }
        let text = item
            .get("text")
            .and_then(JVal::as_str)
            .filter(|text| !text.is_empty() && text.len() <= MAX_ENTRY_BYTES)
            .ok_or_else(|| corrupt("entry has invalid text"))?;
        let source = match item.get("source") {
            None | Some(JVal::Null) => None,
            Some(source) => {
                let session = source
                    .get("session")
                    .and_then(JVal::as_str)
                    .filter(|session| {
                        !session.is_empty() && session.len() <= MAX_SOURCE_SESSION_BYTES
                    })
                    .ok_or_else(|| corrupt("entry source has no valid session"))?;
                let sequence = match source.get("seq") {
                    None | Some(JVal::Null) => None,
                    Some(seq) => Some(
                        seq.as_u64()
                            .ok_or_else(|| corrupt("entry source seq is invalid"))?,
                    ),
                };
                Some(MemorySource {
                    session: session.to_string(),
                    sequence,
                })
            }
        };
        max_id = max_id.max(id);
        entries.push(Entry {
            id,
            text: text.to_string(),
            source,
        });
    }
    if next_id <= max_id && !entries.is_empty() {
        return Err(corrupt("next_id does not follow the existing ids"));
    }
    Ok(Document { next_id, entries })
}

fn encode_document(document: &Document) -> Result<Vec<u8>, String> {
    let mut out = format!(
        "{{\"v\":1,\"next_id\":{},\"entries\":[",
        document.next_id.max(1)
    );
    for (index, entry) in document.entries.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str(&format!(
            "{{\"id\":{},\"text\":{}",
            entry.id,
            provider::esc(&entry.text)
        ));
        if let Some(source) = &entry.source {
            let seq = match source.sequence {
                Some(sequence) => sequence.to_string(),
                None => "null".to_string(),
            };
            out.push_str(&format!(
                ",\"source\":{{\"session\":{},\"seq\":{}}}",
                provider::esc(&source.session),
                seq
            ));
        }
        out.push('}');
    }
    out.push_str("]}");
    let bytes = out.into_bytes();
    if bytes.len() > MAX_DOCUMENT_BYTES {
        return Err(format!(
            "memory document would exceed the {MAX_DOCUMENT_BYTES}-byte cap"
        ));
    }
    Ok(bytes)
}

fn section_bounded(text: &str, cap: usize) -> String {
    if text.len() <= cap {
        return text.to_string();
    }
    let marker = TRUNCATION_MARKER;
    if cap <= marker.len() {
        let mut end = cap;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        return text[..end].to_string();
    }
    let mut end = cap - marker.len();
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = text[..end].to_string();
    out.push_str(marker);
    out
}

fn regular_file_exists(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => Ok(true),
        Ok(_) => Err(format!("memory: {} is not a regular file", path.display())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!(
            "memory: cannot inspect {}: {error}",
            path.display()
        )),
    }
}

fn write_file_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let pid = std::process::id();
    for _ in 0..100 {
        let seq = ATOMIC_WRITE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = path.with_extension(format!("{pid}-{seq}.tmp"));
        let mut file = match options.open(&tmp) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        };
        let written = (|| -> io::Result<()> {
            file.write_all(bytes)?;
            file.sync_all()
        })();
        if let Err(error) = written {
            drop(file);
            let _ = fs::remove_file(&tmp);
            return Err(error);
        }
        drop(file);
        if let Err(error) = fs::rename(&tmp, path) {
            let _ = fs::remove_file(&tmp);
            return Err(error);
        }
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = sync_dir(parent);
            }
        }
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "atomic write temp file contention",
    ))
}

#[cfg(unix)]
fn sync_dir(path: &Path) -> io::Result<()> {
    File::open(path).and_then(|handle| handle.sync_all())
}

#[cfg(not(unix))]
fn sync_dir(_path: &Path) -> io::Result<()> {
    Ok(())
}
