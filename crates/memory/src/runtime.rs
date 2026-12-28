//! Slot binding, scope resolution, and the per-turn memory lifecycle
//! (`docs/design/memory-v0.md`).
//!
//! `MemoryRuntime` owns the active bound slots, the session's recalled
//! records (with `hide`/`append` supersede handling), the provider tool
//! catalog projection, and the memory receipt journal when attached.

use crate::declaration::{ScopeSpec, SlotDeclaration, SlotSet, Supersede};
use crate::provider::{
    fnv1a_128_hex, valid_tool_key, MemoryMessage, MemoryOperationContext, MemoryProvider,
    MemoryScope, MemorySource, MemoryToolCallContext, MemoryToolsContext, Phase, ProviderRegistry,
    RecallMessage, ScopeKey, MAX_CAPTURE_BYTES, MAX_CAPTURE_MESSAGES, MAX_QUALIFIED_TOOL_BYTES,
    MAX_RECALL_ID_BYTES, MAX_RECALL_MESSAGE_BYTES, MAX_RECALL_RECORDS, MAX_RECALL_TOTAL_BYTES,
};
use crate::receipts::{MemoryJournal, MemoryReceipt, PLUGIN_ID};
use corelib::PluginId;
use pluginapi::approval::{
    descriptor_is_valid, ParamSchema, ToolCatalog, ToolDescriptor, MAX_DESCRIPTION_BYTES,
};
use pluginapi::registry::{Activator, Contribution, ContributionKind, Disposable, Registry};
use provider::{ChatMessage, ChatRole};
use std::collections::BTreeSet;
use std::fmt;
use std::path::{Path, PathBuf};

const RECALL_TRUNCATION_MARKER: &str = "\n[... recalled memory truncated]";

/// Opaque project scope value: canonical project directory when possible,
/// otherwise the path as given. Only its digest reaches a provider.
pub fn project_scope_value(project_dir: &Path) -> String {
    match std::fs::canonicalize(project_dir) {
        Ok(path) => path.to_string_lossy().into_owned(),
        Err(_) => project_dir.to_string_lossy().into_owned(),
    }
}

/// The opaque, versioned scope key for a namespace and scope value.
pub fn scope_key(namespace: &str, scope_value: &str) -> ScopeKey {
    let mut material = b"v1\0".to_vec();
    material.extend_from_slice(namespace.as_bytes());
    material.push(0);
    material.extend_from_slice(scope_value.as_bytes());
    ScopeKey::new(format!("v1:{}", fnv1a_128_hex(&material)))
}

/// Configuration for resolving a runtime against a project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryConfig {
    pub session: String,
    pub project_dir: PathBuf,
    pub store_root: PathBuf,
}

impl MemoryConfig {
    pub fn new(
        session: impl Into<String>,
        project_dir: impl Into<PathBuf>,
        store_root: impl Into<PathBuf>,
    ) -> Self {
        Self {
            session: session.into(),
            project_dir: project_dir.into(),
            store_root: store_root.into(),
        }
    }
}

/// One recalled record held for the session. `labeled_content` is the
/// exact wrapper injected as a user-role message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecalledRecord {
    pub slot: String,
    pub namespace: String,
    pub id: Option<String>,
    pub content: String,
    pub source: Option<MemorySource>,
}

impl RecalledRecord {
    /// The labeled user-message content: host-generated attribution
    /// wrapper around provider content (untrusted data).
    pub fn labeled_content(&self) -> String {
        let mut attributes = format!(
            "slot=\"{}\" namespace=\"{}\"",
            escape_attribute(&self.slot),
            escape_attribute(&self.namespace)
        );
        if let Some(id) = &self.id {
            attributes.push_str(&format!(" id=\"{}\"", escape_attribute(id)));
        }
        if let Some(source) = &self.source {
            attributes.push_str(&format!(
                " source=\"{}\"",
                escape_attribute(&source.citation())
            ));
        }
        format!(
            "<recalled-memory {attributes}>\n{}\n</recalled-memory>",
            self.content
        )
    }

