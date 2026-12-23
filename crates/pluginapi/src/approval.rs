//! Public tool registry and approval policy (EVE-18).
//!
//! The transactional [`Registry`](crate::registry::Registry) answers
//! *who owns this name*. This module answers *what may this tool be
//! called with, and who said so*: host-provided [`ToolDescriptor`]s
//! (discovery + input schemas) compiled into a validated
//! [`ToolCatalog`], and an [`ApprovalGate`] resolving allow/ask/deny
//! with session-scoped approvals and an auditable decision log.
//!
//! This gates **authorization, never containment**. A denied tool never
//! dispatches; an allowed tool still runs with the plugin's full
//! ambient user authority — subprocess plugins are not sandboxed, and
//! nothing here implies OS confinement.

use crate::json::{parse, Value};
use crate::registry::{valid_name, Registry};
use corelib::ids::PluginId;
use std::collections::{BTreeMap, BTreeSet};

/// Maximum tool description bytes (human text, UTF-8 allowed).
pub const MAX_DESCRIPTION_BYTES: usize = 1024;
/// Maximum required + optional schema fields per tool.
pub const MAX_SCHEMA_FIELDS: usize = 32;

/// One tool parameter type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParamKind {
    String,
    Integer,
    Number,
    Boolean,
}

/// One named schema field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParamField {
    pub name: String,
    pub kind: ParamKind,
}

/// Object schema for a tool's arguments: required fields must be
/// present; optional fields must match when present; unknown fields
/// are rejected (strict v0: catches caller hallucinations at the
/// gate).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParamSchema {
    pub required: Vec<ParamField>,
    pub optional: Vec<ParamField>,
}

/// Host-provided tool metadata: discovery entry plus call schema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolDescriptor {
    pub name: String,
    pub description: String,
    pub params: ParamSchema,
}

/// One cataloged tool: its descriptor plus the owning plugin resolved
/// from the registry at build time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogEntry {
    pub descriptor: ToolDescriptor,
    pub plugin: PluginId,
}

/// Catalog build failures. Every variant names the offending tool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatalogError {
    /// A descriptor names nothing committed, or names a committed
    /// provider/hook rather than a tool.
    UnknownTool { name: String },
    /// A committed tool has no descriptor (undiscoverable tools are
    /// not callable through the gate).
    UndescribedTool { name: String },
    /// Two descriptors claim one tool.
    DuplicateTool { name: String },
    /// Descriptor shape breaks a bound (bad name, bad description,
    /// duplicate/oversized fields).
    InvalidDescriptor { name: String, reason: String },
}

impl core::fmt::Display for CatalogError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::UnknownTool { name } => {
                write!(f, "tool {name:?}: not a committed tool")
            }
            Self::UndescribedTool { name } => {
                write!(f, "tool {name:?}: committed but undescribed")
            }
            Self::DuplicateTool { name } => {
                write!(f, "tool {name:?}: described twice")
            }
            Self::InvalidDescriptor { name, reason } => {
                write!(f, "tool {name:?}: invalid descriptor: {reason}")
            }
        }
    }
}
impl std::error::Error for CatalogError {}

/// Validated public tool catalog: discovery plus schemas. Built once
/// per registry state; rebuild after (un)registration.
#[derive(Debug, Clone, Default)]
pub struct ToolCatalog {
    entries: BTreeMap<String, CatalogEntry>,
}

