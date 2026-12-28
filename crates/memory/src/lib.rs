//! Memory slots, providers, scope partitioning, and provenance receipts
//! (`docs/design/memory-v0.md`).
//!
//! A project declares slots under `.wisp-chat/memory/*.md`; each slot binds
//! a provider, resolves an opaque scope key, recalls before the model run,
//! exposes `<slot>__<tool>` provider tools, and captures after the turn
//! commits. Recalled content becomes labeled user messages — never system
//! instructions. The built-in `file` provider keeps one bounded document
//! per scope. Captured facts carry session-sequence citations in
//! `eve/memory-receipt-v0` journal receipts and in file-provider entries.

pub mod declaration;
pub mod file;
pub mod fixture;
pub mod provider;
pub mod receipts;
pub mod runtime;

pub use declaration::{
    discover_all, parse_declaration, read_declaration, DeclError, ScopeSpec, SlotDeclaration,
    SlotDiscovery, SlotSet, Supersede, MAX_BODY_BYTES, MAX_DESCRIPTION_BYTES, MAX_NAMESPACE_BYTES,
    MAX_NAME_BYTES, MAX_PROVIDER_BYTES, MAX_SCOPE_BYTES, MAX_SLOT_FILE_BYTES, MEMORY_DIR,
};
pub use file::{
    FileProvider, DOCUMENT_MESSAGE_ID, FILE_DIR, MAX_DOCUMENT_BYTES, MAX_ENTRIES, MAX_ENTRY_BYTES,
    REMOVE_TOOL, SAVE_TOOL,
};
pub use fixture::{FixtureCall, FixtureProvider, FixtureState};
pub use provider::{
    fnv1a_128_hex, MemoryMessage, MemoryOperationContext, MemoryProvider, MemoryRole, MemoryScope,
    MemorySource, MemoryTool, MemoryToolCallContext, MemoryToolsContext, Phase, ProviderRegistry,
    RecallMessage, ScopeKey, MAX_CAPTURE_BYTES, MAX_CAPTURE_MESSAGES, MAX_QUALIFIED_TOOL_BYTES,
    MAX_RECALL_ID_BYTES, MAX_RECALL_MESSAGE_BYTES, MAX_RECALL_RECORDS, MAX_RECALL_TOTAL_BYTES,
    MAX_TOOL_KEY_BYTES,
};
pub use receipts::{
    read_receipts, receipts_dir, MemoryJournal, MemoryReceipt, ReceiptError, PLUGIN_ID,
    RECEIPTS_DIR, RECEIPT_SCHEMA,
};
pub use runtime::{
    project_scope_value, scope_key, MemoryConfig, MemoryRuntime, RecalledRecord, TurnContext,
};