    /// The injected chat message: always `role = User`, never `System`.
    pub fn to_chat_message(&self) -> ChatMessage {
        ChatMessage {
            role: ChatRole::User,
            content: self.labeled_content(),
            tool_call_id: None,
            tool_calls: Vec::new(),
            images: Vec::new(),
        }
    }
}

/// One clear turn context supplied by the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnContext {
    pub session: String,
    pub turn: u64,
    pub input: String,
    pub messages: Vec<MemoryMessage>,
    pub source_sequence: Option<u64>,
}

impl TurnContext {
    pub fn new(
        session: impl Into<String>,
        turn: u64,
        input: impl Into<String>,
        messages: Vec<MemoryMessage>,
        source_sequence: Option<u64>,
    ) -> Self {
        Self {
            session: session.into(),
            turn,
            input: input.into(),
            messages,
            source_sequence,
        }
    }
}

#[derive(Debug, Clone)]
struct BoundTool {
    key: String,
    qualified: String,
    description: String,
    params: ParamSchema,
}

struct BoundSlot {
    declaration: SlotDeclaration,
    namespace: String,
    scope_key: ScopeKey,
    provider: Box<dyn MemoryProvider>,
    tools: Vec<BoundTool>,
}

#[derive(Debug, Clone)]
struct ActiveTurn {
    session: String,
    turn: u64,
    source_sequence: Option<u64>,
}

/// The session's memory runtime: bound active slots, recalled records,
/// optional receipt journal, and the active turn's tool context.
pub struct MemoryRuntime {
    slots: Vec<BoundSlot>,
    recalled: Vec<RecalledRecord>,
    active: Option<ActiveTurn>,
    receipts: Option<MemoryJournal>,
}

impl fmt::Debug for MemoryRuntime {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MemoryRuntime")
            .field(
                "slots",
                &self
                    .slots
                    .iter()
                    .map(|slot| slot.declaration.name.clone())
                    .collect::<Vec<_>>(),
            )
            .field("recalled", &self.recalled.len())
            .field("receipts", &self.receipts.is_some())
            .finish_non_exhaustive()
    }
}

impl MemoryRuntime {
    /// An empty runtime (no slots); the inert default for projects with no
    /// slot declarations or an untrusted project.
    pub fn disabled() -> Self {
        Self {
            slots: Vec::new(),
            recalled: Vec::new(),
            active: None,
            receipts: None,
        }
    }