impl ToolCatalog {
    /// Validates descriptors against the registry in both directions:
    /// every descriptor names a committed tool, and every committed
    /// tool is described exactly once.
    pub fn build(
        registry: &Registry,
        descriptors: Vec<ToolDescriptor>,
    ) -> Result<Self, CatalogError> {
        let mut entries = BTreeMap::new();
        for descriptor in &descriptors {
            validate_descriptor(descriptor)?;
            if entries.contains_key(&descriptor.name) {
                return Err(CatalogError::DuplicateTool {
                    name: descriptor.name.clone(),
                });
            }
            let Some(plugin) = registry.tool_owner(&descriptor.name) else {
                return Err(CatalogError::UnknownTool {
                    name: descriptor.name.clone(),
                });
            };
            entries.insert(
                descriptor.name.clone(),
                CatalogEntry {
                    descriptor: descriptor.clone(),
                    plugin: plugin.clone(),
                },
            );
        }
        for name in registry.tool_names() {
            if !entries.contains_key(name) {
                return Err(CatalogError::UndescribedTool { name: name.clone() });
            }
        }
        Ok(Self { entries })
    }

    /// Cataloged entry for a committed tool, if any.
    pub fn get(&self, tool: &str) -> Option<&CatalogEntry> {
        self.entries.get(tool)
    }

    /// Discovery order (by tool name): entry plus owner.
    pub fn iter(&self) -> impl Iterator<Item = (&String, &CatalogEntry)> {
        self.entries.iter()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Cataloged tool names in deterministic discovery order.
    pub fn names(&self) -> Vec<String> {
        self.entries.keys().cloned().collect()
    }

    /// Combines two already-validated catalogs without losing their
    /// ownership metadata. A duplicate name is a collision rather than
    /// a last-one-wins overwrite, so a loadout can never silently
    /// shadow a host tool.
    pub fn merge(&self, other: &Self) -> Result<Self, CatalogError> {
        let mut entries = self.entries.clone();
        for (name, entry) in &other.entries {
            if entries.contains_key(name) {
                return Err(CatalogError::DuplicateTool { name: name.clone() });
            }
            entries.insert(name.clone(), entry.clone());
        }
        Ok(Self { entries })
    }
}

/// Whether a descriptor can be represented in a catalog.
///
/// The rule lives in one place, and a host that assembles a catalog
/// out of server-supplied descriptors needs to ask about a single
/// descriptor: one tool the catalog cannot take must not cost the
/// session every other tool.
pub fn descriptor_is_valid(descriptor: &ToolDescriptor) -> bool {
    validate_descriptor(descriptor).is_ok()
}

fn validate_descriptor(descriptor: &ToolDescriptor) -> Result<(), CatalogError> {
    let invalid = |reason: &str| CatalogError::InvalidDescriptor {
        name: descriptor.name.clone(),
        reason: reason.to_string(),
    };
    if !valid_name(&descriptor.name) {
        return Err(invalid("name breaks the 1-128 printable-ASCII rule"));
    }
    if descriptor.description.is_empty() || descriptor.description.len() > MAX_DESCRIPTION_BYTES {
        return Err(invalid("description must be 1-1024 bytes"));
    }
    let total = descriptor.params.required.len() + descriptor.params.optional.len();
    if total > MAX_SCHEMA_FIELDS {
        return Err(invalid("more than 32 schema fields"));
    }
    let mut seen = BTreeSet::new();
    for field in descriptor
        .params
        .required
        .iter()
        .chain(descriptor.params.optional.iter())
    {
        if !valid_name(&field.name) {
            return Err(invalid("field name breaks the 1-128 printable-ASCII rule"));
        }
        if !seen.insert(field.name.clone()) {
            return Err(invalid("duplicate field name"));
        }
    }
    Ok(())
}

fn kind_matches(kind: ParamKind, value: &Value) -> bool {
    match (kind, value) {
        (ParamKind::String, Value::String(_)) => true,
        (ParamKind::Boolean, Value::Bool(_)) => true,
        (ParamKind::Number, Value::Number(_)) => true,
        (ParamKind::Integer, Value::Number(text)) => {
            let digits = text.strip_prefix('-').unwrap_or(text);
            !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
        }
        _ => false,
    }
}

fn kind_name(kind: ParamKind) -> &'static str {
    match kind {
        ParamKind::String => "string",
        ParamKind::Integer => "integer",
        ParamKind::Number => "number",
        ParamKind::Boolean => "boolean",
    }
}

