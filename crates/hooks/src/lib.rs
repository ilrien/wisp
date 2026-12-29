//! Agent-policy interposition hooks: [`HookChain`] runs ordered
//! pre/post-tool and turn-boundary hooks through the public
//! plugin paths only — [`Supervisor::call`] (permission and
//! advisory, with a deadline), [`Supervisor::control_for`] +
//! [`ChildControl::try_notify`] (observers, never waited).
//! [`HookExecutor`] and [`SteeringProvider`] interpose via the
//! public [`ToolExecutor`] and [`Provider`] traits: `loop`
//! is untouched.

use std::fmt;
use std::time::Duration;

use corelib::ids::{PluginId, SessionId};
use looplib::{Provider, ProviderEvent, ToolError, ToolExecutor};
/// Hook failure classes (re-exported: chain declarations name
/// the registry-authoritative class).
pub use pluginapi::registry::HookClass;
use pluginapi::registry::Registry;
use supervise::{SuperviseError, Supervisor};
pub use tasks::{
    TaskCancelled, TaskContext, TaskError, TaskId, TaskLimits, TaskManager, TaskReport, TaskStatus,
};

use crate::wire::{PreVerdict, SessionReply};

pub mod declaration;
pub mod fact;
pub mod receipt;
pub mod retire;
pub mod wire;

pub use declaration::{
    class_word, discover_all, parse_declaration, read_declaration, DeclError, HookDeclaration,
    HookDiscovery, HookSet, HOOKS_DIR, MAX_BODY_BYTES, MAX_DESCRIPTION_BYTES, MAX_HOOK_FILE_BYTES,
    MAX_NAME_BYTES,
};
pub use fact::{ChannelScope, ChannelScopeKind, EventMap, FactName, HookFact};
pub use receipt::{
    read_receipts, validate_receipt, HookReceipt, ReceiptJournal, ReceiptKind, ReceiptOutcome,
    ReceiptRecord, ReceiptSink, HOOK_RECEIPTS_DIR, MAX_RECEIPT_BYTES, MAX_SESSION_RECEIPTS,
    RECEIPT_PLUGIN, RECEIPT_SCHEMA, RECEIPT_VERSION,
};
pub use retire::{read_retirements, RetireJournal, Retirement, RETIRE_PLUGIN, RETIRE_SCHEMA};

/// First error records kept; overflow is counted, never grown.
pub const MAX_HOOK_ERRORS: usize = 128;
/// Hook-supplied text (reasons, notes) is truncated to this many
/// chars: diagnostic heads, never unbounded plugin text.
pub const MAX_HOOK_TEXT_CHARS: usize = 300;
/// Session event identifiers and free-text fields are capped before a
/// supervised frame is built.
pub const MAX_SESSION_FIELD_BYTES: usize = 128;
/// Session event failure heads are capped independently of hook notes.
pub const MAX_SESSION_ERROR_BYTES: usize = 512;

/// Per-hook call deadline (permission + advisory). Observers use
/// no deadline: they are never waited on.
#[derive(Debug, Clone, Copy)]
pub struct HookConfig {
    /// Deadline per `hook/*` round-trip.
    pub hook_deadline: Duration,
}

impl Default for HookConfig {
    fn default() -> Self {
        HookConfig {
            hook_deadline: Duration::from_secs(5),
        }
    }
}

/// Interposition point (for error provenance).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookPoint {
    PreTool,
    PostTool,
    Turn,
    Session,
}

/// How a hook invocation failed (for the error log).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    /// A permission hook denied (fail-closed verdict, not a fault).
    Denied,
    /// The hook call exceeded its deadline.
    Timeout,
    /// Transport death or any other supervisor fault.
    Transport,
    /// Ordinary plugin error response (`CallFailure`).
    Plugin,
    /// Unparseable hook reply (strict-shape violation).
    Malformed,
}

impl ErrorKind {
    /// The bounded word a receipt carries for a failed invocation.
    pub const fn word(self) -> &'static str {
        match self {
            Self::Denied => "denied",
            Self::Timeout => "timeout",
            Self::Transport => "transport",
            Self::Plugin => "plugin",
            Self::Malformed => "malformed",
        }
    }
}

/// One recorded hook failure (bounded text, no payloads).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookError {
    /// Hook subscription name.
    pub hook: String,
    /// Point that invoked it.
    pub point: HookPoint,
    /// Failure class.
    pub kind: ErrorKind,
}

/// Chain-build refusal (before any spawn or call).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildError {
    /// No committed hook subscription under that name.
    UnknownHook(String),
    /// Caller-declared class differs from the registered class.
    ClassMismatch {
        name: String,
        declared: HookClass,
        registered: HookClass,
    },
    /// A permission hook cannot fail closed on hangs without a
    /// deadline.
    PermissionWithoutDeadline(String),
    /// Two declarations in one set claim the same hook name.
    DuplicateHook(String),
    /// A declaration tried to make a permission hook an event-map
    /// subscriber; permission hooks are admission gates only.
    EventMapPermission(String),
}

impl fmt::Display for BuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BuildError::UnknownHook(name) => write!(f, "unknown hook subscription: {name}"),
            BuildError::ClassMismatch {
                name,
                declared,
                registered,
            } => write!(
                f,
                "hook {name}: declared {declared:?}, registered {registered:?}"
            ),
            BuildError::PermissionWithoutDeadline(name) => {
                write!(f, "permission hook {name} requires a nonzero hook_deadline")
            }
            BuildError::DuplicateHook(name) => {
                write!(f, "duplicate hook declaration: {name}")
            }
            BuildError::EventMapPermission(name) => {
                write!(
                    f,
                    "hook {name}: permission hooks are admission gates and cannot be \
                     declared as event-map hooks"
                )
            }
        }
    }
}

impl std::error::Error for BuildError {}

pub(crate) fn head(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        if out.len() >= MAX_HOOK_TEXT_CHARS {
            break;
        }
        match ch {
            c if c.is_ascii_graphic() || c == ' ' => out.push(c),
            _ => out.push(' '),
        }
    }
    out
}

fn resolve_entry(
    registry: &Registry,
    name: &str,
    declared: HookClass,
    config: HookConfig,
    events: EventMap,
    channel: ChannelScope,
) -> Result<HookEntry, BuildError> {
    let plugin = registry
        .hook_owner(name)
        .cloned()
        .ok_or_else(|| BuildError::UnknownHook(name.to_string()))?;
    let registered = registry
        .hook_class(name)
        .ok_or_else(|| BuildError::UnknownHook(name.to_string()))?;
    if declared != registered {
        return Err(BuildError::ClassMismatch {
            name: name.to_string(),
            declared,
            registered,
        });
    }
    if declared == HookClass::Permission && config.hook_deadline.is_zero() {
        return Err(BuildError::PermissionWithoutDeadline(name.to_string()));
    }
    Ok(HookEntry {
        name: name.to_string(),
        class: declared,
        plugin,
        events,
        channel,
    })
}

struct HookEntry {
    name: String,
    class: HookClass,
    plugin: PluginId,
    events: EventMap,
    channel: ChannelScope,
}

impl fmt::Debug for HookEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HookEntry")
            .field("name", &self.name)
            .field("class", &self.class)
            .field("plugin", &self.plugin)
            .field("events", &self.events)
            .field("channel", &self.channel)
            .finish()
    }
}