    /// Resolves declarations into bound slots. Off slots are skipped (the
    /// provider is still required to exist in the registry, so a typo is
    /// caught); active slots construct their provider, resolve the opaque
    /// scope key, and snapshot provider tools into the session catalog.
    pub fn resolve(
        declarations: &SlotSet,
        config: &MemoryConfig,
        registry: &ProviderRegistry,
    ) -> Result<Self, String> {
        let project_value = project_scope_value(&config.project_dir);
        let mut slots = Vec::new();
        let mut seen_tools = BTreeSet::new();
        for declaration in &declarations.slots {
            if !registry.contains(&declaration.provider) {
                return Err(format!(
                    "slot {}: unknown provider {:?}",
                    declaration.name, declaration.provider
                ));
            }
            let scope_value = match &declaration.scope {
                ScopeSpec::Off => continue,
                ScopeSpec::Project => project_value.clone(),
                ScopeSpec::Fixed(value) => value.clone(),
            };
            let namespace = declaration.effective_namespace().to_string();
            let key = scope_key(&namespace, &scope_value);
            let scope = MemoryScope {
                key: key.clone(),
                namespace: namespace.clone(),
            };
            let mut provider = registry
                .create(&declaration.provider)
                .map_err(|error| format!("slot {}: {error}", declaration.name))?;
            let tools_ctx = MemoryToolsContext {
                slot: declaration.name.clone(),
                namespace: namespace.clone(),
                scope: scope.clone(),
                session: config.session.clone(),
            };
            let provider_tools = provider
                .tools(&tools_ctx)
                .map_err(|error| format!("slot {}: tools failed: {error}", declaration.name))?;
            let mut tools = Vec::new();
            for tool in provider_tools {
                if !valid_tool_key(&tool.name) {
                    return Err(format!(
                        "slot {}: invalid provider tool name {:?}",
                        declaration.name, tool.name
                    ));
                }
                let qualified = format!("{}__{}", declaration.name, tool.name);
                if qualified.len() > MAX_QUALIFIED_TOOL_BYTES {
                    return Err(format!(
                        "slot {}: qualified tool name {qualified:?} exceeds {MAX_QUALIFIED_TOOL_BYTES} bytes",
                        declaration.name
                    ));
                }
                if !seen_tools.insert(qualified.clone()) {
                    return Err(format!("duplicate memory tool {qualified:?}"));
                }
                let description = qualify_description(&declaration.description, &tool.description);
                let descriptor = ToolDescriptor {
                    name: qualified.clone(),
                    description: description.clone(),
                    params: tool.params.clone(),
                    shaping: Default::default(),
                };
                if !descriptor_is_valid(&descriptor) {
                    return Err(format!(
                        "slot {}: tool {:?} has an invalid descriptor (name, description 1..={MAX_DESCRIPTION_BYTES} bytes, or schema)",
                        declaration.name, tool.name
                    ));
                }
                tools.push(BoundTool {
                    key: tool.name,
                    qualified,
                    description,
                    params: tool.params,
                });
            }
            slots.push(BoundSlot {
                declaration: declaration.clone(),
                namespace,
                scope_key: key,
                provider,
                tools,
            });
        }
        Ok(Self {
            slots,
            recalled: Vec::new(),
            active: None,
            receipts: None,
        })
    }

    /// Attaches the session's receipt journal; subsequent successful
    /// captures and provider tool calls append `eve/memory-receipt-v0`.
    pub fn attach_receipts(&mut self, journal: MemoryJournal) {
        self.receipts = Some(journal);
    }

    pub fn has_slots(&self) -> bool {
        !self.slots.is_empty()
    }

    pub fn slot_names(&self) -> Vec<String> {
        self.slots
            .iter()
            .map(|slot| slot.declaration.name.clone())
            .collect()
    }