/// Checks `args` (raw JSON) against the entry's schema. Returns the
/// first offending field as a bounded reason.
fn validate_args(entry: &CatalogEntry, args: &[u8]) -> Result<(), String> {
    let text = core::str::from_utf8(args).map_err(|_| "args are not UTF-8".to_string())?;
    let value = parse(text).map_err(|_| "args are not a JSON object".to_string())?;
    let Value::Object(object) = value else {
        return Err("args are not a JSON object".to_string());
    };
    let schema = &entry.descriptor.params;
    for field in &schema.required {
        match object.get(&field.name) {
            None => return Err(format!("missing required field {:?}", field.name)),
            Some(value) if !kind_matches(field.kind, value) => {
                return Err(format!(
                    "field {:?} must be {}",
                    field.name,
                    kind_name(field.kind)
                ));
            }
            _ => {}
        }
    }
    for field in &schema.optional {
        if let Some(value) = object.get(&field.name) {
            if !kind_matches(field.kind, value) {
                return Err(format!(
                    "field {:?} must be {}",
                    field.name,
                    kind_name(field.kind)
                ));
            }
        }
    }
    for name in object.keys() {
        let known = schema
            .required
            .iter()
            .chain(schema.optional.iter())
            .any(|field| &field.name == name);
        if !known {
            return Err(format!("unknown field {name:?}"));
        }
    }
    Ok(())
}

/// Per-tool rule. Explicit per-tool entries beat the default; `Deny`
/// never consults the approver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyRule {
    Allow,
    Ask,
    Deny,
}

/// Why a tool name is destructive (EVE-85): the policy UX classes
/// the default gate pins to `Ask`. Classification is by wire name
/// alone, so dynamic catalogs (skills, local plugins, future ABI
/// methods) are covered without a host-side list to keep in sync.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DestructiveClass {
    /// Arbitrary code runs: shell, script, and `run`/`exec` methods.
    Execution,
    /// Durable state changes: write/edit/delete-style methods.
    Mutation,
    /// Outbound requests: fetch/post-style methods.
    Network,
}

/// Classifies one tool name for the destructive gate, or `None`
/// when the name is read-only by shape. The method is the segment
/// after the last `/`:
///
/// - `tool/shell` is execution (the host shell has no namespace);
/// - every `skill/<skill>/<tool>` is execution — a skill tool runs
///   a bundled script whatever its local name says;
/// - any other `tool/<name>` is classified by its method, like every
///   other namespace: the host's own `tool/edit`, `tool/read` and
///   `tool/echo` are the only names exempted, because they have
///   explicit seams of their own;
/// - methods `run`/`exec`/`bash`/`shell`/`sh` are execution, `write`/`edit`/`delete`/
///   `remove`/`rename`/`mkdir`/`create`/`apply`/`commit`/`push`
///   are mutation, and `fetch`/`post`/`put`/`request`/`upload`
///   are network.
///
/// Anything else (`fs/read`, `git/status`, `git/log`, …) is not
/// classified. A name that hides its effect behind a read-only
/// verb is a lying catalog entry; classification is a policy
/// prompt, never a sandbox claim.
pub fn destructive_class(tool: &str) -> Option<DestructiveClass> {
    if tool == "tool/shell" {
        return Some(DestructiveClass::Execution);
    }
    // The HOST's own `tool/` names keep their explicit seams:
    // `tool/edit` is user-invoked with a preview and model calls to
    // it are forced through the prompt host-side, and `tool/read` /
    // `tool/echo` are read-only by construction. This is an explicit
    // list of host names, NOT a blanket `tool/` skip: a local plugin
    // may declare any well-formed contribution name (names are
    // validated for syntax only, see `registry::valid_name`), and a
    // blanket skip meant a plugin's `tool/exec` reached the catalog
    // unclassified and took the `Allow` default while the destructive
    // gate was armed. An unrecognised `tool/` name is an ABI catalog
    // name and falls through to the shape rules below, exactly like
    // every other namespace — which is what "dynamic catalogs are
    // covered without a host list to drift" promises.
    if matches!(tool, "tool/edit" | "tool/read" | "tool/echo") {
        return None;
    }
    let namespace = tool.split('/').next().unwrap_or_default();
    if namespace == "skill" {
        return Some(DestructiveClass::Execution);
    }
    let method = tool.rsplit('/').next().unwrap_or_default();
    match method {
        "run" | "exec" | "bash" | "shell" | "sh" => Some(DestructiveClass::Execution),
        "write" | "edit" | "delete" | "remove" | "rename" | "mkdir" | "create" | "apply"
        | "commit" | "push" => Some(DestructiveClass::Mutation),
        "fetch" | "post" | "put" | "request" | "upload" => Some(DestructiveClass::Network),
        _ => None,
    }
}

