//! Tool result shaping helpers (EVE parity P2.3): the declarative
//! `toModelOutput` JSON projection, the `offloadContent` bounded store,
//! and the pointer note the model reads instead of an oversized result.
//!
//! Shaping changes what the model is shown; the journal record, hooks,
//! and channels keep the full output (see
//! `docs/design/tool-result-shaping-v0.md`).

use provider::JVal;
use std::path::{Path, PathBuf};

/// Pointer/summary note cap in UTF-8 bytes.
const MAX_OFFLOAD_NOTE_BYTES: usize = 4096;
/// Saved results per session: at most this many files.
const MAX_OFFLOAD_FILES: usize = 100;
/// Saved results per session: at most this many bytes of saved results.
const MAX_OFFLOAD_TOTAL_BYTES: u64 = 16 * 1024 * 1024;
/// Per-line cap inside the text shape summary.
const MAX_OFFLOAD_LINE_BYTES: usize = 200;
/// Head lines named in a text shape summary.
const MAX_OFFLOAD_HEAD_LINES: usize = 20;
/// Key names named in a JSON shape summary.
const MAX_OFFLOAD_KEYS: usize = 20;
/// Name segments: tool and call sanitized to this many bytes.
const MAX_NAME_SEGMENT: usize = 64;

/// Projects one tool output through `toModelOutput` (`JsonFields`):
/// a compact JSON object holding only the named top-level fields that
/// are present, in declaration order; absent fields are omitted.
/// Output that is not a JSON object fails closed to `None` — the
/// caller sends the bounded shaping error, never the unprojected output.
pub(crate) fn project_json_fields(output: &str, fields: &[String]) -> Option<String> {
    let value = provider::parse_json_floats(output.as_bytes()).ok()?;
    let JVal::Obj(pairs) = value else {
        return None;
    };
    let selected: Vec<(String, JVal)> = fields
        .iter()
        .filter_map(|name| {
            pairs
                .iter()
                .rev()
                .find(|(key, _)| key == name)
                .map(|(_, value)| (name.clone(), value.clone()))
        })
        .collect();
    let mut out = String::from("{");
    for (index, (name, value)) in selected.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str(&provider::esc(name));
        out.push(':');
        render_value(&mut out, value);
    }
    out.push('}');
    Some(out)
}

/// Compact JSON rendering for a projected value (no spaces).
fn render_value(out: &mut String, value: &JVal) {
    match value {
        JVal::Null => out.push_str("null"),
        JVal::Bool(true) => out.push_str("true"),
        JVal::Bool(false) => out.push_str("false"),
        JVal::Int(n) => out.push_str(&n.to_string()),
        JVal::Float(f) => out.push_str(&format!("{f}")),
        JVal::Str(text) => out.push_str(&provider::esc(text)),
        JVal::Arr(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                render_value(out, item);
            }
            out.push(']');
        }
        JVal::Obj(pairs) => {
            out.push('{');
            for (index, (name, value)) in pairs.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&provider::esc(name));
                out.push(':');
                render_value(out, value);
            }
            out.push('}');
        }
    }
}

/// The fail-closed shaping error the model sees when `toModelOutput`
/// cannot project the output.
pub(crate) const SHAPING_NOT_JSON: &str =
    "[tool result shaping failed: output is not a JSON object]";

/// Sanitizes one name segment to ASCII letters, digits, `-`, and `_`,
/// capped at [`MAX_NAME_SEGMENT`] bytes.
fn sanitize_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(MAX_NAME_SEGMENT));
    for byte in raw.bytes() {
        if out.len() >= MAX_NAME_SEGMENT {
            break;
        }
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' => out.push(byte as char),
            _ => out.push('_'),
        }
    }
    out
}

/// Whether the candidate reads as JSON (the offload file extension
/// rule: `.json` when it parses as JSON, `.txt` otherwise).
fn looks_like_json(candidate: &str) -> bool {
    provider::parse_json_floats(candidate.as_bytes()).is_ok()
}