    /// Qualified tool names currently exposed, deterministic order.
    pub fn tool_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .slots
            .iter()
            .flat_map(|slot| slot.tools.iter().map(|tool| tool.qualified.clone()))
            .collect();
        names.sort();
        names
    }

    /// Whether `name` is a currently bound memory provider tool.
    pub fn owns_tool(&self, name: &str) -> bool {
        self.slots
            .iter()
            .any(|slot| slot.tools.iter().any(|tool| tool.qualified == name))
    }

    /// Projects the bound provider tools into the host's validated tool
    /// catalog under the `memory` plugin id.
    pub fn catalog(&self) -> Result<ToolCatalog, String> {
        let mut descriptors = Vec::new();
        let mut contributions = Vec::new();
        for slot in &self.slots {
            for tool in &slot.tools {
                descriptors.push(ToolDescriptor {
                    name: tool.qualified.clone(),
                    description: tool.description.clone(),
                    params: tool.params.clone(),
                    shaping: Default::default(),
                });
                contributions.push(Contribution {
                    models: Vec::new(),
                    kind: ContributionKind::Tool,
                    name: tool.qualified.clone(),
                });
            }
        }
        if contributions.is_empty() {
            return Ok(ToolCatalog::default());
        }
        let mut registry = Registry::new();
        let plugin = PluginId::new(PLUGIN_ID).expect("static memory plugin id");
        let staged = registry
            .stage(plugin, contributions)
            .map_err(|error| format!("memory tools stage: {error}"))?;
        let activators: Vec<Activator> = staged
            .manifest()
            .contributions
            .iter()
            .map(|_| {
                let activator: Activator =
                    Box::new(|| Ok(Box::new(MemoryToolHandle) as Box<dyn Disposable>));
                activator
            })
            .collect();
        registry
            .activate(staged, activators)
            .map_err(|error| format!("memory tools activate: {error}"))?;
        ToolCatalog::build(&registry, descriptors)
            .map_err(|error| format!("memory catalog build: {error}"))
    }

    /// Runs `recall` for every active slot at `turn.started`, updates the
    /// session's recalled set under each slot's supersede mode, and makes
    /// the turn context active for provider tool calls. A provider recall
    /// failure fails the turn before any model call and leaves the
    /// previous recalled set intact.
    pub fn begin_turn(&mut self, ctx: TurnContext) -> Result<(), String> {
        let mut next = self.recalled.clone();
        for slot in &mut self.slots {
            let operation = operation_context(
                slot,
                &ctx.session,
                ctx.turn,
                &ctx.input,
                Phase::TurnStarted,
                &ctx.messages,
                ctx.source_sequence,
            );
            let messages = slot.provider.recall(&operation).map_err(|error| {
                format!(
                    "memory slot {}: recall failed: {error}",
                    slot.declaration.name
                )
            })?;
            apply_recall(
                &mut next,
                &slot.declaration.name,
                &slot.namespace,
                &messages,
                slot.declaration.supersede,
            );
            enforce_recall_bounds(&mut next);
        }
        self.recalled = next;
        self.active = Some(ActiveTurn {
            session: ctx.session,
            turn: ctx.turn,
            source_sequence: ctx.source_sequence,
        });
        Ok(())
    }

    /// The session's recalled records in injection order.
    pub fn recalled(&self) -> &[RecalledRecord] {
        &self.recalled
    }

    /// Recalled records projected to labeled user-role chat messages.
    /// Every message has `role = User`, never `System`.
    pub fn injected_messages(&self) -> Vec<ChatMessage> {
        self.recalled
            .iter()
            .map(RecalledRecord::to_chat_message)
            .collect()
    }

    /// Drops the session's recalled set (`/clear`). Provider stores are
    /// untouched, so the next turn recalls again.
    pub fn clear_recalled(&mut self) {
        self.recalled.clear();
    }

    /// Clears the active turn context (no provider tool call may run
    /// outside a started turn).
    pub fn end_turn(&mut self) {
        self.active = None;
    }

    /// Runs `capture` for every active slot after a committed model round,
    /// appends a capture receipt per successful slot when a journal is
    /// attached, and returns the collected errors (providers continue past
    /// one slot's failure). Errors never rewrite the committed turn.
    pub fn capture_turn(
        &mut self,
        ctx: &TurnContext,
        messages: &[MemoryMessage],
    ) -> Result<(), String> {
        let source_sequence = ctx.source_sequence.or_else(|| {
            self.active
                .as_ref()
                .and_then(|active| active.source_sequence)
        });
        let bounded = bound_messages(messages);
        let bytes = bounded
            .iter()
            .map(|message| message.content.len())
            .sum::<usize>();
        let mut errors = Vec::new();
        let mut pending_receipts = Vec::new();
        for slot in &mut self.slots {
            let operation = operation_context(
                slot,
                &ctx.session,
                ctx.turn,
                &ctx.input,
                Phase::TurnCompleted,
                &bounded,
                source_sequence,
            );
            match slot.provider.capture(&operation) {
                Ok(()) => {
                    if self.receipts.is_some() {
                        pending_receipts.push(MemoryReceipt::Capture {
                            slot: slot.declaration.name.clone(),
                            namespace: slot.namespace.clone(),
                            scope_key: slot.scope_key.as_str().to_string(),
                            operation_id: operation.operation_id,
                            source_sequence,
                            turn: ctx.turn,
                            messages: bounded.len() as u64,
                            bytes: bytes as u64,
                        });
                    }
                }
                Err(error) => errors.push(format!(
                    "memory slot {}: capture failed: {error}",
                    slot.declaration.name
                )),
            }
        }
        if let Some(journal) = self.receipts.as_mut() {
            for receipt in pending_receipts {
                if let Err(error) = journal.append(&receipt) {
                    errors.push(format!("memory receipt not journaled: {error}"));
                    break;
                }
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("; "))
        }
    }

    /// Executes one admitted `<slot>__<tool>` provider tool call under the
    /// active turn context and appends a tool receipt on success.
    pub fn execute_tool(&mut self, name: &str, args: &[u8]) -> Result<Vec<u8>, String> {
        let Some(active) = self.active.clone() else {
            return Err("memory tool called outside a started turn".to_string());
        };
        let mut found = None;
        for (index, slot) in self.slots.iter().enumerate() {
            if let Some(tool) = slot.tools.iter().find(|tool| tool.qualified == name) {
                found = Some((index, tool.key.clone()));
                break;
            }
        }
        let Some((index, tool_key)) = found else {
            return Err(format!("unknown memory tool {name:?}"));
        };
        let (slot_name, namespace, scope_key) = {
            let slot = &self.slots[index];
            (
                slot.declaration.name.clone(),
                slot.namespace.clone(),
                slot.scope_key.as_str().to_string(),
            )
        };
        let operation_id = format!(
            "{}:{}:tool:{}:{}",
            active.session, active.turn, slot_name, tool_key
        );
        let call_ctx = {
            let slot = &self.slots[index];
            MemoryToolCallContext {
                slot: slot.declaration.name.clone(),
                namespace: slot.namespace.clone(),
                scope: MemoryScope {
                    key: slot.scope_key.clone(),
                    namespace: slot.namespace.clone(),
                },
                session: active.session.clone(),
                turn: active.turn,
                operation_id: operation_id.clone(),
                source_sequence: active.source_sequence,
            }
        };
        let output = {
            let slot = &mut self.slots[index];
            slot.provider
                .execute_tool(&call_ctx, &tool_key, args)
                .map_err(|error| format!("memory slot {slot_name}: {error}"))?
        };
        if let Some(journal) = self.receipts.as_mut() {
            let receipt = MemoryReceipt::Tool {
                slot: slot_name,
                namespace,
                scope_key,
                operation_id,
                tool: tool_key,
                source_sequence: active.source_sequence,
                turn: active.turn,
                args_digest: fnv1a_128_hex(args),
                bytes: output.len() as u64,
            };
            journal
                .append(&receipt)
                .map_err(|error| format!("memory receipt not journaled: {error}"))?;
        }
        Ok(output)
    }
}