/// Approval policy: a default plus per-tool overrides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalPolicy {
    pub default: PolicyRule,
    pub per_tool: BTreeMap<String, PolicyRule>,
    /// Shape-based destructive gate (EVE-85). When on and `default`
    /// is `Allow`, every name classified by [`destructive_class`]
    /// pins to `Ask` without a per-tool entry, so dynamic catalog
    /// names (skills, local plugins, future ABI methods) route
    /// through the gate alongside the static four. The flag is a
    /// policy-level switch: arming/disarming flips the gate for
    /// every classified name at once, and is suppressed under
    /// non-`Allow` defaults so classification never widens `Deny`
    /// to `Ask` or narrows `Ask`.
    pub destructive_gate: bool,
    /// Danger lane (fork carve-out, 2026-12-22): when true, a
    /// classified destructive name under an armed gate stays Ask even
    /// past an owner Allow pin. Default false keeps the substrate's
    /// per-tool-both-directions oracle intact.
    pub danger_outranks_owner_allow: bool,
}

impl ApprovalPolicy {
    pub fn new(default: PolicyRule) -> Self {
        Self {
            default,
            per_tool: BTreeMap::new(),
            destructive_gate: false,
            danger_outranks_owner_allow: false,
        }
    }

    pub fn with_rule(mut self, tool: String, rule: PolicyRule) -> Self {
        self.per_tool.insert(tool, rule);
        self
    }

    /// Arms or disarms the shape-based destructive gate. When on
    /// and the default is `Allow`, classified names pin to `Ask`
    /// without a per-tool entry (see [`Self::rule_for`]).
    /// Disarming restores the default for every classified name.
    pub fn with_destructive_gate(mut self, on: bool) -> Self {
        self.destructive_gate = on;
        self
    }

    /// Danger lane (fork carve-out, 2026-12-22): arm
    /// danger-outranks-owner-Allow for classified destructive names
    /// under an armed gate. Default off.
    pub fn with_danger_outranks_owner_allow(mut self, on: bool) -> Self {
        self.danger_outranks_owner_allow = on;
        self
    }

    /// Resolves the rule for one tool: explicit per-tool overrides
    /// win in both directions; otherwise, when the destructive gate
    /// is on and the default is `Allow`, a name classified by
    /// [`destructive_class`] resolves to `Ask` (so dynamic catalogs
    /// pin alongside the static four under the YOLO default);
    /// otherwise the default applies. Classification never relaxes
    /// a non-`Allow` default, so a classified name cannot widen
    /// `Deny` to `Ask` or narrow `Ask`.
    pub fn rule_for(&self, tool: &str) -> PolicyRule {
        if let Some(rule) = self.per_tool.get(tool).copied() {
            // Danger lane (fork carve-out, 2026-12-22, flag-gated):
            // when enabled, a classified destructive name under an armed gate
            // stays Ask even past an owner Allow pin — danger outranks owner
            // allow. Off by default: the substrate pins per-tool-both-
            // directions (tests/approval.rs a_per_tool_rule_beats_a_deny_
            // default_in_both_directions, destructive_gate_pins_classified_
            // names_under_allow), and those stay the oracle unless the flag
            // is set. Ordinary unclassified tools unchanged either way.
            if rule == PolicyRule::Allow
                && self.danger_outranks_owner_allow
                && self.destructive_gate
                && destructive_class(tool).is_some()
            {
                return PolicyRule::Ask;
            }
            return rule;
        }
        if self.destructive_gate
            && self.default == PolicyRule::Allow
            && destructive_class(tool).is_some()
        {
            return PolicyRule::Ask;
        }
        self.default
    }

