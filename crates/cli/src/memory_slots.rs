//! CLI wiring for memory slots (`docs/design/memory-v0.md`).
//!
//! Loads `.wisp-chat/memory/*.md` declarations under the project's trust
//! gate, registers the built-in file provider under the resolved memory
//! directory, attaches the session receipt journal, and maps session
//! history between the provider contract and the CLI's conversation types.

use memlib::{
    MemoryConfig, MemoryJournal, MemoryMessage, MemoryRole, MemoryRuntime, ProviderRegistry,
    SlotSet, TurnContext,
};
use pluginapi::approval::ToolCatalog;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

pub(crate) type SharedMemory = Rc<RefCell<MemoryRuntime>>;

/// The resolved project memory directory: `WISP_CHAT_MEMORY_DIR` when set
/// (the same override the legacy fact store honors), otherwise
/// `<project>/.wisp-chat/memory`.
pub(crate) fn memory_store_root(project_dir: &Path) -> PathBuf {
    if let Ok(custom) = std::env::var("WISP_CHAT_MEMORY_DIR") {
        return PathBuf::from(custom);
    }
    project_dir.join(".wisp-chat").join("memory")
}

/// Builds the runtime and its validated provider-tool catalog from the
/// project's declarations. A broken declaration, an unknown provider, or
/// an invalid provider tool set disables the slot layer with a notice;
/// the legacy `/remember`/`/memory` store is unaffected.
pub(crate) fn build_runtime(
    project_dir: &Path,
    session: &corelib::SessionId,
    trust: Option<config::trust::Trust>,
) -> (MemoryRuntime, ToolCatalog, Option<String>) {
    let disabled = || (MemoryRuntime::disabled(), ToolCatalog::default());
    if trust == Some(config::trust::Trust::Never) {
        let (runtime, catalog) = disabled();
        return (runtime, catalog, None);
    }
    let declarations = match SlotSet::discover(project_dir) {
        Ok(declarations) => declarations,
        Err(error) => {
            let (runtime, catalog) = disabled();
            return (
                runtime,
                catalog,
                Some(format!("memory slots disabled: {error}")),
            );
        }
    };
    if declarations.is_empty() {
        let (runtime, catalog) = disabled();
        return (runtime, catalog, None);
    }
    let store_root = memory_store_root(project_dir);
    let registry = ProviderRegistry::new(&store_root);
    let config = MemoryConfig::new(session.as_str(), project_dir, store_root);
    let runtime = match MemoryRuntime::resolve(&declarations, &config, &registry) {
        Ok(runtime) => runtime,
        Err(error) => {
            let (runtime, catalog) = disabled();
            return (
                runtime,
                catalog,
                Some(format!("memory slots disabled: {error}")),
            );
        }
    };
    match runtime.catalog() {
        Ok(catalog) => (runtime, catalog, None),
        Err(error) => {
            let (runtime, catalog) = disabled();
            (
                runtime,
                catalog,
                Some(format!("memory slots disabled: {error}")),
            )
        }
    }
}

/// Attaches the session's receipt journal when the runtime has active
/// slots. A journal that cannot open leaves the runtime working without
/// receipts and returns the reason for a visible notice.
pub(crate) fn attach_receipts(
    runtime: &mut MemoryRuntime,
    root: &Path,
    session: &corelib::SessionId,
) -> Result<(), String> {
    if !runtime.has_slots() {
        return Ok(());
    }
    let branch = corelib::BranchId::new("b").expect("static branch id");
    let journal = MemoryJournal::open(&memlib::receipts_dir(root), session.clone(), branch)
        .map_err(|error| error.to_string())?;
    runtime.attach_receipts(journal);
    Ok(())
}

/// Maps CLI chat messages into provider conversation messages.
pub(crate) fn to_memory_messages(messages: &[provider::ChatMessage]) -> Vec<MemoryMessage> {
    messages
        .iter()
        .filter(|message| !message.content.is_empty())
        .map(|message| {
            let role = match message.role {
                provider::ChatRole::System => MemoryRole::System,
                provider::ChatRole::User => MemoryRole::User,
                provider::ChatRole::Assistant => MemoryRole::Assistant,
                provider::ChatRole::Tool => MemoryRole::Tool,
            };
            MemoryMessage::new(role, message.content.clone())
        })
        .collect()
}

/// Appends the turn's own request to mapped history for `turn.started`.
pub(crate) fn with_user_input(mut history: Vec<MemoryMessage>, input: &str) -> Vec<MemoryMessage> {
    history.push(MemoryMessage::user(input));
    history
}

/// Builds one provider turn context.
pub(crate) fn turn_context(
    session: &str,
    turn: u64,
    input: &str,
    messages: Vec<MemoryMessage>,
    source_sequence: Option<u64>,
) -> TurnContext {
    TurnContext::new(session, turn, input, messages, source_sequence)
}

/// Appends the session's recalled records as labeled user-role messages.
pub(crate) fn inject_recalled(earlier: &mut Vec<provider::ChatMessage>, runtime: &SharedMemory) {
    earlier.extend(runtime.borrow().injected_messages());
}