/// One host-observable session lifecycle fact. Session events are metadata
/// only: durable journal facts remain authoritative and task output stays in
/// the host-owned [`TaskReport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionEvent {
    /// The host opened a session and is ready to run.
    Started { session: SessionId },
    /// A provider turn is about to begin.
    TurnStarted { session: SessionId, turn: u32 },
    /// A tool executor returned a terminal result.
    ToolCompleted {
        session: SessionId,
        tool: String,
        ok: bool,
    },
    /// A provider/loop turn reached its boundary.
    TurnCompleted {
        session: SessionId,
        turn: u32,
        outcome: String,
    },
    /// A bounded background task reached a terminal report.
    TaskCompleted {
        session: SessionId,
        task: TaskId,
        label: String,
        status: TaskStatus,
        output_bytes: usize,
        error: Option<String>,
    },
    /// The host closed the session after all owned tasks were reaped.
    Finished { session: SessionId, outcome: String },
}

impl SessionEvent {
    fn session(&self) -> &SessionId {
        match self {
            Self::Started { session }
            | Self::TurnStarted { session, .. }
            | Self::ToolCompleted { session, .. }
            | Self::TurnCompleted { session, .. }
            | Self::TaskCompleted { session, .. }
            | Self::Finished { session, .. } => session,
        }
    }
}

/// Advisory note attached by one hook (chain order preserved).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookNote {
    /// Hook subscription name (provenance).
    pub hook: String,
    /// Hook-supplied text (bounded to [`MAX_HOOK_TEXT_CHARS`]).
    pub note: String,
}

/// Outcome of one fact dispatch: advisory notes in chain order plus the
/// retirement verdict, when a hook retired the session.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FactOutcome {
    pub notes: Vec<HookNote>,
    pub retirement: Option<Retirement>,
}

/// Alias for the six v0 session-event dispatch outcome.
pub type SessionEventOutcome = FactOutcome;

/// Pre-tool verdict for one dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreDecision {
    /// Every permission hook allowed; advisory notes in order.
    Allow { notes: Vec<HookNote> },
    /// A permission hook denied or failed (fail-closed).
    Deny { reason: String },
}

/// Turn steering for one boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Steer {
    /// Keep going; advisory notes in order.
    Continue { notes: Vec<HookNote> },
    /// End the run (a stop note, if any, is dropped: the run is
    /// over and notes ride the provider stream, which stops).
    Stop,
}

/// Ordered hook dispatcher over supervised subprocesses. One
/// chain serves one run; construct it per run.
pub struct HookChain<'a> {
    supervisor: &'a mut Supervisor,
    entries: Vec<HookEntry>,
    config: HookConfig,
    session: Option<SessionId>,
    retirement: Option<Retirement>,
    errors: Vec<HookError>,
    dropped_errors: u64,
    receipts: Option<&'a mut dyn ReceiptSink>,
    receipt_failures: Vec<String>,
    dropped_receipt_failures: u64,
}

impl<'a> HookChain<'a> {
    /// Resolves `hooks` (name + caller-declared class, in chain
    /// order) through the registry: every name must hold a
    /// committed hook subscription of the SAME class, otherwise
    /// this refuses before any spawn or call.
    pub fn build(
        supervisor: &'a mut Supervisor,
        registry: &Registry,
        hooks: &[(String, HookClass)],
        config: HookConfig,
    ) -> Result<Self, BuildError> {
        let mut entries = Vec::with_capacity(hooks.len());
        for (name, declared) in hooks {
            entries.push(resolve_entry(
                registry,
                name,
                *declared,
                config,
                EventMap::any(),
                ChannelScope::Any,
            )?);
        }
        Ok(HookChain {
            supervisor,
            entries,
            config,
            session: None,
            retirement: None,
            errors: Vec::new(),
            dropped_errors: 0,
            receipts: None,
            receipt_failures: Vec::new(),
            dropped_receipt_failures: 0,
        })
    }

    /// Builds a chain from declared hook files (v1 event maps and channel
    /// scopes). Disabled declarations are skipped; duplicate names and
    /// permission-class declarations refuse before any spawn or call.
    /// Every enabled name must hold a committed hook contribution of the
    /// declared class, exactly like [`HookChain::build`].
    pub fn build_declared(
        supervisor: &'a mut Supervisor,
        registry: &Registry,
        declarations: &[HookDeclaration],
        config: HookConfig,
    ) -> Result<Self, BuildError> {
        let mut entries = Vec::with_capacity(declarations.len());
        let mut seen: Vec<&str> = Vec::with_capacity(declarations.len());
        for declaration in declarations {
            if declaration.class == HookClass::Permission {
                return Err(BuildError::EventMapPermission(declaration.name.clone()));
            }
            if seen.contains(&declaration.name.as_str()) {
                return Err(BuildError::DuplicateHook(declaration.name.clone()));
            }
            seen.push(declaration.name.as_str());
            if !declaration.enabled {
                continue;
            }
            entries.push(resolve_entry(
                registry,
                &declaration.name,
                declaration.class,
                config,
                declaration.events.clone(),
                declaration.channel.clone(),
            )?);
        }
        Ok(HookChain {
            supervisor,
            entries,
            config,
            session: None,
            retirement: None,
            errors: Vec::new(),
            dropped_errors: 0,
            receipts: None,
            receipt_failures: Vec::new(),
            dropped_receipt_failures: 0,
        })
    }

    /// Builds one chain from both sources: user-config subscriptions in
    /// config order, then declared hook files in declaration order.
    /// Refuses a name declared by both sources, duplicates inside one
    /// set, and permission declarations before any spawn or call.
    pub fn build_composed(
        supervisor: &'a mut Supervisor,
        registry: &Registry,
        hooks: &[(String, HookClass)],
        declarations: &[HookDeclaration],
        config: HookConfig,
    ) -> Result<Self, BuildError> {
        for (name, _) in hooks {
            if declarations
                .iter()
                .any(|declaration| declaration.name == *name)
            {
                return Err(BuildError::DuplicateHook(name.clone()));
            }
        }
        let mut seen: Vec<&str> = Vec::with_capacity(declarations.len());
        for declaration in declarations {
            if declaration.class == HookClass::Permission {
                return Err(BuildError::EventMapPermission(declaration.name.clone()));
            }
            if seen.contains(&declaration.name.as_str()) {
                return Err(BuildError::DuplicateHook(declaration.name.clone()));
            }
            seen.push(declaration.name.as_str());
        }
        let mut entries = Vec::with_capacity(hooks.len() + declarations.len());
        for (name, declared) in hooks {
            entries.push(resolve_entry(
                registry,
                name,
                *declared,
                config,
                EventMap::any(),
                ChannelScope::Any,
            )?);
        }
        for declaration in declarations {
            if !declaration.enabled {
                continue;
            }
            entries.push(resolve_entry(
                registry,
                &declaration.name,
                declaration.class,
                config,
                declaration.events.clone(),
                declaration.channel.clone(),
            )?);
        }
        Ok(HookChain {
            supervisor,
            entries,
            config,
            session: None,
            retirement: None,
            errors: Vec::new(),
            dropped_errors: 0,
            receipts: None,
            receipt_failures: Vec::new(),
            dropped_receipt_failures: 0,
        })
    }

    /// Attaches a receipt sink: every hook invocation writes one
    /// `eve/hook-receipt-v0` record through it. Without a sink the chain
    /// behaves exactly as hooks v1.
    pub fn with_receipts(mut self, sink: &'a mut dyn ReceiptSink) -> Self {
        self.receipts = Some(sink);
        self
    }