    /// Whether a per-tool override exists, regardless of its value:
    /// a parked prompt's rule pin restores the override when it
    /// covered one and clears back to the default otherwise, so
    /// settle leaves exactly what parking found.
    pub fn has_tool_rule(&self, tool: &str) -> bool {
        self.per_tool.contains_key(tool)
    }
}

/// What the approver hook sees: the tool, its owning plugin, and the
/// schema-validated argument bytes. It answers approve/refuse/fail;
/// it cannot grant beyond the one tool asked about.
#[derive(Debug)]
pub struct ApprovalRequest<'a> {
    pub tool: &'a str,
    pub plugin: &'a PluginId,
    pub args: &'a [u8],
}

/// Human (or delegated) decider for `Ask`-ruled tools.
pub trait Approver: std::fmt::Debug {
    fn decide(&mut self, request: &ApprovalRequest<'_>) -> Result<bool, String>;

    /// Whether an affirmative decision grants later calls of the same tool.
    fn remember_approval(&self) -> bool {
        true
    }
}

/// How one `check` settled. Denials name their cause; grants name
/// their authority.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalDecision {
    AllowedByPolicy,
    AllowedBySession,
    AllowedByAsk,
    DeniedByPolicy,
    DeniedByHardDeny,
    DeniedByAsk,
    DeniedHookFailed,
    DeniedHeadless,
    SchemaRejected,
    UnknownTool,
}

impl ApprovalDecision {
    /// True only for the three grant variants: anything else must
    /// prevent dispatch.
    pub fn is_grant(&self) -> bool {
        matches!(
            self,
            Self::AllowedByPolicy | Self::AllowedBySession | Self::AllowedByAsk
        )
    }
}

/// One auditable record per `check`, with a dense sequence from 1.
/// The owner drains the log into the session journal; the gate itself
/// persists nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalRecord {
    pub seq: u64,
    pub tool: String,
    pub plugin: Option<PluginId>,
    pub decision: ApprovalDecision,
    pub detail: String,
    /// What the approval covered: the call's arguments, as the text
    /// the operator was asked about.
    ///
    /// An approval without its scope says only that a tool was
    /// allowed, which is not the same fact: "allowed `bash/run`" and
    /// "allowed `bash/run` on *this* command" are different grants,
    /// and a run report that shows the first where the second
    /// happened is understating what was approved. The scope is the
    /// raw argument text, capped — the reader that presents it
    /// decides how to word it.
    pub scope: String,
}

/// A dispatchable grant: the tool and its owning plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalGrant {
    pub tool: String,
    pub plugin: PluginId,
}

/// Why a call may not dispatch. The `Display` leads with the tool
/// name for log attribution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalError {
    UnknownTool {
        tool: String,
    },
    SchemaRejected {
        tool: String,
        reason: String,
    },
    Denied {
        tool: String,
        decision: ApprovalDecision,
        reason: String,
    },
}

impl core::fmt::Display for ApprovalError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::UnknownTool { tool } => {
                write!(f, "tool {tool:?}: not in the approved catalog")
            }
            Self::SchemaRejected { tool, reason } => {
                write!(f, "tool {tool:?}: arguments rejected: {reason}")
            }
            Self::Denied {
                tool,
                decision,
                reason,
            } => {
                write!(f, "tool {tool:?}: denied ({decision:?}): {reason}")
            }
        }
    }
}
impl std::error::Error for ApprovalError {}

