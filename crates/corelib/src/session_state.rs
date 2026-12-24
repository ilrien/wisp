//! Durable per-session UI state: approval posture plus model selection.
//!
//! The journal is authoritative for transcript facts; this file records
//! the small non-transcript choices a resumed TUI must restore: the
//! approval default rule, per-tool overrides, tools approved-for-session,
//! and the selected provider/model. Rule words and ids are opaque
//! bounded strings here — core never imports the approval or provider
//! vocabularies (see the boundary invariant in `lib.rs`); the CLI
//! validates and maps them on restore, resetting unknowns to defaults
//! with a notice.
//!
//! Encoding mirrors [`crate::snapshots`]: magic, little-endian integers,
//! `u16` length-prefixed strings, FNV-1a-64 over the payload. Any defect
//! (bad magic, version, truncation, oversize, trailing bytes, invalid
//! UTF-8) fails the whole decode — callers fall back to defaults and
//! keep the journal intact.
//!
//! The file lives at `<session-root>/session.cache`. The `.cache`
//! suffix is load-bearing: the quota classifier counts such files but
//! never sweeps them, so the state survives recovery scans. Content is
//! authoritative UI state (not a disposable cache): bounded to
//! [`MAX_SESSION_STATE_BYTES`] bytes, validated on load. Writes are
//! atomic tmp-write plus read-back plus rename, so a killed writer
//! leaves at most a swept `.tmp` leftover, never a torn state file.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

/// State framing version. A bump means old files fail the version check
/// and callers fall back to defaults (never migrated in place).
pub const SESSION_STATE_FORMAT_VERSION: u32 = 1;
/// Quota-visible filename: counted by the classifier, never swept.
pub const SESSION_STATE_FILENAME: &str = "session.cache";
/// Hard cap on the whole file: UI state must stay tiny next to the
/// multi-megabyte session budget.
pub const MAX_SESSION_STATE_BYTES: u64 = 65536;
/// Per-string cap: model ids, provider names, tool names, rule words.
pub const MAX_STATE_STRING_BYTES: usize = 256;
/// Per-path cap for the saved project folder; large enough for a POSIX
/// path, still bounded so the state file stays tiny.
pub const MAX_STATE_PATH_BYTES: usize = 4096;
/// Per-list cap: per-tool overrides and session grants each.
pub const MAX_STATE_ENTRIES: usize = 256;
const MAGIC: &[u8; 8] = b"EVESESS1";
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Resumable UI choices. All strings are opaque to core; empty means
/// "unset" for the optionals, and `approval_default` should be one of
/// the approval rule words (validated by the CLI on restore).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SessionState {
    pub approval_default: String,
    pub per_tool: Vec<(String, String)>,
    pub session_grants: Vec<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    /// Display name (`/name`). Appended at the tail of the payload so
    /// older writers (v1, no name) decode cleanly: the body runs out
    /// after provider+model and the name slot is `None`.
    pub name: Option<String>,
    /// Project folder this session belonged to when the state was
    /// saved. Provenance for the resume picker; appended after `name`
    /// so older writers still decode cleanly.
    pub project: Option<String>,
    /// Git branch the project folder was on when the state was saved.
    pub branch: Option<String>,
    /// Canonical project path the session grants were approved in.
    /// A resumed session restores grants only inside this scope;
    /// older writers that stopped before this tail field decode as
    /// `None` and their unscoped grants stay usable until revoked.
    pub grant_scope: Option<String>,
}

/// Decode/save failure. Callers treat every variant as "use defaults
/// plus a notice" — UI state never blocks session open — except
/// [`SessionStateError::DirSyncUnconfirmed`], which means the new
/// state file is already live (see [`SessionStateError::state_is_live`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionStateError {
    TooLarge,
    Corrupt(&'static str),
    UnsupportedVersion(u32),
    Io(String),
    /// The rename replaced the state file but the parent-directory
    /// sync that makes the rename crash-durable failed: the new
    /// state is live, only its durability is unconfirmed. Callers
    /// must not report or retry this as "not saved".
    DirSyncUnconfirmed(String),
}

impl SessionStateError {
    /// Whether the state file holds the new content despite the
    /// error: only a post-rename directory-sync failure leaves the
    /// replacement live.
    pub fn state_is_live(&self) -> bool {
        matches!(self, Self::DirSyncUnconfirmed(_))
    }
}