    /// Binds lifecycle projections to one session identity. Tool and turn
    /// decorators use this same binding when emitting completion facts.
    pub fn for_session(mut self, session: SessionId) -> Self {
        self.session = Some(session);
        self
    }

    /// The bound lifecycle session, if this chain was configured for one.
    pub fn session(&self) -> Option<&SessionId> {
        self.session.as_ref()
    }

    /// The latched retirement verdict, if an advisory hook returned one.
    pub fn retirement(&self) -> Option<&Retirement> {
        self.retirement.as_ref()
    }

    /// Takes the latched retirement verdict, leaving the chain active (the
    /// runtime owns enforcing the retired state).
    pub fn take_retirement(&mut self) -> Option<Retirement> {
        self.retirement.take()
    }

    /// Recorded hook failures (at most [`MAX_HOOK_ERRORS`]).
    pub fn errors(&self) -> &[HookError] {
        &self.errors
    }

    /// Takes the recorded failures.
    pub fn take_errors(&mut self) -> Vec<HookError> {
        std::mem::take(&mut self.errors)
    }

    /// Failures dropped past [`MAX_HOOK_ERRORS`].
    pub fn dropped_errors(&self) -> u64 {
        self.dropped_errors
    }

    /// Receipt write failures (at most [`MAX_HOOK_ERRORS`]).
    pub fn receipt_failures(&self) -> &[String] {
        &self.receipt_failures
    }

    /// Receipt write failures dropped past [`MAX_HOOK_ERRORS`].
    pub fn dropped_receipt_failures(&self) -> u64 {
        self.dropped_receipt_failures
    }

    fn record(&mut self, error: HookError) {
        if self.errors.len() < MAX_HOOK_ERRORS {
            self.errors.push(error);
        } else {
            self.dropped_errors += 1;
        }
    }

    fn scope_of(&self, index: usize) -> String {
        self.entries[index].channel.describe()
    }

    /// Appends one receipt, recording a bounded failure when the sink
    /// refuses. Returns the failure so a permission path can fail closed.
    fn emit_receipt(&mut self, receipt: HookReceipt) -> Result<(), String> {
        let hook = receipt.hook.clone();
        let result = match self.receipts.as_mut() {
            Some(sink) => sink.append_receipt(&receipt),
            None => return Ok(()),
        };
        match result {
            Ok(_) => Ok(()),
            Err(reason) => {
                let line = format!("{hook}: {}", head(&reason));
                if self.receipt_failures.len() < MAX_HOOK_ERRORS {
                    self.receipt_failures.push(line);
                } else {
                    self.dropped_receipt_failures += 1;
                }
                Err(reason)
            }
        }
    }

    fn call_hook(
        &mut self,
        index: usize,
        point: HookPoint,
        method: &str,
        params: &[u8],
    ) -> Result<Vec<u8>, ErrorKind> {
        let entry = &self.entries[index];
        let bytes =
            match self
                .supervisor
                .call(&entry.plugin, method, params, self.config.hook_deadline)
            {
                Ok(Ok(bytes)) => bytes,
                Ok(Err(_)) => {
                    let kind = ErrorKind::Plugin;
                    self.record(HookError {
                        hook: entry.name.clone(),
                        point,
                        kind,
                    });
                    return Err(kind);
                }
                Err(SuperviseError::CallTimeout { .. }) => {
                    let kind = ErrorKind::Timeout;
                    self.record(HookError {
                        hook: entry.name.clone(),
                        point,
                        kind,
                    });
                    return Err(kind);
                }
                Err(_) => {
                    let kind = ErrorKind::Transport;
                    self.record(HookError {
                        hook: entry.name.clone(),
                        point,
                        kind,
                    });
                    return Err(kind);
                }
            };
        Ok(bytes)
    }

    fn note(&self, index: usize, text: String) -> HookNote {
        HookNote {
            hook: self.entries[index].name.clone(),
            note: head(&text),
        }
    }

    fn malformed(&mut self, index: usize, point: HookPoint) -> ErrorKind {
        self.record(HookError {
            hook: self.entries[index].name.clone(),
            point,
            kind: ErrorKind::Malformed,
        });
        ErrorKind::Malformed
    }

    fn denied(&mut self, index: usize, point: HookPoint) {
        self.record(HookError {
            hook: self.entries[index].name.clone(),
            point,
            kind: ErrorKind::Denied,
        });
    }