struct MemoryToolHandle;

impl fmt::Debug for MemoryToolHandle {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("MemoryToolHandle")
    }
}

impl Disposable for MemoryToolHandle {
    fn describe(&self) -> String {
        "memory provider tool".to_string()
    }

    fn dispose(self: Box<Self>) -> Result<(), String> {
        Ok(())
    }
}

fn qualify_description(slot_description: &str, provider_description: &str) -> String {
    let combined = if slot_description.trim().is_empty() {
        provider_description.trim().to_string()
    } else if provider_description.trim().is_empty() {
        slot_description.trim().to_string()
    } else {
        format!(
            "{}: {}",
            slot_description.trim(),
            provider_description.trim()
        )
    };
    if combined.len() <= MAX_DESCRIPTION_BYTES {
        return combined;
    }
    let mut end = MAX_DESCRIPTION_BYTES;
    while end > 0 && !combined.is_char_boundary(end) {
        end -= 1;
    }
    combined[..end].to_string()
}

fn operation_context(
    slot: &BoundSlot,
    session: &str,
    turn: u64,
    input: &str,
    phase: Phase,
    messages: &[MemoryMessage],
    source_sequence: Option<u64>,
) -> MemoryOperationContext {
    let scope = MemoryScope {
        key: slot.scope_key.clone(),
        namespace: slot.namespace.clone(),
    };
    MemoryOperationContext {
        phase,
        slot: slot.declaration.name.clone(),
        namespace: slot.namespace.clone(),
        scope,
        session: session.to_string(),
        turn,
        operation_id: format!(
            "{session}:{turn}:{}:{}",
            phase.word(),
            slot.declaration.name
        ),
        input: input.to_string(),
        messages: bound_messages(messages),
        source_sequence,
        supersede: slot.declaration.supersede,
    }
}