impl std::fmt::Display for SessionStateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLarge => write!(f, "session state exceeds byte cap"),
            Self::Corrupt(reason) => write!(f, "session state corrupt: {reason}"),
            Self::UnsupportedVersion(version) => {
                write!(f, "session state version {version} unsupported")
            }
            Self::Io(detail) => write!(f, "session state I/O failed: {detail}"),
            Self::DirSyncUnconfirmed(detail) => write!(
                f,
                "session state replaced but directory sync failed: {detail}"
            ),
        }
    }
}

impl std::error::Error for SessionStateError {}

fn put_u16(out: &mut Vec<u8>, value: usize) -> Result<(), SessionStateError> {
    if value > u16::MAX as usize {
        return Err(SessionStateError::TooLarge);
    }
    out.extend_from_slice(&(value as u16).to_le_bytes());
    Ok(())
}

fn put_string_capped(out: &mut Vec<u8>, value: &str, cap: usize) -> Result<(), SessionStateError> {
    if value.len() > cap {
        return Err(SessionStateError::TooLarge);
    }
    put_u16(out, value.len())?;
    out.extend_from_slice(value.as_bytes());
    Ok(())
}

fn put_string(out: &mut Vec<u8>, value: &str) -> Result<(), SessionStateError> {
    put_string_capped(out, value, MAX_STATE_STRING_BYTES)
}

fn put_optional_capped(
    out: &mut Vec<u8>,
    value: &Option<String>,
    cap: usize,
) -> Result<(), SessionStateError> {
    match value {
        None => out.push(0),
        Some(text) => {
            out.push(1);
            put_string_capped(out, text, cap)?;
        }
    }
    Ok(())
}

fn put_optional(out: &mut Vec<u8>, value: &Option<String>) -> Result<(), SessionStateError> {
    put_optional_capped(out, value, MAX_STATE_STRING_BYTES)
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

/// Encodes the state: magic + version + payload length + payload +
/// checksum. Rejects oversize strings and over-long lists before
/// touching disk.
pub fn encode(state: &SessionState) -> Result<Vec<u8>, SessionStateError> {
    if state.per_tool.len() > MAX_STATE_ENTRIES || state.session_grants.len() > MAX_STATE_ENTRIES {
        return Err(SessionStateError::TooLarge);
    }
    let mut payload = Vec::new();
    put_string(&mut payload, &state.approval_default)?;
    put_u16(&mut payload, state.per_tool.len())?;
    for (tool, rule) in &state.per_tool {
        if tool.is_empty() {
            return Err(SessionStateError::TooLarge);
        }
        put_string(&mut payload, tool)?;
        put_string(&mut payload, rule)?;
    }
    put_u16(&mut payload, state.session_grants.len())?;
    for tool in &state.session_grants {
        if tool.is_empty() {
            return Err(SessionStateError::TooLarge);
        }
        put_string(&mut payload, tool)?;
    }
    put_optional(&mut payload, &state.provider)?;
    put_optional(&mut payload, &state.model)?;
    put_optional(&mut payload, &state.name)?;
    put_optional_capped(&mut payload, &state.project, MAX_STATE_PATH_BYTES)?;
    put_optional(&mut payload, &state.branch)?;
    put_optional_capped(&mut payload, &state.grant_scope, MAX_STATE_PATH_BYTES)?;
    if payload.len() as u64 > MAX_SESSION_STATE_BYTES {
        return Err(SessionStateError::TooLarge);
    }
    let mut out = Vec::with_capacity(MAGIC.len() + 4 + 8 + payload.len() + 8);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&SESSION_STATE_FORMAT_VERSION.to_le_bytes());
    out.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    out.extend_from_slice(&payload);
    out.extend_from_slice(&fnv1a64(&payload).to_le_bytes());
    Ok(out)
}

fn take_u16(input: &mut &[u8]) -> Option<usize> {
    if input.len() < 2 {
        return None;
    }
    let (head, rest) = input.split_at(2);
    *input = rest;
    Some(u16::from_le_bytes([head[0], head[1]]) as usize)
}