    /// Pre-tool interposition: permission hooks in order (first
    /// deny or first failure short-circuits, later hooks never
    /// called), then advisory hooks in order (each fail-open).
    pub fn pre_tool(&mut self, tool: &str, args: &[u8]) -> PreDecision {
        let mut notes = Vec::new();
        let mut order: u32 = 0;
        for index in 0..self.entries.len() {
            if self.entries[index].class != HookClass::Permission {
                continue;
            }
            let hook = self.entries[index].name.clone();
            let scope = self.scope_of(index);
            let params = wire::pre_tool_params(tool, args);
            let invocation_order = order;
            order = order.saturating_add(1);
            let bytes = match self.call_hook(index, HookPoint::PreTool, "hook/pre_tool", &params) {
                Ok(bytes) => bytes,
                // Fail-closed: any hook failure denies.
                Err(kind) => {
                    let receipt = HookReceipt::new(
                        hook.clone(),
                        ReceiptKind::PreTool,
                        "pre_tool",
                        scope,
                        ReceiptOutcome::Error,
                        invocation_order,
                        kind.word(),
                    );
                    if self.emit_receipt(receipt).is_err() {
                        return PreDecision::Deny {
                            reason: format!("hook {hook} receipt failed closed"),
                        };
                    }
                    return PreDecision::Deny {
                        reason: format!("hook {hook} failed closed"),
                    };
                }
            };
            match wire::parse_pre_reply(&bytes) {
                Ok(PreVerdict::Allow { note }) => {
                    let text = note.clone().unwrap_or_default();
                    let receipt = HookReceipt::new(
                        hook.clone(),
                        ReceiptKind::PreTool,
                        "pre_tool",
                        scope,
                        ReceiptOutcome::Allow,
                        invocation_order,
                        &text,
                    );
                    if self.emit_receipt(receipt).is_err() {
                        return PreDecision::Deny {
                            reason: format!("hook {hook} receipt failed closed"),
                        };
                    }
                    if let Some(note) = note {
                        notes.push(self.note(index, note));
                    }
                }
                Ok(PreVerdict::Deny { reason, note }) => {
                    self.denied(index, HookPoint::PreTool);
                    let bounded = head(&reason);
                    let receipt = HookReceipt::new(
                        hook.clone(),
                        ReceiptKind::PreTool,
                        "pre_tool",
                        scope,
                        ReceiptOutcome::Deny,
                        invocation_order,
                        &bounded,
                    );
                    let _ = self.emit_receipt(receipt);
                    if let Some(note) = note {
                        notes.push(self.note(index, note));
                    }
                    return PreDecision::Deny { reason: bounded };
                }
                Err(_) => {
                    self.malformed(index, HookPoint::PreTool);
                    let receipt = HookReceipt::new(
                        hook.clone(),
                        ReceiptKind::PreTool,
                        "pre_tool",
                        scope,
                        ReceiptOutcome::Error,
                        invocation_order,
                        "malformed",
                    );
                    if self.emit_receipt(receipt).is_err() {
                        return PreDecision::Deny {
                            reason: format!("hook {hook} receipt failed closed"),
                        };
                    }
                    return PreDecision::Deny {
                        reason: format!("hook {hook} failed closed"),
                    };
                }
            }
        }
        for index in 0..self.entries.len() {
            if self.entries[index].class != HookClass::Advisory {
                continue;
            }
            let hook = self.entries[index].name.clone();
            let scope = self.scope_of(index);
            let params = wire::pre_tool_params(tool, args);
            let invocation_order = order;
            order = order.saturating_add(1);
            let bytes = match self.call_hook(index, HookPoint::PreTool, "hook/pre_tool", &params) {
                // Fail-open: skip, error already recorded.
                Ok(bytes) => bytes,
                Err(kind) => {
                    let receipt = HookReceipt::new(
                        hook.clone(),
                        ReceiptKind::PreTool,
                        "pre_tool",
                        scope,
                        ReceiptOutcome::Error,
                        invocation_order,
                        kind.word(),
                    );
                    let _ = self.emit_receipt(receipt);
                    continue;
                }
            };
            match wire::parse_pre_reply(&bytes) {
                Ok(PreVerdict::Allow { note }) => {
                    let text = note.clone().unwrap_or_default();
                    let receipt = HookReceipt::new(
                        hook.clone(),
                        ReceiptKind::PreTool,
                        "pre_tool",
                        scope,
                        ReceiptOutcome::Allow,
                        invocation_order,
                        &text,
                    );
                    let _ = self.emit_receipt(receipt);
                    if let Some(note) = note {
                        notes.push(self.note(index, note));
                    }
                }
                Ok(PreVerdict::Deny { reason, note }) => {
                    // An advisory hook cannot veto — the documented
                    // semantics are "ignored except for the error
                    // log" — but folding its deny into the allow arm
                    // silently dropped the one thing that survives:
                    // the record. An advisory hook saying deny is a
                    // fact the operator needs (the hook is misfiled
                    // under the wrong class, or the policy behind it
                    // disagrees with the run), and it was vanishing
                    // with no journal entry and no error line.
                    self.denied(index, HookPoint::PreTool);
                    let receipt = HookReceipt::new(
                        hook.clone(),
                        ReceiptKind::PreTool,
                        "pre_tool",
                        scope,
                        ReceiptOutcome::Deny,
                        invocation_order,
                        &reason,
                    );
                    let _ = self.emit_receipt(receipt);
                    if let Some(note) = note {
                        notes.push(self.note(index, note));
                    }
                }
                Err(_) => {
                    self.malformed(index, HookPoint::PreTool);
                    let receipt = HookReceipt::new(
                        hook.clone(),
                        ReceiptKind::PreTool,
                        "pre_tool",
                        scope,
                        ReceiptOutcome::Error,
                        invocation_order,
                        "malformed",
                    );
                    let _ = self.emit_receipt(receipt);
                }
            }
        }
        PreDecision::Allow { notes }
    }

    /// Post-tool interposition: advisory hooks in order (each
    /// fail-open), then observers notified and never waited on.
    /// Never mutates the tool result; returns advisory notes in
    /// chain order.
    pub fn post_tool(&mut self, tool: &str, ok: bool, output: &[u8]) -> Vec<HookNote> {
        let mut notes = Vec::new();
        let mut order: u32 = 0;
        for index in 0..self.entries.len() {
            if self.entries[index].class != HookClass::Advisory {
                continue;
            }
            let hook = self.entries[index].name.clone();
            let scope = self.scope_of(index);
            let params = wire::post_tool_params(tool, ok, output);
            let invocation_order = order;
            order = order.saturating_add(1);
            let bytes = match self.call_hook(index, HookPoint::PostTool, "hook/post_tool", &params)
            {
                Ok(bytes) => bytes,
                Err(kind) => {
                    let receipt = HookReceipt::new(
                        hook.clone(),
                        ReceiptKind::PostTool,
                        "post_tool",
                        scope,
                        ReceiptOutcome::Error,
                        invocation_order,
                        kind.word(),
                    );
                    let _ = self.emit_receipt(receipt);
                    continue;
                }
            };
            match wire::parse_post_reply(&bytes) {
                Ok(note) => {
                    let text = note.clone().unwrap_or_default();
                    let receipt = HookReceipt::new(
                        hook.clone(),
                        ReceiptKind::PostTool,
                        "post_tool",
                        scope,
                        ReceiptOutcome::Allow,
                        invocation_order,
                        &text,
                    );
                    let _ = self.emit_receipt(receipt);
                    if let Some(note) = note {
                        notes.push(self.note(index, note));
                    }
                }
                Err(_) => {
                    self.malformed(index, HookPoint::PostTool);
                    let receipt = HookReceipt::new(
                        hook.clone(),
                        ReceiptKind::PostTool,
                        "post_tool",
                        scope,
                        ReceiptOutcome::Error,
                        invocation_order,
                        "malformed",
                    );
                    let _ = self.emit_receipt(receipt);
                }
            }
        }
        let body = wire::observe_event("post_tool", Some(tool), None, None);
        self.notify_observers(HookPoint::PostTool, &body, "post_tool", &mut order);
        notes
    }

    /// Turn-boundary steering: advisory hooks in order; the first
    /// `stop` short-circuits (like deny). Hook failure counts as
    /// `continue` without note (fail-open). Observers are
    /// notified of every boundary.
    pub fn turn(&mut self, turn_no: u32, outcome: &str) -> Steer {
        let mut notes = Vec::new();
        let mut order: u32 = 0;
        for index in 0..self.entries.len() {
            if self.entries[index].class != HookClass::Advisory {
                continue;
            }
            let hook = self.entries[index].name.clone();
            let scope = self.scope_of(index);
            let params = wire::turn_params(turn_no, outcome);
            let invocation_order = order;
            order = order.saturating_add(1);
            let bytes = match self.call_hook(index, HookPoint::Turn, "hook/turn", &params) {
                Ok(bytes) => bytes,
                Err(kind) => {
                    let receipt = HookReceipt::new(
                        hook.clone(),
                        ReceiptKind::Turn,
                        "turn",
                        scope,
                        ReceiptOutcome::Error,
                        invocation_order,
                        kind.word(),
                    );
                    let _ = self.emit_receipt(receipt);
                    continue;
                }
            };
            match wire::parse_turn_reply(&bytes) {
                Ok(wire::TurnReply::Continue { note }) => {
                    let text = note.clone().unwrap_or_default();
                    let receipt = HookReceipt::new(
                        hook.clone(),
                        ReceiptKind::Turn,
                        "turn",
                        scope,
                        ReceiptOutcome::Allow,
                        invocation_order,
                        &text,
                    );
                    let _ = self.emit_receipt(receipt);
                    if let Some(note) = note {
                        notes.push(self.note(index, note));
                    }
                }
                Ok(wire::TurnReply::Stop { note }) => {
                    let text = note.unwrap_or_else(|| "stop".to_string());
                    let receipt = HookReceipt::new(
                        hook.clone(),
                        ReceiptKind::Turn,
                        "turn",
                        scope,
                        ReceiptOutcome::Deny,
                        invocation_order,
                        &text,
                    );
                    let _ = self.emit_receipt(receipt);
                    let body = wire::observe_event("turn", None, Some(turn_no), None);
                    self.notify_observers(HookPoint::Turn, &body, "turn", &mut order);
                    return Steer::Stop;
                }
                Err(_) => {
                    self.malformed(index, HookPoint::Turn);
                    let receipt = HookReceipt::new(
                        hook.clone(),
                        ReceiptKind::Turn,
                        "turn",
                        scope,
                        ReceiptOutcome::Error,
                        invocation_order,
                        "malformed",
                    );
                    let _ = self.emit_receipt(receipt);
                }
            }
        }
        let body = wire::observe_event("turn", None, Some(turn_no), None);
        self.notify_observers(HookPoint::Turn, &body, "turn", &mut order);
        Steer::Continue { notes }
    }

