//! Memory provider contract and operation contexts
//! (`docs/design/memory-v0.md`).
//!
//! Providers are in-process Rust objects registered under a declaration
//! `provider` id. Every handler receives the opaque scope key and
//! namespace, the slot name, the session/turn/operation identity, and
//! bounded conversation context. Recall returns messages the host injects
//! as labeled user-role messages, never system instructions.

use crate::declaration::{valid_provider_id, Supersede};
use crate::file::FileProvider;
use pluginapi::approval::ParamSchema;
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

/// Largest single recalled message accepted into context, in bytes.
pub const MAX_RECALL_MESSAGE_BYTES: usize = 4096;
/// Largest number of recalled records held for a session.
pub const MAX_RECALL_RECORDS: usize = 64;
/// Largest total recalled content held for a session, in bytes.
pub const MAX_RECALL_TOTAL_BYTES: usize = 8 * 1024;
/// Largest provider-supplied recall message id, in bytes.
pub const MAX_RECALL_ID_BYTES: usize = 1024;
/// Most conversation messages handed to a provider per operation.
pub const MAX_CAPTURE_MESSAGES: usize = 64;
/// Most conversation content bytes handed to a provider per operation.
pub const MAX_CAPTURE_BYTES: usize = 64 * 1024;
/// Largest unqualified provider tool key, in bytes.
pub const MAX_TOOL_KEY_BYTES: usize = 32;
/// Largest qualified `<slot>__<tool>` name, in bytes.
pub const MAX_QUALIFIED_TOOL_BYTES: usize = 64;

/// FNV-1a 128-bit digest rendered as 32 lowercase hex digits.
pub fn fnv1a_128_hex(bytes: &[u8]) -> String {
    const OFFSET: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    const PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;
    let mut hash = OFFSET;
    for byte in bytes {
        hash ^= u128::from(*byte);
        hash = hash.wrapping_mul(PRIME);
    }
    format!("{hash:032x}")
}

/// Which lifecycle phase an operation belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    TurnStarted,
    TurnCompleted,
}

impl Phase {
    pub fn word(self) -> &'static str {
        match self {
            Self::TurnStarted => "turn.started",
            Self::TurnCompleted => "turn.completed",
        }
    }
}

/// Opaque, versioned partition key derived by the host from the resolved
/// namespace and scope value. Providers must not parse or reconstruct it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ScopeKey(String);

impl ScopeKey {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ScopeKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// The resolved memory scope a provider partitions by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryScope {
    pub key: ScopeKey,
    pub namespace: String,
}

/// One conversation message in memory operation context.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryRole {
    System,
    User,
    Assistant,
    Tool,
}

/// One bounded conversation message passed to a provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryMessage {
    pub role: MemoryRole,
    pub content: String,
}

impl MemoryMessage {
    pub fn new(role: MemoryRole, content: impl Into<String>) -> Self {
        Self {
            role,
            content: content.into(),
        }
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self::new(MemoryRole::User, content)
    }

    pub fn assistant(content: impl Into<String>) -> Self {
        Self::new(MemoryRole::Assistant, content)
    }
}

/// Where a recalled or captured fact came from: a session-journal
/// sequence citation when one was observed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemorySource {
    pub session: String,
    pub sequence: Option<u64>,
}

impl MemorySource {
    pub fn new(session: impl Into<String>, sequence: Option<u64>) -> Self {
        Self {
            session: session.into(),
            sequence,
        }
    }

    /// The citation text: `<session>@<seq>`, or the session id alone
    /// when no sequence was observed.
    pub fn citation(&self) -> String {
        match self.sequence {
            Some(sequence) => format!("{}@{sequence}", self.session),
            None => self.session.clone(),
        }
    }
}

/// Operation context handed to `recall` and `capture`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryOperationContext {
    pub phase: Phase,
    pub slot: String,
    pub namespace: String,
    pub scope: MemoryScope,
    pub session: String,
    pub turn: u64,
    pub operation_id: String,
    pub input: String,
    pub messages: Vec<MemoryMessage>,
    pub source_sequence: Option<u64>,
    pub supersede: Supersede,
}

/// Context handed to `tools`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryToolsContext {
    pub slot: String,
    pub namespace: String,
    pub scope: MemoryScope,
    pub session: String,
}

/// Context handed to `execute_tool`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryToolCallContext {
    pub slot: String,
    pub namespace: String,
    pub scope: MemoryScope,
    pub session: String,
    pub turn: u64,
    pub operation_id: String,
    pub source_sequence: Option<u64>,
}