fn take_bytes<'b>(input: &mut &'b [u8], len: usize) -> Option<&'b [u8]> {
    if input.len() < len {
        return None;
    }
    let (head, rest) = input.split_at(len);
    *input = rest;
    Some(head)
}

fn take_string_capped(input: &mut &[u8], cap: usize) -> Result<String, SessionStateError> {
    let len = take_u16(input).ok_or(SessionStateError::Corrupt("truncated string"))?;
    if len > cap {
        return Err(SessionStateError::Corrupt("string over cap"));
    }
    let bytes = take_bytes(input, len).ok_or(SessionStateError::Corrupt("truncated string"))?;
    String::from_utf8(bytes.to_vec()).map_err(|_| SessionStateError::Corrupt("string not UTF-8"))
}

fn take_string(input: &mut &[u8]) -> Result<String, SessionStateError> {
    take_string_capped(input, MAX_STATE_STRING_BYTES)
}

fn take_optional_capped(
    input: &mut &[u8],
    cap: usize,
) -> Result<Option<String>, SessionStateError> {
    let tag = take_bytes(input, 1).ok_or(SessionStateError::Corrupt("truncated option"))?[0];
    match tag {
        0 => Ok(None),
        1 => Ok(Some(take_string_capped(input, cap)?)),
        _ => Err(SessionStateError::Corrupt("bad option tag")),
    }
}

fn take_optional(input: &mut &[u8]) -> Result<Option<String>, SessionStateError> {
    take_optional_capped(input, MAX_STATE_STRING_BYTES)
}

/// Decodes bytes produced by [`encode`]. Any defect — including a newer
/// version or trailing bytes — fails closed; callers use defaults.
pub fn decode(bytes: &[u8]) -> Result<SessionState, SessionStateError> {
    if bytes.len() as u64 > MAX_SESSION_STATE_BYTES + 64 {
        return Err(SessionStateError::Corrupt("file over cap"));
    }
    let mut input = bytes;
    let magic =
        take_bytes(&mut input, MAGIC.len()).ok_or(SessionStateError::Corrupt("no magic"))?;
    if magic != MAGIC {
        return Err(SessionStateError::Corrupt("bad magic"));
    }
    let version_bytes =
        take_bytes(&mut input, 4).ok_or(SessionStateError::Corrupt("no version"))?;
    let version = u32::from_le_bytes([
        version_bytes[0],
        version_bytes[1],
        version_bytes[2],
        version_bytes[3],
    ]);
    if version != SESSION_STATE_FORMAT_VERSION {
        return Err(SessionStateError::UnsupportedVersion(version));
    }
    let len_bytes = take_bytes(&mut input, 8).ok_or(SessionStateError::Corrupt("no length"))?;
    let len = u64::from_le_bytes([
        len_bytes[0],
        len_bytes[1],
        len_bytes[2],
        len_bytes[3],
        len_bytes[4],
        len_bytes[5],
        len_bytes[6],
        len_bytes[7],
    ]) as usize;
    if len as u64 > MAX_SESSION_STATE_BYTES {
        return Err(SessionStateError::Corrupt("payload over cap"));
    }
    let payload = take_bytes(&mut input, len).ok_or(SessionStateError::Corrupt("truncated"))?;
    let checksum_bytes =
        take_bytes(&mut input, 8).ok_or(SessionStateError::Corrupt("no checksum"))?;
    let checksum = u64::from_le_bytes([
        checksum_bytes[0],
        checksum_bytes[1],
        checksum_bytes[2],
        checksum_bytes[3],
        checksum_bytes[4],
        checksum_bytes[5],
        checksum_bytes[6],
        checksum_bytes[7],
    ]);
    if checksum != fnv1a64(payload) {
        return Err(SessionStateError::Corrupt("checksum mismatch"));
    }
    if !input.is_empty() {
        return Err(SessionStateError::Corrupt("trailing bytes"));
    }
    let mut body = payload;
    let approval_default = take_string(&mut body)?;
    let per_tool_len = take_u16(&mut body).ok_or(SessionStateError::Corrupt("no per-tool len"))?;
    if per_tool_len > MAX_STATE_ENTRIES {
        return Err(SessionStateError::Corrupt("per-tool list over cap"));
    }
    let mut per_tool = Vec::with_capacity(per_tool_len.min(16));
    for _ in 0..per_tool_len {
        let tool = take_string(&mut body)?;
        let rule = take_string(&mut body)?;
        if tool.is_empty() {
            return Err(SessionStateError::Corrupt("empty tool name"));
        }
        per_tool.push((tool, rule));
    }
    let grants_len = take_u16(&mut body).ok_or(SessionStateError::Corrupt("no grants len"))?;
    if grants_len > MAX_STATE_ENTRIES {
        return Err(SessionStateError::Corrupt("grants list over cap"));
    }
    let mut session_grants = Vec::with_capacity(grants_len.min(16));
    for _ in 0..grants_len {
        let tool = take_string(&mut body)?;
        if tool.is_empty() {
            return Err(SessionStateError::Corrupt("empty grant name"));
        }
        session_grants.push(tool);
    }
    let provider = take_optional(&mut body)?;
    let model = take_optional(&mut body)?;
    // `name` is a v1.1+ tail field. An older writer that stopped
    // after model leaves body empty here, so the read is guarded:
    // missing tail means no name, never a decode error. New writers
    // always include it.
    let name = if body.is_empty() {
        None
    } else {
        take_optional(&mut body)?
    };
    // `project` and `branch` are the next tail fields: a payload that
    // ran out after `name` (or after `model`) reads them as absent
    // rather than refusing the file.
    let project = if body.is_empty() {
        None
    } else {
        take_optional_capped(&mut body, MAX_STATE_PATH_BYTES)?
    };
    let branch = if body.is_empty() {
        None
    } else {
        take_optional(&mut body)?
    };
    let grant_scope = if body.is_empty() {
        None
    } else {
        take_optional_capped(&mut body, MAX_STATE_PATH_BYTES)?
    };
    if !body.is_empty() {
        return Err(SessionStateError::Corrupt("payload trailing bytes"));
    }
    Ok(SessionState {
        approval_default,
        per_tool,
        session_grants,
        provider,
        model,
        name,
        project,
        branch,
        grant_scope,
    })
}