    /// Projects one session lifecycle fact. Advisory hooks receive a
    /// bounded `hook/session` call and may attach a note or return a
    /// retire verdict; observer hooks receive the same body through the
    /// existing non-blocking `hook/observe` notification. Permission hooks
    /// are intentionally not invoked: lifecycle facts are observations,
    /// not post-effect gates.
    ///
    /// This v0 signature still returns notes only; a retire verdict is
    /// latched on the chain ([`HookChain::retirement`]) and returned by
    /// [`HookChain::session_event_outcome`].
    pub fn session_event(&mut self, event: &SessionEvent) -> Vec<HookNote> {
        self.session_event_outcome(event).notes
    }

    /// Projects one session lifecycle fact, returning notes and any
    /// retirement verdict. Event maps and channel scopes filter which
    /// subscriptions receive the fact; chains built through v0
    /// [`HookChain::build`] carry the implicit `*` / any-scope defaults.
    pub fn session_event_outcome(&mut self, event: &SessionEvent) -> SessionEventOutcome {
        if self
            .session
            .as_ref()
            .is_some_and(|session| session != event.session())
        {
            self.record_session_malformed();
            return FactOutcome::default();
        }
        let body = match wire::session_event(event) {
            Ok(body) => body,
            Err(_) => {
                self.record_session_malformed();
                return FactOutcome::default();
            }
        };
        let name = FactName::from_session_event(event);
        self.dispatch_fact_body(name, None, &body)
    }

    /// Dispatches one v1 fact: advisory hooks whose event map and channel
    /// scope match receive `hook/session`; matching observers receive the
    /// fire-and-forget `hook/observe` notification. The first retire
    /// verdict short-circuits the remaining advisory hooks; observers of
    /// the triggering fact are still notified.
    pub fn fact(&mut self, fact: &HookFact) -> FactOutcome {
        if self
            .session
            .as_ref()
            .is_some_and(|session| session != &fact.session)
        {
            self.record_session_malformed();
            return FactOutcome::default();
        }
        let body = match wire::fact_event(fact) {
            Ok(body) => body,
            Err(_) => {
                self.record_session_malformed();
                return FactOutcome::default();
            }
        };
        self.dispatch_fact_body(fact.event, fact.channel.as_deref(), &body)
    }

    fn dispatch_fact_body(
        &mut self,
        event: FactName,
        channel: Option<&str>,
        body: &[u8],
    ) -> FactOutcome {
        let mut notes = Vec::new();
        let mut retirement: Option<Retirement> = None;
        let mut order: u32 = 0;
        let fact_word = event.as_str();
        for index in 0..self.entries.len() {
            if self.entries[index].class != HookClass::Advisory {
                continue;
            }
            if !self.entries[index].events.matches(event) {
                continue;
            }
            if !self.entries[index].channel.matches_conversation(channel) {
                continue;
            }
            let hook = self.entries[index].name.clone();
            let scope = self.scope_of(index);
            let invocation_order = order;
            order = order.saturating_add(1);
            let bytes = match self.call_hook(index, HookPoint::Session, "hook/session", body) {
                Ok(bytes) => bytes,
                Err(kind) => {
                    let receipt = HookReceipt::new(
                        hook.clone(),
                        ReceiptKind::Session,
                        fact_word,
                        scope,
                        ReceiptOutcome::Error,
                        invocation_order,
                        kind.word(),
                    );
                    let _ = self.emit_receipt(receipt);
                    continue;
                }
            };
            match wire::parse_session_reply(&bytes) {
                Ok(SessionReply::Continue { note }) => {
                    let text = note.clone().unwrap_or_default();
                    let receipt = HookReceipt::new(
                        hook.clone(),
                        ReceiptKind::Session,
                        fact_word,
                        scope,
                        ReceiptOutcome::Allow,
                        invocation_order,
                        &text,
                    );
                    let _ = self.emit_receipt(receipt);
                    if let Some(note) = note {
                        notes.push(self.note(index, note));
                    }
                }
                Ok(SessionReply::Retire { reason, note }) => {
                    let retirement_note = note.clone();
                    let receipt = HookReceipt::new(
                        hook.clone(),
                        ReceiptKind::Session,
                        fact_word,
                        scope,
                        ReceiptOutcome::Retire,
                        invocation_order,
                        reason.as_deref().unwrap_or(""),
                    );
                    let _ = self.emit_receipt(receipt);
                    if let Some(note) = note {
                        notes.push(self.note(index, note));
                    }
                    retirement = Some(Retirement::new(hook, reason, retirement_note, event));
                    break;
                }
                Err(_) => {
                    self.malformed(index, HookPoint::Session);
                    let receipt = HookReceipt::new(
                        hook.clone(),
                        ReceiptKind::Session,
                        fact_word,
                        scope,
                        ReceiptOutcome::Error,
                        invocation_order,
                        "malformed",
                    );
                    let _ = self.emit_receipt(receipt);
                }
            }
        }
        for index in 0..self.entries.len() {
            if self.entries[index].class != HookClass::Observer {
                continue;
            }
            if !self.entries[index].events.matches(event) {
                continue;
            }
            if !self.entries[index].channel.matches_conversation(channel) {
                continue;
            }
            let name = self.entries[index].name.clone();
            let scope = self.scope_of(index);
            let plugin = self.entries[index].plugin.clone();
            let invocation_order = order;
            order = order.saturating_add(1);
            let sent = self
                .supervisor
                .control_for(&plugin)
                .map(|control| control.try_notify("hook/observe", body))
                .unwrap_or(false);
            let receipt = HookReceipt::new(
                name.clone(),
                ReceiptKind::Observe,
                fact_word,
                scope,
                if sent {
                    ReceiptOutcome::ObserveNoop
                } else {
                    ReceiptOutcome::Error
                },
                invocation_order,
                if sent { "" } else { "transport" },
            );
            let _ = self.emit_receipt(receipt);
            if !sent {
                self.record(HookError {
                    hook: name,
                    point: HookPoint::Session,
                    kind: ErrorKind::Transport,
                });
            }
        }
        if self.retirement.is_none() {
            self.retirement = retirement.clone();
        }
        FactOutcome { notes, retirement }
    }

    fn record_session_malformed(&mut self) {
        for index in 0..self.entries.len() {
            if matches!(
                self.entries[index].class,
                HookClass::Advisory | HookClass::Observer
            ) {
                self.record(HookError {
                    hook: self.entries[index].name.clone(),
                    point: HookPoint::Session,
                    kind: ErrorKind::Malformed,
                });
            }
        }
    }