/// One message a provider recalls. `id` is the stable identity a later
/// recall updates (`supersede: hide`) or appends beside (`append`);
/// unkeyed messages accumulate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecallMessage {
    pub id: Option<String>,
    pub content: String,
    pub source: Option<MemorySource>,
}

impl RecallMessage {
    pub fn new(content: impl Into<String>) -> Self {
        Self {
            id: None,
            content: content.into(),
            source: None,
        }
    }

    pub fn with_id(mut self, id: impl Into<String>) -> Self {
        self.id = Some(id.into());
        self
    }

    pub fn with_source(mut self, source: MemorySource) -> Self {
        self.source = Some(source);
        self
    }
}

/// One provider tool, unqualified. The host names it `<slot>__<name>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryTool {
    pub name: String,
    pub description: String,
    pub params: ParamSchema,
}

/// Whether a provider tool key is valid: 1..=32 bytes, a letter or digit
/// first, then letters, digits, underscores, or dashes.
pub fn valid_tool_key(key: &str) -> bool {
    if key.is_empty() || key.len() > MAX_TOOL_KEY_BYTES {
        return false;
    }
    let mut bytes = key.bytes();
    match bytes.next() {
        Some(first) if first.is_ascii_alphanumeric() => {}
        _ => return false,
    }
    bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// The in-process memory provider contract.
pub trait MemoryProvider {
    /// Called at `turn.started` before the model run.
    fn recall(&mut self, ctx: &MemoryOperationContext) -> Result<Vec<RecallMessage>, String>;

    /// Called at `turn.completed` after a committed model round.
    fn capture(&mut self, ctx: &MemoryOperationContext) -> Result<(), String> {
        let _ = ctx;
        Ok(())
    }

    /// Provider tools for the model, bound to the slot's scope.
    fn tools(&mut self, ctx: &MemoryToolsContext) -> Result<Vec<MemoryTool>, String> {
        let _ = ctx;
        Ok(Vec::new())
    }

    /// Executes one admitted `<slot>__<tool>` call. `tool` is the
    /// unqualified key; `args` are the model's JSON bytes.
    fn execute_tool(
        &mut self,
        ctx: &MemoryToolCallContext,
        tool: &str,
        args: &[u8],
    ) -> Result<Vec<u8>, String> {
        let _ = (ctx, tool, args);
        Err("provider exposes no tools".to_string())
    }
}

/// Factory constructing a fresh provider instance for a bound slot.
pub type ProviderFactory = Box<dyn Fn() -> Box<dyn MemoryProvider>>;

/// In-process provider registry: `file` is registered on construction;
/// custom providers register under their declaration `provider` id.
pub struct ProviderRegistry {
    store_root: PathBuf,
    factories: BTreeMap<String, ProviderFactory>,
}

impl fmt::Debug for ProviderRegistry {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ProviderRegistry")
            .field("store_root", &self.store_root)
            .field("providers", &self.factories.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl ProviderRegistry {
    /// Creates a registry with the built-in `file` provider rooted at
    /// `store_root` (the resolved project memory directory).
    pub fn new(store_root: impl Into<PathBuf>) -> Self {
        let root = store_root.into();
        let file_root = root.clone();
        let mut factories: BTreeMap<String, ProviderFactory> = BTreeMap::new();
        factories.insert(
            "file".to_string(),
            Box::new(move || {
                Box::new(FileProvider::new(file_root.clone())) as Box<dyn MemoryProvider>
            }),
        );
        Self {
            store_root: root,
            factories,
        }
    }

    pub fn store_root(&self) -> &Path {
        &self.store_root
    }

    /// Registers a custom provider factory under an id.
    pub fn register<F>(&mut self, id: &str, factory: F) -> Result<(), String>
    where
        F: Fn() -> Box<dyn MemoryProvider> + 'static,
    {
        if !valid_provider_id(id) {
            return Err(format!(
                "provider id {id:?} must be 1..=32 bytes of [a-z0-9][a-z0-9._-]*"
            ));
        }
        self.factories.insert(id.to_string(), Box::new(factory));
        Ok(())
    }

    pub fn contains(&self, id: &str) -> bool {
        self.factories.contains_key(id)
    }

    /// Constructs a fresh provider instance for `id`.
    pub fn create(&self, id: &str) -> Result<Box<dyn MemoryProvider>, String> {
        let factory = self
            .factories
            .get(id)
            .ok_or_else(|| format!("unknown memory provider {id:?}"))?;
        Ok(factory())
    }
}