/// Bounded shape summary for the pointer note: for text the line
/// count and the first [`MAX_OFFLOAD_HEAD_LINES`] lines (each capped
/// at [`MAX_OFFLOAD_LINE_BYTES`]); for JSON the top-level kind and
/// key or item count, up to [`MAX_OFFLOAD_KEYS`] key names.
fn shape_summary(candidate: &str) -> String {
    match provider::parse_json_floats(candidate.as_bytes()) {
        Ok(JVal::Obj(pairs)) => {
            let keys: Vec<&str> = pairs
                .iter()
                .take(MAX_OFFLOAD_KEYS)
                .map(|(k, _)| k.as_str())
                .collect();
            let more = pairs.len().saturating_sub(keys.len());
            let mut text = format!("JSON object with {} top-level field(s)", pairs.len());
            if !keys.is_empty() {
                text.push_str(": ");
                text.push_str(&keys.join(", "));
                if more > 0 {
                    text.push_str(&format!(" (+{more} more)"));
                }
            }
            text
        }
        Ok(JVal::Arr(items)) => format!("JSON array with {} item(s)", items.len()),
        Ok(_) => "JSON value".to_string(),
        Err(_) => {
            let lines: Vec<&str> = candidate.split('\n').collect();
            let head: Vec<String> = lines
                .iter()
                .take(MAX_OFFLOAD_HEAD_LINES)
                .map(|line| truncate_bytes(line, MAX_OFFLOAD_LINE_BYTES))
                .collect();
            format!(
                "{} line(s), first {}: {}",
                lines.len(),
                MAX_OFFLOAD_HEAD_LINES.min(lines.len()),
                head.join(" | ")
            )
        }
    }
}

/// Truncates text to `cap` bytes on a char boundary, marking the cut.
fn truncate_bytes(text: &str, cap: usize) -> String {
    if text.len() <= cap {
        return text.to_string();
    }
    let mut end = cap;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &text[..end])
}

/// Why an oversized result was not offloaded; the descriptor's declared
/// `fallback` decides what the model gets instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OffloadRefusal {
    /// Over the never-write ceiling (10 MiB), whatever `maxBytes` says.
    OverCeiling,
    /// The store caps (file count or total bytes) cannot fit the file.
    StoreFull,
    /// Creating, writing, or renaming failed.
    Io,
}

/// The bounded offload store under `<session-root>/tool-results/`.
pub(crate) struct ToolResultStore {
    root: PathBuf,
}

impl ToolResultStore {
    /// The store directory; created lazily, owner-only on Unix.
    pub(crate) fn open(root: &Path) -> Self {
        Self {
            root: root.join("tool-results"),
        }
    }

    fn ensure_dir(&self) -> Result<(), OffloadRefusal> {
        match std::fs::create_dir_all(&self.root) {
            Ok(()) => {}
            Err(_) => return Err(OffloadRefusal::Io),
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = std::fs::set_permissions(&self.root, std::fs::Permissions::from_mode(0o700));
        }
        Ok(())
    }

    /// Writes the shaped candidate as `<tool>-<call>.<ext>` and returns
    /// the absolute path. Prunes oldest-first until the store caps fit
    /// the new file; a candidate over the never-write ceiling is refused
    /// before any I/O.
    pub(crate) fn save(
        &self,
        tool: &str,
        call: &str,
        candidate: &str,
    ) -> Result<PathBuf, OffloadRefusal> {
        if candidate.len() > pluginapi::approval::MAX_OFFLOAD_RESULT_BYTES {
            return Err(OffloadRefusal::OverCeiling);
        }
        self.ensure_dir()?;
        self.prune(candidate.len() as u64)?;
        let ext = if looks_like_json(candidate) {
            "json"
        } else {
            "txt"
        };
        let base = format!("{}-{}", sanitize_segment(tool), sanitize_segment(call));
        let final_path = self.fresh_path(&base, ext)?;
        crate::session::write_file_atomic(&final_path, candidate.as_bytes())
            .map_err(|_| OffloadRefusal::Io)?;
        Ok(final_path)
    }

    /// A path that does not exist yet: the base name first, then
    /// `-2`, `-3`, ... suffixes for collisions.
    fn fresh_path(&self, base: &str, ext: &str) -> Result<PathBuf, OffloadRefusal> {
        let first = self.root.join(format!("{base}.{ext}"));
        if !first.exists() {
            return Ok(first);
        }
        for suffix in 2..1000 {
            let path = self.root.join(format!("{base}-{suffix}.{ext}"));
            if !path.exists() {
                return Ok(path);
            }
        }
        Err(OffloadRefusal::Io)
    }