    /// Fire-and-forget observer fan-out: `try_notify` never
    /// blocks (lock contention or a dead pipe just reports
    /// `false`). Only an enqueue failure is recorded.
    fn notify_observers(&mut self, point: HookPoint, body: &[u8], fact: &str, order: &mut u32) {
        for index in 0..self.entries.len() {
            if self.entries[index].class != HookClass::Observer {
                continue;
            }
            let name = self.entries[index].name.clone();
            let scope = self.scope_of(index);
            let plugin = self.entries[index].plugin.clone();
            let invocation_order = *order;
            *order = order.saturating_add(1);
            let sent = self
                .supervisor
                .control_for(&plugin)
                .map(|control| control.try_notify("hook/observe", body))
                .unwrap_or(false);
            let receipt = HookReceipt::new(
                name.clone(),
                ReceiptKind::Observe,
                fact,
                scope,
                if sent {
                    ReceiptOutcome::ObserveNoop
                } else {
                    ReceiptOutcome::Error
                },
                invocation_order,
                if sent { "" } else { "transport" },
            );
            let _ = self.emit_receipt(receipt);
            if !sent {
                self.record(HookError {
                    hook: name,
                    point,
                    kind: ErrorKind::Transport,
                });
            }
        }
    }
}

impl fmt::Debug for HookChain<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HookChain")
            .field("entries", &self.entries)
            .field("config", &self.config)
            .field("session", &self.session)
            .field("retirement", &self.retirement)
            .field("errors", &self.errors)
            .field("dropped_errors", &self.dropped_errors)
            .field("receipt_failures", &self.receipt_failures)
            .field("dropped_receipt_failures", &self.dropped_receipt_failures)
            .finish()
    }
}

/// Session runtime failures. Hook delivery itself remains fail-open; these
/// errors describe host lifecycle misuse or task ownership, not plugin votes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionError {
    /// Hook chain construction failed before the runtime started.
    Build(BuildError),
    /// Task admission or polling failed.
    Task(TaskError),
    /// A lifecycle method was called in the wrong order.
    Lifecycle(&'static str),
    /// Finish was requested while a task is still owned by the session.
    OutstandingTasks(usize),
    /// The caller's bounded wait elapsed before all tasks reported.
    TaskWaitTimeout { active: usize },
    /// A hook retired the session; it accepts no further work or facts.
    Retired,
    /// Recording the retirement cause in the session journal failed.
    RetireJournal(String),
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Build(error) => write!(f, "session hook build failed: {error}"),
            Self::Task(error) => write!(f, "session task failed: {error}"),
            Self::Lifecycle(reason) => write!(f, "session lifecycle: {reason}"),
            Self::OutstandingTasks(active) => {
                write!(f, "session still owns {active} background task(s)")
            }
            Self::TaskWaitTimeout { active } => {
                write!(
                    f,
                    "session task wait timed out with {active} active task(s)"
                )
            }
            Self::Retired => write!(f, "session is retired"),
            Self::RetireJournal(reason) => {
                write!(f, "session retirement journal failed: {reason}")
            }
        }
    }
}
impl std::error::Error for SessionError {}

/// Host-owned lifecycle facade: one session hook chain and one bounded task
/// manager. It is intentionally synchronous at the host boundary; workers
/// finish in the background, while `poll_tasks`/`wait_for_tasks` decide when
/// their completion becomes an observed session event.
pub struct SessionRuntime<'a> {
    chain: HookChain<'a>,
    tasks: TaskManager,
    session: SessionId,
    started: bool,
    finished: bool,
    retired: Option<Retirement>,
    retire_journal: Option<RetireJournal>,
}

impl fmt::Debug for SessionRuntime<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionRuntime")
            .field("session", &self.session)
            .field("started", &self.started)
            .field("finished", &self.finished)
            .field("tasks", &self.tasks)
            .finish_non_exhaustive()
    }
}

/// Clamps a task error head to the session-event error bound so a large
/// manager-bounded error still projects exactly one `task_completed` event.
/// Truncation floors at a UTF-8 char boundary; the host-returned report keeps
/// the full manager-bounded head.
fn clamp_session_error(error: Option<&str>) -> Option<String> {
    error.map(|text| {
        if text.len() <= MAX_SESSION_ERROR_BYTES {
            return text.to_string();
        }
        let mut end = MAX_SESSION_ERROR_BYTES;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        text[..end].to_string()
    })
}

impl<'a> SessionRuntime<'a> {
    /// Builds the hook chain and task owner without spawning a plugin or
    /// worker. Both registries are validated before lifecycle events start.
    pub fn new(
        supervisor: &'a mut Supervisor,
        registry: &Registry,
        hooks: &[(String, HookClass)],
        hook_config: HookConfig,
        session: SessionId,
        task_limits: TaskLimits,
    ) -> Result<Self, SessionError> {
        let chain = HookChain::build(supervisor, registry, hooks, hook_config)
            .map_err(SessionError::Build)?
            .for_session(session.clone());
        let tasks = TaskManager::new(session.as_str(), task_limits).map_err(SessionError::Task)?;
        Ok(Self {
            chain,
            tasks,
            session,
            started: false,
            finished: false,
            retired: None,
            retire_journal: None,
        })
    }

    /// Like [`SessionRuntime::new`], but builds the chain from declared
    /// hook files so event maps and channel scopes apply to the runtime's
    /// fact stream.
    pub fn new_declared(
        supervisor: &'a mut Supervisor,
        registry: &Registry,
        declarations: &[HookDeclaration],
        hook_config: HookConfig,
        session: SessionId,
        task_limits: TaskLimits,
    ) -> Result<Self, SessionError> {
        let chain = HookChain::build_declared(supervisor, registry, declarations, hook_config)
            .map_err(SessionError::Build)?
            .for_session(session.clone());
        let tasks = TaskManager::new(session.as_str(), task_limits).map_err(SessionError::Task)?;
        Ok(Self {
            chain,
            tasks,
            session,
            started: false,
            finished: false,
            retired: None,
            retire_journal: None,
        })
    }

    /// Attaches the durable retirement journal (the session's `segments/`
    /// directory as a [`RetireJournal`]). A retire verdict then appends
    /// `eve/hook-retire-v0` before the runtime reports the retirement.
    pub fn with_retire_journal(mut self, journal: RetireJournal) -> Self {
        self.retire_journal = Some(journal);
        self
    }

    /// The retirement verdict that ended this session, if any.
    pub fn retirement(&self) -> Option<&Retirement> {
        self.retired.as_ref()
    }

    /// Whether a hook has retired this session.
    pub fn is_retired(&self) -> bool {
        self.retired.is_some()
    }

    fn refuse_retired(&self) -> Result<(), SessionError> {
        if self.retired.is_some() {
            Err(SessionError::Retired)
        } else {
            Ok(())
        }
    }

    fn apply_outcome(&mut self, outcome: FactOutcome) -> Result<Vec<HookNote>, SessionError> {
        let mut journal_error = None;
        if let Some(retirement) = outcome.retirement {
            if self.retired.is_none() && !self.finished {
                self.retired = Some(retirement.clone());
                self.tasks.cancel_all();
                if let Some(journal) = self.retire_journal.as_mut() {
                    if let Err(reason) = journal.append(&retirement) {
                        journal_error = Some(reason);
                    }
                }
            }
        }
        if let Some(reason) = journal_error {
            return Err(SessionError::RetireJournal(reason));
        }
        Ok(outcome.notes)
    }