/// Session-scoped approval gate over a catalog and policy. The gate
/// instance **is** the session scope: approvals live here and die
/// with it. Without an approver (`ApprovalGate::headless`), every
/// `Ask` denies loudly — ask without a decider is never silent
/// approval.
#[derive(Debug)]
pub struct ApprovalGate {
    catalog: ToolCatalog,
    policy: ApprovalPolicy,
    /// Immutable-to-policy hard denies. This set is independent of
    /// default/per-tool rules and session grants; those controls can
    /// never widen it.
    hard_denied: BTreeSet<String>,
    tool_allowlist: Option<BTreeSet<String>>,
    session_approved: BTreeSet<String>,
    log: Vec<ApprovalRecord>,
    approver: Option<Box<dyn Approver>>,
    next_seq: u64,
}

impl ApprovalGate {
    pub fn new(catalog: ToolCatalog, policy: ApprovalPolicy) -> Self {
        Self {
            catalog,
            policy,
            hard_denied: BTreeSet::new(),
            tool_allowlist: None,
            session_approved: BTreeSet::new(),
            log: Vec::new(),
            approver: None,
            next_seq: 1,
        }
    }

    /// Headless gate: identical except `Ask`-ruled tools deny with
    /// `DeniedHeadless` instead of consulting a hook.
    pub fn headless(catalog: ToolCatalog, policy: ApprovalPolicy) -> Self {
        Self::new(catalog, policy)
    }

    /// Installs the decider for `Ask`-ruled tools. Replacing it
    /// mid-session keeps prior session approvals (they were granted,
    /// not borrowed).
    pub fn set_approver(&mut self, approver: Box<dyn Approver>) {
        self.approver = Some(approver);
    }

    pub fn clear_approver(&mut self) {
        self.approver = None;
    }

    /// Resolves one call: unknown tool → schema → policy → (session |
    /// approver). Every path appends exactly one audit record and
    /// grants only through the three allow decisions; all denials are
    /// `Err` and must prevent dispatch.
    pub fn check(&mut self, tool: &str, args: &[u8]) -> Result<ApprovalGrant, ApprovalError> {
        // The scope every record of this check carries: the arguments
        // the decision was about. Computed once, here, so all the
        // records of one check agree on what was being approved.
        let scope = scope_text(args);
        let Some(entry) = self.catalog.get(tool) else {
            self.record(
                tool,
                None,
                ApprovalDecision::UnknownTool,
                "no catalog entry",
                &scope,
            );
            return Err(ApprovalError::UnknownTool {
                tool: tool.to_string(),
            });
        };
        let plugin = entry.plugin.clone();
        if self.hard_denied.contains(tool) {
            self.record(
                tool,
                Some(&plugin),
                ApprovalDecision::DeniedByHardDeny,
                "hard-denied exact tool name",
                &scope,
            );
            return Err(ApprovalError::Denied {
                tool: tool.to_string(),
                decision: ApprovalDecision::DeniedByHardDeny,
                reason: "tool is in the hard-deny set".to_string(),
            });
        }
        if let Err(reason) = validate_args(entry, args) {
            self.record(
                tool,
                Some(&plugin),
                ApprovalDecision::SchemaRejected,
                &reason,
                &scope,
            );
            return Err(ApprovalError::SchemaRejected {
                tool: tool.to_string(),
                reason,
            });
        }
        if self.outside_tool_allowlist(tool) {
            let reason = "tool is outside the selected agent's allowlist";
            self.record(
                tool,
                Some(&plugin),
                ApprovalDecision::DeniedByPolicy,
                reason,
                &scope,
            );
            return Err(ApprovalError::Denied {
                tool: tool.to_string(),
                decision: ApprovalDecision::DeniedByPolicy,
                reason: reason.to_string(),
            });
        }
        match self.policy.rule_for(tool) {
            PolicyRule::Allow => {
                self.record(
                    tool,
                    Some(&plugin),
                    ApprovalDecision::AllowedByPolicy,
                    "policy allow",
                    &scope,
                );
                Ok(ApprovalGrant {
                    tool: tool.to_string(),
                    plugin,
                })
            }
            PolicyRule::Deny => {
                self.record(
                    tool,
                    Some(&plugin),
                    ApprovalDecision::DeniedByPolicy,
                    "policy deny",
                    &scope,
                );
                Err(ApprovalError::Denied {
                    tool: tool.to_string(),
                    decision: ApprovalDecision::DeniedByPolicy,
                    reason: "policy denies this tool".to_string(),
                })
            }
            PolicyRule::Ask => self.check_ask(tool, &plugin, args, &scope),
        }
    }