    /// Removes oldest saved results (by mtime, then name) until the
    /// store holds at most [`MAX_OFFLOAD_FILES`] files and the new file
    /// fits [`MAX_OFFLOAD_TOTAL_BYTES`].
    fn prune(&self, incoming: u64) -> Result<(), OffloadRefusal> {
        let mut entries: Vec<(u128, String, u64)> = Vec::new();
        let Ok(read) = std::fs::read_dir(&self.root) else {
            return Ok(());
        };
        for entry in read.flatten() {
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            if !metadata.is_file() {
                continue;
            }
            let mtime = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            entries.push((
                mtime,
                entry.file_name().to_string_lossy().into_owned(),
                metadata.len(),
            ));
        }
        entries.sort_by(|a, b| (a.0, a.1.clone()).cmp(&(b.0, b.1.clone())));
        let mut total: u64 = entries.iter().map(|(_, _, len)| *len).sum();
        let mut count = entries.len() as u64;
        for (_, name, len) in &entries {
            let over_files = count >= MAX_OFFLOAD_FILES as u64;
            let over_bytes = total + incoming > MAX_OFFLOAD_TOTAL_BYTES;
            if !over_files && !over_bytes {
                break;
            }
            let _ = std::fs::remove_file(self.root.join(name));
            total = total.saturating_sub(*len);
            count = count.saturating_sub(1);
        }
        if count >= MAX_OFFLOAD_FILES as u64 || total + incoming > MAX_OFFLOAD_TOTAL_BYTES {
            return Err(OffloadRefusal::StoreFull);
        }
        Ok(())
    }
}

/// Truncates a note to at most `cap` bytes on a char boundary, marking
/// the cut so a bounded note never silently loses its tail.
fn truncate_note(text: &str, cap: usize) -> String {
    if text.len() <= cap {
        return text.to_string();
    }
    let mut end = cap.saturating_sub(3);
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &text[..end])
}

/// The pointer note the model reads instead of an offloaded result:
/// the absolute path, the byte size, a shape summary, and a hint to
/// read the file in parts with `tool/shell` or file tools.
fn pointer_note(path: &Path, candidate: &str) -> String {
    let summary = shape_summary(candidate);
    let note = format!(
        "tool result saved to {} ({} bytes); {}\nread it in parts with tool/shell (head -c 4000 <path>, sed -n '1,20p' <path>) or file tools",
        path.display(),
        candidate.len(),
        summary
    );
    truncate_note(&note, MAX_OFFLOAD_NOTE_BYTES)
}

/// The fallback summary note (no path): the bounded size and shape
/// only, when saving failed and the descriptor declared `summary`.
fn summary_note(candidate: &str, max_bytes: usize) -> String {
    let summary = shape_summary(candidate);
    let note = format!(
        "tool result over {max_bytes} bytes ({} bytes); {}",
        candidate.len(),
        summary
    );
    truncate_note(&note, MAX_OFFLOAD_NOTE_BYTES)
}

/// Shapes one successful tool result for the model under an
/// `offloadContent` declaration: at most `max_bytes` passes through
/// unchanged; over it the candidate is offloaded to the store and the
/// model gets the pointer note, or the declared fallback when saving
/// fails. Error results are never passed here (eve writes no error
/// results).
pub(crate) fn offload_model_message(
    store: &ToolResultStore,
    tool: &str,
    call: &str,
    candidate: &str,
    max_bytes: usize,
    fallback: pluginapi::approval::OffloadFallback,
) -> String {
    if candidate.len() <= max_bytes {
        return candidate.to_string();
    }
    match store.save(tool, call, candidate) {
        Ok(path) => pointer_note(&path, candidate),
        Err(_) => match fallback {
            pluginapi::approval::OffloadFallback::Inline => candidate.to_string(),
            pluginapi::approval::OffloadFallback::Summary => summary_note(candidate, max_bytes),
        },
    }
}