    /// Starts the session and projects `session_started` once.
    pub fn start(&mut self) -> Result<Vec<HookNote>, SessionError> {
        if self.started {
            return Err(SessionError::Lifecycle("session already started"));
        }
        if self.finished {
            return Err(SessionError::Lifecycle("session already finished"));
        }
        self.started = true;
        let event = SessionEvent::Started {
            session: self.session.clone(),
        };
        let outcome = self.chain.session_event_outcome(&event);
        self.apply_outcome(outcome)
    }

    fn require_started(&self) -> Result<(), SessionError> {
        if !self.started {
            Err(SessionError::Lifecycle("session has not started"))
        } else if self.finished {
            Err(SessionError::Lifecycle("session already finished"))
        } else {
            Ok(())
        }
    }

    fn require_active(&self) -> Result<(), SessionError> {
        self.require_started()?;
        self.refuse_retired()
    }

    /// Projects a turn-start fact before the host begins polling a provider.
    pub fn turn_started(&mut self, turn: u32) -> Result<Vec<HookNote>, SessionError> {
        self.require_active()?;
        let event = SessionEvent::TurnStarted {
            session: self.session.clone(),
            turn,
        };
        let outcome = self.chain.session_event_outcome(&event);
        self.apply_outcome(outcome)
    }

    /// Projects a host-known terminal tool result. `HookExecutor` calls the
    /// same projection automatically when a chain is session-bound.
    pub fn tool_completed(&mut self, tool: &str, ok: bool) -> Result<Vec<HookNote>, SessionError> {
        self.require_active()?;
        let event = SessionEvent::ToolCompleted {
            session: self.session.clone(),
            tool: tool.to_string(),
            ok,
        };
        let outcome = self.chain.session_event_outcome(&event);
        self.apply_outcome(outcome)
    }

    /// Projects a turn boundary. `SteeringProvider` also emits this event
    /// automatically when a session-bound chain sees `TurnEnd`.
    pub fn turn_completed(
        &mut self,
        turn: u32,
        outcome: &str,
    ) -> Result<Vec<HookNote>, SessionError> {
        self.require_active()?;
        let event = SessionEvent::TurnCompleted {
            session: self.session.clone(),
            turn,
            outcome: outcome.to_string(),
        };
        let outcome = self.chain.session_event_outcome(&event);
        self.apply_outcome(outcome)
    }

    /// Dispatches one v1 fact through the runtime. A retire verdict ends
    /// the session exactly as a session-event verdict does; a retired
    /// session refuses further facts with [`SessionError::Retired`].
    pub fn dispatch_fact(&mut self, fact: &HookFact) -> Result<Vec<HookNote>, SessionError> {
        self.require_active()?;
        let outcome = self.chain.fact(fact);
        self.apply_outcome(outcome)
    }

    /// Admits one background task under this session's owner.
    pub fn submit_task<F>(&mut self, label: &str, work: F) -> Result<TaskId, SessionError>
    where
        F: FnOnce(TaskContext) -> Result<Vec<u8>, String> + Send + 'static,
    {
        self.require_active()?;
        self.tasks.submit(label, work).map_err(SessionError::Task)
    }

    /// Polls task completion without waiting and projects each report exactly
    /// once. The returned report retains the successful output for the host.
    pub fn poll_tasks(&mut self) -> Result<Vec<TaskReport>, SessionError> {
        self.require_started()?;
        let reports = self.tasks.poll_completed();
        if self.retired.is_none() {
            self.project_reports(&reports)?;
        }
        Ok(reports)
    }

    /// Projects each drained report to exactly one `task_completed` event.
    /// After retirement reports are still reaped but not dispatched as new
    /// facts, so a retired session emits no further hook traffic.
    fn project_reports(&mut self, reports: &[TaskReport]) -> Result<(), SessionError> {
        for report in reports {
            if self.retired.is_some() {
                break;
            }
            let event = SessionEvent::TaskCompleted {
                session: self.session.clone(),
                task: report.id.clone(),
                label: report.label.clone(),
                status: report.status,
                output_bytes: report.output_bytes(),
                error: clamp_session_error(report.error.as_deref()),
            };
            let outcome = self.chain.session_event_outcome(&event);
            self.apply_outcome(outcome)?;
        }
        Ok(())
    }

    /// Polls until all owned tasks have reported or the caller's deadline
    /// expires. Completed reports are returned in generated-id order.
    ///
    /// A report the worker already produced is not lost with the
    /// timeout: the task set keeps its reaped reports queued for the
    /// next `poll_tasks`, exactly as its own contract promises ("on
    /// timeout, already queued reports remain available to
    /// `poll_completed`"). The earlier loop here drained them and then
    /// dropped them with the error, so every task that finished before
    /// the deadline lost its output for good.
    ///
    /// The wait parks rather than spinning: the workers settle on
    /// their own clocks, and polling at full tilt just burns the core
    /// they need.
    pub fn wait_for_tasks(&mut self, timeout: Duration) -> Result<Vec<TaskReport>, SessionError> {
        self.require_started()?;
        match self.tasks.wait_for_all(timeout) {
            Ok(reports) => {
                if self.retired.is_none() {
                    self.project_reports(&reports)?;
                }
                Ok(reports)
            }
            Err(TaskError::WaitTimeout { active }) => Err(SessionError::TaskWaitTimeout { active }),
            Err(error) => Err(SessionError::Task(error)),
        }
    }

    /// Finishes only after every owned task has been reaped and observed.
    /// A retired session's terminal event always carries outcome `retired`;
    /// a retire verdict returned on the terminal fact itself is ignored
    /// because the session is already ending.
    pub fn finish(&mut self, outcome: &str) -> Result<Vec<HookNote>, SessionError> {
        self.require_started()?;
        let _ = self.poll_tasks()?;
        if self.tasks.active_count() != 0 {
            return Err(SessionError::OutstandingTasks(self.tasks.active_count()));
        }
        self.tasks.close();
        let terminal = if self.retired.is_some() {
            "retired"
        } else {
            outcome
        };
        let event = SessionEvent::Finished {
            session: self.session.clone(),
            outcome: terminal.to_string(),
        };
        let outcome = self.chain.session_event_outcome(&event);
        self.finished = true;
        Ok(outcome.notes)
    }

    /// Read-only access to task ownership for host status displays.
    pub fn active_tasks(&self) -> usize {
        self.tasks.active_count()
    }

    /// Requests cooperative cancellation of one owned task. The completion
    /// report still arrives through `poll_tasks` after the worker returns,
    /// so a hung worker cannot wedge `finish` without an explicit request.
    pub fn cancel_task(&mut self, id: &TaskId) -> Result<(), SessionError> {
        self.require_started()?;
        self.tasks.cancel(id).map_err(SessionError::Task)
    }

    /// Requests cooperative cancellation of every currently owned task.
    /// Idempotent: with no owned tasks this is a no-op.
    pub fn cancel_all_tasks(&mut self) {
        self.tasks.cancel_all();
    }

    /// Hook error log for bounded diagnostics.
    pub fn hook_chain(&self) -> &HookChain<'a> {
        &self.chain
    }

    /// Mutable hook chain for hosts that need to inspect/take errors.
    pub fn hook_chain_mut(&mut self) -> &mut HookChain<'a> {
        &mut self.chain
    }
}

/// Tool interposition: pre-tool permission/advisory, inner
/// execution, post-tool advisory plus observers. A deny never
/// touches the inner executor; post hooks never mutate the
/// inner result.
#[derive(Debug)]
pub struct HookExecutor<'a, E> {
    chain: HookChain<'a>,
    inner: E,
}