    fn check_ask(
        &mut self,
        tool: &str,
        plugin: &PluginId,
        args: &[u8],
        scope: &str,
    ) -> Result<ApprovalGrant, ApprovalError> {
        if self.session_approved.contains(tool) {
            self.record(
                tool,
                Some(plugin),
                ApprovalDecision::AllowedBySession,
                "session approval",
                scope,
            );
            return Ok(ApprovalGrant {
                tool: tool.to_string(),
                plugin: plugin.clone(),
            });
        }
        let Some(approver) = self.approver.as_mut() else {
            self.record(
                tool,
                Some(plugin),
                ApprovalDecision::DeniedHeadless,
                "no approver installed",
                scope,
            );
            return Err(ApprovalError::Denied {
                tool: tool.to_string(),
                decision: ApprovalDecision::DeniedHeadless,
                reason: "ask-ruled tool with no approver (headless): denied".to_string(),
            });
        };
        let request = ApprovalRequest { tool, plugin, args };
        match approver.decide(&request) {
            Ok(true) => {
                let detail = if approver.remember_approval() {
                    self.session_approved.insert(tool.to_string());
                    "approver allowed"
                } else {
                    "approver allowed this call"
                };
                self.record(
                    tool,
                    Some(plugin),
                    ApprovalDecision::AllowedByAsk,
                    detail,
                    scope,
                );
                Ok(ApprovalGrant {
                    tool: tool.to_string(),
                    plugin: plugin.clone(),
                })
            }
            Ok(false) => {
                self.record(
                    tool,
                    Some(plugin),
                    ApprovalDecision::DeniedByAsk,
                    "approver refused",
                    scope,
                );
                Err(ApprovalError::Denied {
                    tool: tool.to_string(),
                    decision: ApprovalDecision::DeniedByAsk,
                    reason: "approver refused".to_string(),
                })
            }
            Err(reason) => {
                let detail = format!("approver hook failed: {reason}");
                self.record(
                    tool,
                    Some(plugin),
                    ApprovalDecision::DeniedHookFailed,
                    &detail,
                    scope,
                );
                Err(ApprovalError::Denied {
                    tool: tool.to_string(),
                    decision: ApprovalDecision::DeniedHookFailed,
                    reason: detail,
                })
            }
        }
    }

    fn record(
        &mut self,
        tool: &str,
        plugin: Option<&PluginId>,
        decision: ApprovalDecision,
        detail: &str,
        scope: &str,
    ) {
        let seq = self.next_seq;
        self.next_seq = seq.saturating_add(1);
        self.log.push(ApprovalRecord {
            seq,
            tool: tool.to_string(),
            plugin: plugin.cloned(),
            decision,
            detail: detail.to_string(),
            scope: scope.to_string(),
        });
    }

    /// Full audit trail in decision order (`seq` dense from 1).
    pub fn log(&self) -> &[ApprovalRecord] {
        &self.log
    }