fn bound_messages(messages: &[MemoryMessage]) -> Vec<MemoryMessage> {
    if messages.is_empty() {
        return Vec::new();
    }
    let mut kept: Vec<MemoryMessage> = Vec::new();
    let mut used = 0usize;
    for message in messages.iter().rev().take(MAX_CAPTURE_MESSAGES) {
        let mut content = if message.content.len() > MAX_CAPTURE_BYTES {
            truncate_utf8(&message.content, MAX_CAPTURE_BYTES).to_string()
        } else {
            message.content.clone()
        };
        if used + content.len() > MAX_CAPTURE_BYTES && !kept.is_empty() {
            break;
        }
        if used + content.len() > MAX_CAPTURE_BYTES {
            content = truncate_utf8(&content, MAX_CAPTURE_BYTES).to_string();
        }
        used += content.len();
        kept.push(MemoryMessage {
            role: message.role,
            content,
        });
    }
    kept.reverse();
    kept
}

fn truncate_utf8(text: &str, cap: usize) -> &str {
    if text.len() <= cap {
        return text;
    }
    let mut end = cap;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn bound_recall_content(content: &str) -> String {
    if content.len() <= MAX_RECALL_MESSAGE_BYTES {
        return content.to_string();
    }
    let marker = RECALL_TRUNCATION_MARKER;
    let budget = MAX_RECALL_MESSAGE_BYTES.saturating_sub(marker.len());
    let mut out = truncate_utf8(content, budget).to_string();
    out.push_str(marker);
    out
}

fn bound_recall_id(id: &str) -> String {
    truncate_utf8(id, MAX_RECALL_ID_BYTES).to_string()
}

fn apply_recall(
    recalled: &mut Vec<RecalledRecord>,
    slot: &str,
    namespace: &str,
    messages: &[RecallMessage],
    supersede: Supersede,
) {
    for message in messages {
        let content = bound_recall_content(&message.content);
        let id = message.id.as_deref().map(bound_recall_id);
        if content.is_empty() {
            if let Some(id) = &id {
                recalled.retain(|record| {
                    !(record.slot == slot && record.id.as_deref() == Some(id.as_str()))
                });
            }
            continue;
        }
        let record = RecalledRecord {
            slot: slot.to_string(),
            namespace: namespace.to_string(),
            id: id.clone(),
            content,
            source: message.source.clone(),
        };
        match &id {
            Some(id) => {
                if let Some(position) = recalled.iter().position(|existing| {
                    existing.slot == slot && existing.id.as_deref() == Some(id.as_str())
                }) {
                    if recalled[position].content == record.content {
                        // Identical content leaves the earlier copy in place.
                    } else if supersede == Supersede::Hide {
                        recalled[position] = record;
                    } else {
                        recalled.push(record);
                    }
                } else {
                    recalled.push(record);
                }
            }
            None => recalled.push(record),
        }
    }
}

fn enforce_recall_bounds(recalled: &mut Vec<RecalledRecord>) {
    while recalled.len() > MAX_RECALL_RECORDS {
        recalled.remove(0);
    }
    let mut total: usize = recalled.iter().map(|record| record.content.len()).sum();
    while total > MAX_RECALL_TOTAL_BYTES && !recalled.is_empty() {
        let removed = recalled.remove(0);
        total -= removed.content.len();
    }
}

fn escape_attribute(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            other => out.push(other),
        }
    }
    out
}