impl<'a, E> HookExecutor<'a, E> {
    pub fn new(chain: HookChain<'a>, inner: E) -> Self {
        HookExecutor { chain, inner }
    }

    pub fn chain(&self) -> &HookChain<'a> {
        &self.chain
    }

    pub fn chain_mut(&mut self) -> &mut HookChain<'a> {
        &mut self.chain
    }

    pub fn into_inner(self) -> E {
        self.inner
    }
}

impl<E: ToolExecutor> ToolExecutor for HookExecutor<'_, E> {
    fn execute(
        &mut self,
        ctx: &looplib::ExecutorCtx,
        name: &str,
        args: &[u8],
    ) -> Result<Vec<u8>, ToolError> {
        match self.chain.pre_tool(name, args) {
            PreDecision::Deny { reason } => Err(ToolError::Failed(
                format!("hook denied: {reason}").into_bytes(),
            )),
            PreDecision::Allow { .. } => {
                let result = self.inner.execute(ctx, name, args);
                let ok = result.is_ok();
                let output = result.as_ref().map(Vec::as_slice).unwrap_or(&[]);
                self.chain.post_tool(name, ok, output);
                if let Some(session) = self.chain.session().cloned() {
                    self.chain.session_event(&SessionEvent::ToolCompleted {
                        session,
                        tool: name.to_string(),
                        ok,
                    });
                }
                result
            }
        }
    }
}

/// Turn-boundary steering: wraps `P: Provider`. An inner
/// `TurnEnd` runs the turn hooks; latched `continue` notes
/// deliver as `TextChunk`s on the following polls, and `stop`
/// returns the loop's `RunEnd` without polling the inner
/// provider again. An inner `RunEnd` passes through untouched
/// (turn hooks do not run on a provider-ended run).
///
/// Terminal contract: `stop` latches `stopped`, and further polls
/// yield `TurnEnd` without touching the inner provider.
/// `AgentLoop::run` stops at the first `RunEnd`, so
/// re-poll-after-stop is unreachable in a normal run; the latch
/// exists so a stray post-terminal poll can never resurrect a
/// stopped stream.
#[derive(Debug)]
pub struct SteeringProvider<'a, P> {
    chain: HookChain<'a>,
    inner: P,
    pending_notes: Vec<Vec<u8>>,
    stopped: bool,
    turn_no: u32,
}

impl<'a, P> SteeringProvider<'a, P> {
    pub fn new(chain: HookChain<'a>, inner: P) -> Self {
        SteeringProvider {
            chain,
            inner,
            pending_notes: Vec::new(),
            stopped: false,
            turn_no: 0,
        }
    }

    pub fn chain(&self) -> &HookChain<'a> {
        &self.chain
    }

    pub fn chain_mut(&mut self) -> &mut HookChain<'a> {
        &mut self.chain
    }

    pub fn into_inner(self) -> P {
        self.inner
    }
}

impl<P: Provider> Provider for SteeringProvider<'_, P> {
    fn poll(&mut self, now_ms: u64) -> ProviderEvent {
        if self.stopped {
            return ProviderEvent::TurnEnd;
        }
        if !self.pending_notes.is_empty() {
            return ProviderEvent::TextChunk(self.pending_notes.remove(0));
        }
        match self.inner.poll(now_ms) {
            ProviderEvent::TurnEnd => {
                self.turn_no += 1;
                // v0 observes the boundary, not the loop outcome:
                // the decorator cannot see the loop's journaled
                // verdict, so it reports the bare fact.
                let steer = self.chain.turn(self.turn_no, "turn-end");
                if let Some(session) = self.chain.session().cloned() {
                    self.chain.session_event(&SessionEvent::TurnCompleted {
                        session,
                        turn: self.turn_no,
                        outcome: "turn-end".to_string(),
                    });
                }
                match steer {
                    Steer::Continue { notes } => {
                        for note in notes {
                            self.pending_notes.push(note.note.into_bytes());
                        }
                        ProviderEvent::TurnEnd
                    }
                    Steer::Stop => {
                        self.stopped = true;
                        ProviderEvent::RunEnd
                    }
                }
            }
            ProviderEvent::RunEnd => ProviderEvent::RunEnd,
            other => other,
        }
    }

    fn cancel(&mut self) {
        self.stopped = true;
        self.inner.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The wire section promises that "an error longer than the event's
    /// own bound still projects the completion rather than being
    /// dropped", and this clamp is the only thing that makes it true.
    ///
    /// The integration fixture can see *that* a completion arrived but
    /// never how much error text rode along — the observer retains event
    /// names, not bodies — so the boundary between "clamped" and "not
    /// clamped" is invisible from outside, and the existing fixture pins
    /// the exception (a 2000-byte error projects) with the bound written
    /// in a comment. Raise `MAX_SESSION_ERROR_BYTES` to 2048 and that
    /// fixture still passes while the exception stops being exercised at
    /// all.
    ///
    /// The floor is the sharper half. 512 is not a character boundary in
    /// a run of three-byte characters, so a clamp that sliced there
    /// instead of stepping back would panic — inside the projection, on
    /// the error text of a task that merely failed. The existing fixture's
    /// 2000 `é`s never reach that: 512 *is* a boundary there.
    #[test]
    fn a_task_error_over_the_event_bound_is_clamped_to_the_constant() {
        // Accepted side: exactly the bound comes back whole, so the claim
        // is "longer than", not "at or longer than". Whether the code
        // takes the early return or clamps to the same length is not
        // observable — the values are identical — so this asserts the
        // value, which is the part a reader of the event can see.
        let at_cap = "e".repeat(MAX_SESSION_ERROR_BYTES);
        let clamped = clamp_session_error(Some(&at_cap)).expect("Some in, Some out");
        assert_eq!(
            clamped, at_cap,
            "an error of exactly MAX_SESSION_ERROR_BYTES is delivered whole"
        );
        assert_eq!(
            clamped.len(),
            MAX_SESSION_ERROR_BYTES,
            "not clamped to one byte short of the bound"
        );

        // Refused side: one byte over is clamped to the bound, keeping
        // the prefix rather than the suffix.
        let over = "e".repeat(MAX_SESSION_ERROR_BYTES + 1);
        let clamped = clamp_session_error(Some(&over)).expect("clamped");
        assert_eq!(
            clamped.len(),
            MAX_SESSION_ERROR_BYTES,
            "one byte over is clamped to exactly the bound"
        );
        assert!(
            over.starts_with(&clamped),
            "and the kept part is the head, which is what the host reports"
        );

        // The floor: a run of three-byte characters, where the bound is
        // not a character boundary. 510 is the largest multiple of three
        // at or below 512, so that is where the clamp must stop.
        let wide = "\u{20ac}".repeat(MAX_SESSION_ERROR_BYTES);
        assert!(
            !wide.is_char_boundary(MAX_SESSION_ERROR_BYTES),
            "the fixture premise: the bound splits a three-byte character"
        );
        let clamped = clamp_session_error(Some(&wide)).expect("clamped");
        assert_eq!(
            clamped.len(),
            510,
            "the clamp floors at a character boundary, not at the bound"
        );
        assert!(wide.starts_with(&clamped), "and still keeps the head");

        // A task that succeeded projects no error field at all: the
        // clamp is an exception path, and a None that became Some("")
        // would put an empty error on every successful completion.
        assert_eq!(clamp_session_error(None), None);
    }
}