    /// Tools approved for this session so far.
    pub fn session_approvals(&self) -> Vec<String> {
        self.session_approved.iter().cloned().collect()
    }

    /// The rule one `check` would apply, without recording anything.
    /// Hosts peek here to decide whether to prompt before dispatch;
    /// the dispatched `check` still records exactly one audit row.
    pub fn rule_for(&self, tool: &str) -> PolicyRule {
        if self.hard_denied.contains(tool) || self.outside_tool_allowlist(tool) {
            PolicyRule::Deny
        } else {
            self.policy.rule_for(tool)
        }
    }

    /// Installs a host-selected allowlist that can only narrow the effective policy.
    pub fn set_tool_allowlist(&mut self, tools: Option<BTreeSet<String>>) {
        self.tool_allowlist = tools;
    }

    /// The current host-selected allowlist, as supplied by the session.
    pub fn tool_allowlist(&self) -> Option<&BTreeSet<String>> {
        self.tool_allowlist.as_ref()
    }

    fn outside_tool_allowlist(&self, tool: &str) -> bool {
        self.tool_allowlist
            .as_ref()
            .is_some_and(|allowed| !allowed.contains(tool))
    }

    /// Adds exact hard-denied names. Existing names are retained, so
    /// subsequent policy changes cannot remove a restriction.
    pub fn add_hard_denies(&mut self, tools: impl IntoIterator<Item = String>) {
        self.hard_denied.extend(tools);
    }

    /// Names currently admitted by this gate's catalog.
    pub fn tool_names(&self) -> Vec<String> {
        self.catalog.names()
    }

    /// Replaces the default rule mid-session (per-tool overrides
    /// stay). Prior records stand — the log is append-only truth.
    pub fn set_default(&mut self, rule: PolicyRule) {
        self.policy.default = rule;
    }

    /// Arms or disarms the shape-based destructive gate on the
    /// held policy. See [`ApprovalPolicy::with_destructive_gate`].
    pub fn set_destructive_gate(&mut self, on: bool) {
        self.policy.destructive_gate = on;
    }

    /// Pins one tool's rule mid-session. Hard-denied names remain
    /// denied regardless of this rule. Prior records stand; the next
    /// dispatch records under the pinned rule.
    pub fn set_tool_rule(&mut self, tool: &str, rule: PolicyRule) {
        self.policy.per_tool.insert(tool.to_string(), rule);
    }

    /// Drops one tool's pinned rule so the default applies again.
    pub fn clear_tool_rule(&mut self, tool: &str) {
        self.policy.per_tool.remove(tool);
    }

    /// Whether a per-tool override exists. See
    /// [`ApprovalPolicy::has_tool_rule`].
    pub fn has_tool_rule(&self, tool: &str) -> bool {
        self.policy.has_tool_rule(tool)
    }

    pub fn clear_session_approvals(&mut self) {
        self.session_approved.clear();
    }

    /// Restores session-approved tools from durable UI state (resume
    /// across restarts). Inserts without audit rows: the approving
    /// decisions were recorded in the dead session, and the state
    /// file is the provenance. A later `check` on a restored tool
    /// records `AllowedBySession`, exactly as if the grant had been
    /// approved in this process.
    pub fn restore_session_approvals(&mut self, tools: Vec<String>) {
        self.session_approved.extend(tools);
    }
}

/// The scope of one approval: the call's arguments as text, capped.
///
/// The cap keeps a huge argument blob from turning the audit log into
/// a transcript of every file the session read. The text is lossy on
/// purpose: an approval's scope is a label, and a label that refused
/// to exist because the bytes were not UTF-8 would be a missing fact
/// where a rough one is still a fact.
fn scope_text(args: &[u8]) -> String {
    const SCOPE_MAX: usize = 512;
    let mut out = String::new();
    for chunk in String::from_utf8_lossy(args).chars() {
        if out.len() >= SCOPE_MAX {
            break;
        }
        out.push(chunk);
    }
    out
}