fn state_path(root: &Path) -> std::path::PathBuf {
    root.join(SESSION_STATE_FILENAME)
}

/// Atomically saves the state under the session root: exclusive
/// scratch write, read-back, file sync, rename, and parent-directory
/// sync. A killed save leaves only a uniquely named scratch file,
/// never a torn state file or a redirectable fixed pathname. If the
/// parent-directory sync fails after the rename replaced the file,
/// the error is [`SessionStateError::DirSyncUnconfirmed`] — the new
/// state is live — never a plain I/O failure.
pub fn save(root: &Path, state: &SessionState) -> Result<(), SessionStateError> {
    let bytes = encode(state)?;
    let path = state_path(root);
    let parent = root.to_path_buf();
    for _ in 0..32 {
        let sequence = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp = parent.join(format!(
            ".{SESSION_STATE_FILENAME}.tmp.{}.{}",
            std::process::id(),
            sequence
        ));
        let mut file = match OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(SessionStateError::Io(error.to_string())),
        };
        let result = (|| {
            file.write_all(&bytes)
                .map_err(|error| SessionStateError::Io(error.to_string()))?;
            file.sync_all()
                .map_err(|error| SessionStateError::Io(error.to_string()))?;
            drop(file);
            let back = fs::read(&tmp).map_err(|error| SessionStateError::Io(error.to_string()))?;
            if back != bytes {
                return Err(SessionStateError::Io("read-back mismatch".to_string()));
            }
            fs::rename(&tmp, &path).map_err(|error| SessionStateError::Io(error.to_string()))?;
            #[cfg(unix)]
            File::open(&parent)
                .and_then(|dir| dir.sync_all())
                .map_err(|error| SessionStateError::DirSyncUnconfirmed(error.to_string()))?;
            let _ = &parent;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        return result;
    }
    Err(SessionStateError::Io(
        "could not allocate a unique state scratch file".to_string(),
    ))
}

/// Loads the state, if any. Missing file is `Ok(None)` (fresh
/// session); any defect is `Err` and the caller falls back to
/// defaults with a notice.
pub fn load(root: &Path) -> Result<Option<SessionState>, SessionStateError> {
    let path = state_path(root);
    match fs::read(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(SessionStateError::Io(error.to_string())),
        Ok(bytes) => decode(&bytes).map(Some),
    }
}
