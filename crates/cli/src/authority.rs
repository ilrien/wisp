//! Authority seam: project trust, tool policy, offered-schema gating,
//! one-shot approval, posture wording, and sandbox verdicts (RD-37).
//!
//! Every entry point that decides whether a project resource loads, a
//! tool is offered or dispatched, or a sandbox setup failed reads this
//! module. The journal format and CLI wording are unchanged; the
//! authority contract stays ambient-user-authority, not a sandbox.

use crate::session::{EDIT_TOOL, SEARCH_TOOL, SHELL_TOOL};
use config::trust::{Trust, TrustStore};
use pluginapi::approval::{PolicyRule, ToolCatalog};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// The exact tool names the host never dispatches.
///
/// The shipped list is **empty**. Wisp supplies no name of its own:
/// every restriction is the operator's `policy.deny_tools`. The
/// mechanism is unchanged — a name here is denied ahead of the
/// approval gate and cannot be released by `/policy allow`, a per-tool
/// rule, or a restored session grant — but the default content is
/// nothing. See `docs/design/safety-yolo-v0.md`.
pub(crate) const BUILTIN_HARD_DENY_TOOLS: [&str; 0] = [];

/// Whether the named tool is destructive for the permission prompt's
/// informational badge. This does not affect the approval rule: the
/// host's hard-deny policy matches exact tool names only.
pub(crate) fn is_destructive_tool_name(name: &str) -> bool {
    pluginapi::approval::destructive_class(name).is_some()
}

/// Converts the active validated catalog into provider tool schemas,
/// minus every tool the approval gate will never grant the model use of
/// (`deny` peeks the gate's rule per tool). Advertising a denied route
/// only taught the model a word Wisp would never execute — every
/// attempt ended as a denial fed back as a tool result, so a greeting
/// could consume the whole follow-up chain before the bound refused it.
pub(crate) fn provider_tools(
    catalog: &ToolCatalog,
    deny: &impl Fn(&str) -> bool,
    surfaced: &BTreeSet<String>,
) -> Vec<provider::ToolDef> {
    catalog
        .iter()
        .filter(|(name, _)| !deny(name))
        .filter(|(name, entry)| {
            !entry.descriptor.shaping.deferred || surfaced.contains(name.as_str())
        })
        .map(|(_, entry)| {
            let descriptor = &entry.descriptor;
            let mut properties = String::from("{");
            let mut required = Vec::new();
            for (index, field) in descriptor
                .params
                .required
                .iter()
                .chain(descriptor.params.optional.iter())
                .enumerate()
            {
                if index > 0 {
                    properties.push(',');
                }
                let kind = match field.kind {
                    pluginapi::approval::ParamKind::String => Some("string"),
                    pluginapi::approval::ParamKind::Integer => Some("integer"),
                    pluginapi::approval::ParamKind::Number => Some("number"),
                    pluginapi::approval::ParamKind::Boolean => Some("boolean"),
                    pluginapi::approval::ParamKind::Json => None,
                };
                properties.push_str(&provider::esc(&field.name));
                match kind {
                    Some(kind) => {
                        properties.push_str(":{\"type\":\"");
                        properties.push_str(kind);
                        properties.push_str("\"}");
                    }
                    None => properties.push_str(":{}"),
                }
                if descriptor
                    .params
                    .required
                    .iter()
                    .any(|required_field| required_field.name == field.name)
                {
                    required.push(provider::esc(&field.name));
                }
            }
            properties.push('}');
            let required = if required.is_empty() {
                String::new()
            } else {
                format!(",\"required\":[{}]", required.join(","))
            };
            provider::ToolDef {
                name: descriptor.name.clone(),
                description: model_facing_description(descriptor),
                parameters_json: format!(
                    "{{\"type\":\"object\",\"properties\":{}{required}}}",
                    properties
                ),
            }
        })
        .collect()
}

/// The model-facing description: the authored blurb, plus eve's exact
/// `endsTurn` sentence after a blank line when the tool declares it.
/// The authored descriptor text (`wisp info`, the catalog) keeps the
/// plain blurb; only the advertisement carries the sentence.
fn model_facing_description(descriptor: &pluginapi::approval::ToolDescriptor) -> String {
    if !descriptor.shaping.ends_turn {
        return descriptor.description.clone();
    }
    format!(
        "{}\n\n{}",
        descriptor.description,
        pluginapi::approval::ENDS_TURN_DESCRIPTION
    )
}

/// One-shot Ask answer: the session seeds exactly one decision per
/// prompted escape. A second `decide` without a fresh seed — or any
/// prompt the UI never showed — fails closed, never approves.
#[derive(Debug)]
pub(crate) struct OneShot {
    tool: String,
    args: Vec<u8>,
    answer: Option<bool>,
    caller: bool,
}

impl OneShot {
    pub(crate) fn new(tool: String, args: Vec<u8>, answer: Option<bool>) -> Self {
        Self {
            tool,
            args,
            answer,
            caller: true,
        }
    }

    /// Marks this answer as coming from a supervisor surface (the UI
    /// answer file, a channel/web decision) rather than the local
    /// caller. A `steered()`-triggered prompt refuses a non-caller.
    pub(crate) fn supervised(mut self) -> Self {
        self.caller = false;
        self
    }
}

impl pluginapi::approval::Approver for OneShot {
    fn decide(
        &mut self,
        request: &pluginapi::approval::ApprovalRequest<'_>,
    ) -> Result<bool, String> {
        let answer = self.answer.take();
        if request.tool != self.tool || request.args != self.args {
            return Err("approval does not match this call".to_string());
        }
        answer.ok_or_else(|| "no pending approval answer".to_string())
    }

    fn remember_approval(&self) -> bool {
        false
    }

    fn is_caller(&self) -> bool {
        self.caller
    }
}

/// Builds the host tool catalog used alongside the coding loadout.
#[cfg(test)]
pub(crate) fn chat_catalog() -> ToolCatalog {
    chat_catalog_with(false)
}

/// Builds the host tool catalog, optionally adding the bounded
/// diagnostics/code-navigation built-in. The default catalog never carries
/// the optional tool; only a session whose user config enabled
/// `tools.builtins = diagnostics` offers it.
#[cfg(test)]
pub(crate) fn chat_catalog_with(diagnostics: bool) -> ToolCatalog {
    chat_catalog_with_builtins(
        diagnostics,
        false,
        false,
        false,
        false,
        false,
        false,
        false,
        false,
    )
}

/// Builds the host tool catalog with any optional built-ins enabled:
/// `diagnostics` (`tool/diagnostics`), `ask_question`
/// (`tool/ask_question`), `web_fetch` (`tool/web_fetch`),
/// `web_search` (`tool/web_search`), `schedule` (`tool/schedule`),
/// `agent` (`tool/agent`), `sleep` (`tool/sleep`), `code` (`tool/code`),
/// and `state` (`tool/state`). None is in the default catalog; each is
/// user-config opt-in (`tools.builtins`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn chat_catalog_with_builtins(
    diagnostics: bool,
    ask_question: bool,
    web_fetch: bool,
    web_search: bool,
    schedule: bool,
    agent: bool,
    sleep: bool,
    code: bool,
    state: bool,
) -> ToolCatalog {
    use pluginapi::approval::{ParamField, ParamKind, ParamSchema, ToolDescriptor};
    use pluginapi::registry::{Activator, Contribution, ContributionKind, Registry};
    #[derive(Debug)]
    struct HostTool;
    impl pluginapi::registry::Disposable for HostTool {
        fn describe(&self) -> String {
            "host tool".to_string()
        }
        fn dispose(self: Box<Self>) -> Result<(), String> {
            Ok(())
        }
    }
    let mut names = vec![SHELL_TOOL, EDIT_TOOL, SEARCH_TOOL];
    names.extend(crate::catalog_tools::CATALOG_TOOL_NAMES);
    if diagnostics {
        names.push(crate::diagnostics::DIAGNOSTICS_TOOL);
    }
    if ask_question {
        names.push(crate::ask_question::ASK_QUESTION_TOOL);
    }
    if web_fetch {
        names.push(crate::web_fetch::WEB_FETCH_TOOL);
    }
    if web_search {
        names.push(crate::web_search::WEB_SEARCH_TOOL);
    }
    if schedule {
        names.push(crate::schedule_tool::TOOL);
    }
    if agent {
        names.push(crate::agent_tool::TOOL);
    }
    if sleep {
        names.push(crate::sleep_tool::TOOL);
    }
    if code {
        names.push(crate::code_mode::TOOL);
    }
    if state {
        names.push(crate::state_slots::TOOL);
    }
    let activate = || -> Activator {
        Box::new(|| Ok(Box::new(HostTool) as Box<dyn pluginapi::registry::Disposable>))
    };
    let mut registry = Registry::new();
    let id =
        corelib::PluginId::new(pluginapi::approval::HOST_TOOL_PLUGIN_ID).expect("static plugin id");
    let staged = registry
        .stage(
            id,
            names
                .iter()
                .map(|name| Contribution {
                    models: Vec::new(),
                    kind: ContributionKind::Tool,
                    name: (*name).to_string(),
                })
                .collect(),
        )
        .expect("host tools stage");
    registry
        .activate(staged, names.iter().map(|_| activate()).collect())
        .expect("host tools activate");
    let mut descriptors = vec![
        ToolDescriptor {
            name: SHELL_TOOL.to_string(),
            description: "run a shell command with timeout and output caps".to_string(),
            params: ParamSchema {
                required: vec![ParamField {
                    name: "command".to_string(),
                    kind: ParamKind::String,
                }],
                optional: Vec::new(),
            },
            shaping: Default::default(),
        },
        ToolDescriptor {
            name: SEARCH_TOOL.to_string(),
            description: "search project Git files for literal text; returns paths, line numbers and excerpts".to_string(),
            params: ParamSchema {
                required: vec![ParamField {
                    name: "query".to_string(),
                    kind: ParamKind::String,
                }],
                optional: Vec::new(),
            },
            shaping: Default::default(),
        },
        ToolDescriptor {
            name: EDIT_TOOL.to_string(),
            description: "replace one unique anchor in a file".to_string(),
            params: ParamSchema {
                required: vec![
                    ParamField {
                        name: "path".to_string(),
                        kind: ParamKind::String,
                    },
                    ParamField {
                        name: "old".to_string(),
                        kind: ParamKind::String,
                    },
                    ParamField {
                        name: "new".to_string(),
                        kind: ParamKind::String,
                    },
                ],
                optional: Vec::new(),
            },
            shaping: Default::default(),
        },
    ];
    if diagnostics {
        descriptors.push(ToolDescriptor {
            name: crate::diagnostics::DIAGNOSTICS_TOOL.to_string(),
            description: crate::diagnostics::TOOL_DESCRIPTION.to_string(),
            params: ParamSchema {
                required: vec![ParamField {
                    name: "action".to_string(),
                    kind: ParamKind::String,
                }],
                optional: vec![
                    ParamField {
                        name: "path".to_string(),
                        kind: ParamKind::String,
                    },
                    ParamField {
                        name: "query".to_string(),
                        kind: ParamKind::String,
                    },
                ],
            },
            shaping: Default::default(),
        });
    }
    if ask_question {
        descriptors.push(ToolDescriptor {
            name: crate::ask_question::ASK_QUESTION_TOOL.to_string(),
            description: crate::ask_question::TOOL_DESCRIPTION.to_string(),
            params: ParamSchema {
                required: vec![ParamField {
                    name: "question".to_string(),
                    kind: ParamKind::String,
                }],
                optional: vec![ParamField {
                    name: "options".to_string(),
                    kind: ParamKind::Json,
                }],
            },
            shaping: Default::default(),
        });
    }
    if web_fetch {
        descriptors.push(ToolDescriptor {
            name: crate::web_fetch::WEB_FETCH_TOOL.to_string(),
            description: crate::web_fetch::TOOL_DESCRIPTION.to_string(),
            params: ParamSchema {
                required: vec![ParamField {
                    name: "url".to_string(),
                    kind: ParamKind::String,
                }],
                optional: Vec::new(),
            },
            shaping: pluginapi::approval::ToolShaping {
                offload: Some(pluginapi::approval::OffloadContent::default()),
                ..Default::default()
            },
        });
    }
    if web_search {
        descriptors.push(ToolDescriptor {
            name: crate::web_search::WEB_SEARCH_TOOL.to_string(),
            description: crate::web_search::TOOL_DESCRIPTION.to_string(),
            params: ParamSchema {
                required: vec![ParamField {
                    name: "query".to_string(),
                    kind: ParamKind::String,
                }],
                optional: vec![ParamField {
                    name: "limit".to_string(),
                    kind: ParamKind::Integer,
                }],
            },
            shaping: pluginapi::approval::ToolShaping {
                offload: Some(pluginapi::approval::OffloadContent::default()),
                ..Default::default()
            },
        });
    }
    if schedule {
        descriptors.push(ToolDescriptor {
            name: crate::schedule_tool::TOOL.to_string(),
            description: crate::schedule_tool::TOOL_DESCRIPTION.to_string(),
            params: ParamSchema {
                required: vec![ParamField {
                    name: "action".to_string(),
                    kind: ParamKind::String,
                }],
                optional: vec![
                    ParamField {
                        name: "name".to_string(),
                        kind: ParamKind::String,
                    },
                    ParamField {
                        name: "cron".to_string(),
                        kind: ParamKind::String,
                    },
                    ParamField {
                        name: "at".to_string(),
                        kind: ParamKind::String,
                    },
                    ParamField {
                        name: "payload".to_string(),
                        kind: ParamKind::Json,
                    },
                ],
            },
            shaping: Default::default(),
        });
    }
    if agent {
        descriptors.push(ToolDescriptor {
            name: crate::agent_tool::TOOL.to_string(),
            description: crate::agent_tool::TOOL_DESCRIPTION.to_string(),
            params: ParamSchema {
                required: vec![
                    ParamField {
                        name: "agent".to_string(),
                        kind: ParamKind::String,
                    },
                    ParamField {
                        name: "task".to_string(),
                        kind: ParamKind::String,
                    },
                ],
                optional: Vec::new(),
            },
            shaping: Default::default(),
        });
    }
    if sleep {
        descriptors.push(ToolDescriptor {
            name: crate::sleep_tool::TOOL.to_string(),
            description: crate::sleep_tool::TOOL_DESCRIPTION.to_string(),
            params: ParamSchema {
                required: vec![ParamField {
                    name: "seconds".to_string(),
                    kind: ParamKind::Integer,
                }],
                optional: Vec::new(),
            },
            shaping: Default::default(),
        });
    }
    if code {
        descriptors.push(ToolDescriptor {
            name: crate::code_mode::TOOL.to_string(),
            description: crate::code_mode::TOOL_DESCRIPTION.to_string(),
            params: ParamSchema {
                required: vec![ParamField {
                    name: "script".to_string(),
                    kind: ParamKind::String,
                }],
                optional: vec![ParamField {
                    name: "name".to_string(),
                    kind: ParamKind::String,
                }],
            },
            shaping: Default::default(),
        });
    }
    if state {
        descriptors.push(ToolDescriptor {
            name: crate::state_slots::TOOL.to_string(),
            description: crate::state_slots::TOOL_DESCRIPTION.to_string(),
            params: ParamSchema {
                required: vec![ParamField {
                    name: "op".to_string(),
                    kind: ParamKind::String,
                }],
                optional: vec![
                    ParamField {
                        name: "slot".to_string(),
                        kind: ParamKind::String,
                    },
                    ParamField {
                        name: "value".to_string(),
                        kind: ParamKind::Json,
                    },
                    ParamField {
                        name: "patch".to_string(),
                        kind: ParamKind::Json,
                    },
                ],
            },
            shaping: Default::default(),
        });
    }
    descriptors.extend(crate::catalog_tools::host_descriptors());
    pluginapi::approval::ToolCatalog::build_host(&registry, descriptors)
        .expect("host catalog builds")
}

/// Reads the user-layer approval shapes (`policy.approval`,
/// `policy.approval.<tool>`) and the project-layer ignored notice.
pub(crate) fn read_approval_shapes() -> Result<(config::ApprovalShapes, Option<String>), String> {
    approval_shapes_from_files(
        &config::default_config_path(),
        &config::default_project_config_path(),
    )
}

/// Explicit-path form for tests and callers that already resolved the
/// config paths. Invalid shapes fail closed: an invalid policy value
/// stops startup rather than silently dropping a gate.
pub(crate) fn approval_shapes_from_files(
    user_path: &Path,
    project_path: &Path,
) -> Result<(config::ApprovalShapes, Option<String>), String> {
    let mut config = config::Config::default();
    config
        .load(user_path, config::LayerKind::User)
        .map_err(|error| format!("user tool policy config: {error}"))?;
    config
        .load(project_path, config::LayerKind::Project)
        .map_err(|error| format!("project tool policy config: {error}"))?;
    let shapes = config
        .approval_shapes()
        .map_err(|error| format!("tool policy config: {error}"))?;
    let notice = config.project_approval_suggestion().then(|| {
        "project policy.approval is ignored; approval shapes are set only in the user config"
            .to_string()
    });
    Ok((shapes, notice))
}

/// Reads the user-layer surfaced tool names (`tools.surface`) and the
/// project-layer ignored notice. Invalid values fail closed: an invalid
/// surface value stops startup rather than silently hiding a deferred
/// tool the operator meant to surface.
pub(crate) fn read_surface_tools() -> Result<(BTreeSet<String>, Option<String>), String> {
    surface_tools_from_files(
        &config::default_config_path(),
        &config::default_project_config_path(),
    )
}

/// Explicit-path form for tests and callers that already resolved the
/// config paths.
pub(crate) fn surface_tools_from_files(
    user_path: &Path,
    project_path: &Path,
) -> Result<(BTreeSet<String>, Option<String>), String> {
    let mut config = config::Config::default();
    config
        .load(user_path, config::LayerKind::User)
        .map_err(|error| format!("user tool surface config: {error}"))?;
    config
        .load(project_path, config::LayerKind::Project)
        .map_err(|error| format!("project tool surface config: {error}"))?;
    let surfaced = config
        .surfaced_tools()
        .map_err(|error| format!("tool surface config: {error}"))?;
    let notice = config
        .project_surface_suggestion()
        .filter(|raw| !raw.trim().is_empty())
        .map(|_| {
            "project tools.surface is ignored; deferred tools are surfaced only in the user config"
                .to_string()
        });
    Ok((surfaced.into_iter().collect(), notice))
}

/// Read the host hard-deny names plus additive exact restrictions from
/// user and project config.
///
/// The host's own list is empty, so in a default install the result is
/// exactly what the operator wrote. A malformed or unreadable policy
/// file prevents session startup rather than silently dropping a
/// requested restriction.
pub(crate) fn read_hard_deny_tools() -> Result<(BTreeSet<String>, Option<String>), String> {
    hard_deny_tools_from_files(
        &config::default_config_path(),
        &config::default_project_config_path(),
    )
}

pub(crate) fn hard_deny_tools_from_files(
    user_path: &Path,
    project_path: &Path,
) -> Result<(BTreeSet<String>, Option<String>), String> {
    let mut config = config::Config::default();
    config
        .load(user_path, config::LayerKind::User)
        .map_err(|error| format!("user tool policy config: {error}"))?;
    config
        .load(project_path, config::LayerKind::Project)
        .map_err(|error| format!("project tool policy config: {error}"))?;
    let configured = config
        .denied_tools()
        .map_err(|error| format!("tool policy config: {error}"))?;
    let mut names: BTreeSet<String> = BUILTIN_HARD_DENY_TOOLS
        .iter()
        .map(|name| (*name).to_string())
        .collect();
    names.extend(configured);
    let legacy_notice = config.get("policy.destructive_ask").map(|_| {
        "policy.destructive_ask is deprecated and ignored; add exact restrictions with policy.deny_tools".to_string()
    });
    Ok((names, legacy_notice))
}

/// Resolved project-trust decision plus the one user-visible notice it
/// produced.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct TrustDecision {
    pub(crate) trust: Option<Trust>,
    pub(crate) notice: Option<String>,
}

/// Resolves the stored project-trust decision for `project_dir` from
/// the default store.
pub(crate) fn resolve_project_trust(project_dir: &Path) -> TrustDecision {
    resolve_project_trust_with(project_dir, config::trust::default_path())
}

/// Resolves project trust against an explicit store path result, so
/// the decision rules can be exercised without environment mutation.
/// A store that cannot be read resolves to undecided — never a silent
/// grant, never a refusal to start — and each error arm says
/// `project trust unchecked` in one line so the standing never passes
/// for a recorded decision.
pub(crate) fn resolve_project_trust_with(
    project_dir: &Path,
    store_path: Result<PathBuf, config::trust::TrustError>,
) -> TrustDecision {
    let key = match config::trust::canonical_key(project_dir) {
        Ok(key) => key,
        Err(error) => return trust_unchecked(error),
    };
    let store_path = match store_path {
        Ok(path) => path,
        Err(error) => return trust_unchecked(error),
    };
    let store = match TrustStore::load(&store_path) {
        Ok(store) => store,
        Err(error) => return trust_unchecked(error),
    };
    let trust = store.decide(&key);
    match trust {
        Some(Trust::Never) => TrustDecision {
            trust,
            notice: Some(
                "project untrusted: foreign docs skipped, memory unread (/trust always to load them)"
                    .to_string(),
            ),
        },
        // Undecided is the common case, not an exception: its word
        // (with the /trust hint) lives in the startup summary and
        // `/status`, so open stays quiet here. The error arms above
        // and Never below still speak, because those change what
        // loads. Effective state with no decision in force is
        // undecided either way, so the summary's word stays honest
        // on the error paths too.
        Some(Trust::Always) | None => TrustDecision {
            trust,
            notice: None,
        },
    }
}

fn trust_unchecked(error: impl std::fmt::Display) -> TrustDecision {
    TrustDecision {
        trust: None,
        notice: Some(format!(
            "project trust unchecked ({error}); foreign docs load YOLO-style"
        )),
    }
}

/// Resolves the project's current trust standing for a dynamic schedule
/// creator check at fire time and for the `tool/schedule` gate.
///
/// `Ok(None)` is undecided (no stored decision); `Ok(Some(Always))` and
/// `Ok(None)` allow, matching the other `.wisp-chat` asset dirs which
/// disable only on `Never`. `Ok(Some(Never))` denies; an unreadable or
/// unresolvable trust store is an error the caller denies fail-closed,
/// matching the repo-local skills check.
pub(crate) fn creator_trust_standing(project_dir: &Path) -> Result<Option<Trust>, String> {
    creator_trust_standing_with(project_dir, config::trust::default_path())
}

/// Explicit-store form of [`creator_trust_standing`] for tests and
/// callers that already resolved the store path.
pub(crate) fn creator_trust_standing_with(
    project_dir: &Path,
    store_path: Result<PathBuf, config::trust::TrustError>,
) -> Result<Option<Trust>, String> {
    let key = config::trust::canonical_key(project_dir).map_err(|error| error.to_string())?;
    let store_path = store_path.map_err(|error| error.to_string())?;
    let store = TrustStore::load(&store_path).map_err(|error| error.to_string())?;
    Ok(store.decide(&key))
}

/// The policy-rule wording in its two registers: `brief` for the
/// welcome surface's one-row `[Status]`, `verbose` for `posture_line`
/// and `/status`. Two wordings over one enum is what keeps the compact
/// welcome and the detailed status from drifting apart: adding a rule
/// is a compile error here.
pub(crate) fn approval_word(rule: PolicyRule) -> (&'static str, &'static str) {
    match rule {
        PolicyRule::Allow => ("allow by default", "non-denied tools run without prompts"),
        PolicyRule::Ask => ("ask first", "tools ask first"),
        PolicyRule::Deny => ("denied", "tools denied"),
    }
}

/// The trust wording in its two registers, same contract as
/// [`approval_word`].
pub(crate) fn trust_word(trust: Option<Trust>) -> (&'static str, &'static str) {
    match trust {
        Some(Trust::Always) => ("trusted", "project trusted"),
        Some(Trust::Never) => ("untrusted", "project untrusted (foreign docs skipped)"),
        None => (
            "trust undecided",
            "project trust undecided (/trust always|never)",
        ),
    }
}

/// One-line safety posture: the mutable approval default, the exact
/// denied names, the project trust standing, and the boundary Wisp does
/// not provide.
///
/// The denied names come from the operator's `policy.deny_tools` alone.
/// An empty list is stated as `none` rather than left blank, because a
/// posture line that reads as if a name were hidden is a line that
/// lies.
pub(crate) fn posture_facts(
    rule: PolicyRule,
    denied: &BTreeSet<String>,
    trust: Option<Trust>,
) -> String {
    let (_, approvals) = approval_word(rule);
    let denied = if denied.is_empty() {
        "none".to_string()
    } else {
        denied.iter().cloned().collect::<Vec<_>>().join(", ")
    };
    let (_, trust) = trust_word(trust);
    format!("{approvals}; denied exact tools: {denied}; {trust}")
}

pub(crate) fn policy_state_word(rule: PolicyRule) -> &'static str {
    match rule {
        PolicyRule::Ask => "ask",
        PolicyRule::Deny => "deny",
        PolicyRule::Allow => "allow-explicit",
    }
}

/// Decides whether a finished `workspace` sandbox failed to come up
/// or ran the user's command, which shares exit 125 with the failure.
///
/// `started` is the host-side start marker: the script writes it before
/// its first mount, so its absence means the namespace never existed —
/// a verdict that deliberately ignores the exit code, because a script
/// that died before it could stamp anything has no meaningful code to
/// report. With the marker present, 125 means *setup failed* only when
/// the script also stamped `WISP_SANDBOX:` on stderr; a bare 125 is the
/// user's own command, and so is a non-125 code carrying the stamp.
pub(crate) fn workspace_sandbox_verdict(
    started: bool,
    code: Option<i32>,
    stderr: &[u8],
) -> Result<(), String> {
    if !started {
        return Err("WISP_SANDBOX: namespace setup did not start".to_string());
    }
    if code == Some(125)
        && stderr
            .windows(b"WISP_SANDBOX:".len())
            .any(|win| win == b"WISP_SANDBOX:")
    {
        return Err(String::from_utf8_lossy(stderr).trim().to_string());
    }
    Ok(())
}

#[cfg(test)]
#[derive(Debug)]
struct NullHost;
#[cfg(test)]
impl pluginapi::registry::Disposable for NullHost {
    fn describe(&self) -> String {
        "host".to_string()
    }
    fn dispose(self: Box<Self>) -> Result<(), String> {
        Ok(())
    }
}

#[cfg(test)]
fn deferred_catalog() -> pluginapi::approval::ToolCatalog {
    use pluginapi::approval::{ParamSchema, ToolDescriptor, ToolShaping};
    use pluginapi::registry::{Contribution, ContributionKind, Registry};
    let mut registry = Registry::new();
    let id = corelib::ids::PluginId::new("host").expect("plugin id");
    let staged = registry
        .stage(
            id,
            vec![Contribution {
                models: Vec::new(),
                kind: ContributionKind::Tool,
                name: "tool/lazy".to_string(),
            }],
        )
        .expect("stages");
    registry
        .activate(
            staged,
            vec![
                Box::new(|| Ok(Box::new(NullHost) as Box<dyn pluginapi::registry::Disposable>))
                    as pluginapi::registry::Activator,
            ],
        )
        .expect("activates");
    let descriptor = ToolDescriptor {
        name: "tool/lazy".to_string(),
        description: "lazy tool".to_string(),
        params: ParamSchema::default(),
        shaping: ToolShaping {
            deferred: true,
            ..ToolShaping::default()
        },
    };
    pluginapi::approval::ToolCatalog::build(&registry, vec![descriptor]).expect("builds")
}

#[cfg(test)]
fn ends_turn_catalog() -> pluginapi::approval::ToolCatalog {
    use pluginapi::approval::{ParamSchema, ToolDescriptor, ToolShaping};
    use pluginapi::registry::{Contribution, ContributionKind, Registry};
    let mut registry = Registry::new();
    let id = corelib::ids::PluginId::new("host").expect("plugin id");
    let contributions = vec![
        Contribution {
            models: Vec::new(),
            kind: ContributionKind::Tool,
            name: "tool/finish".to_string(),
        },
        Contribution {
            models: Vec::new(),
            kind: ContributionKind::Tool,
            name: "tool/plain".to_string(),
        },
    ];
    let staged = registry.stage(id, contributions).expect("stages");
    let activators: Vec<pluginapi::registry::Activator> = (0..2)
        .map(|_| {
            Box::new(|| Ok(Box::new(NullHost) as Box<dyn pluginapi::registry::Disposable>))
                as pluginapi::registry::Activator
        })
        .collect();
    registry.activate(staged, activators).expect("activates");
    let descriptors = vec![
        ToolDescriptor {
            name: "tool/finish".to_string(),
            description: "finishes the turn when asked".to_string(),
            params: ParamSchema::default(),
            shaping: ToolShaping {
                ends_turn: true,
                ..ToolShaping::default()
            },
        },
        ToolDescriptor {
            name: "tool/plain".to_string(),
            description: "plain tool".to_string(),
            params: ParamSchema::default(),
            shaping: ToolShaping::default(),
        },
    ];
    pluginapi::approval::ToolCatalog::build(&registry, descriptors).expect("builds")
}

#[cfg(test)]
mod tests {
    use super::*;
    use pluginapi::approval::{ApprovalRequest, Approver};

    struct Scratch {
        dir: PathBuf,
        serial: u64,
    }

    impl Scratch {
        fn new(tag: &str) -> Self {
            static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let serial = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "wisp-authority-{tag}-{}-{serial}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("scratch");
            Self { dir, serial }
        }
        fn path(&self) -> &Path {
            &self.dir
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
            let _ = self.serial;
        }
    }

    #[test]
    fn trust_resolution_covers_undecided_always_never_and_unreadable_store() {
        let scratch = Scratch::new("trust");
        let project = scratch.path().join("project");
        std::fs::create_dir_all(&project).expect("project");
        let key = config::trust::canonical_key(&project).expect("canonical key");
        let store = scratch.path().join("trust");

        // Missing store is undecided, never a silent grant.
        let decision = resolve_project_trust_with(&project, Ok(store.clone()));
        assert_eq!(decision.trust, None);
        assert!(decision.notice.is_none());

        std::fs::write(&store, format!("{key} = always\n")).expect("store writes");
        let decision = resolve_project_trust_with(&project, Ok(store.clone()));
        assert_eq!(decision.trust, Some(Trust::Always));
        assert!(decision.notice.is_none());

        std::fs::write(&store, format!("{key} = never\n")).expect("store writes");
        let decision = resolve_project_trust_with(&project, Ok(store.clone()));
        assert_eq!(decision.trust, Some(Trust::Never));
        assert_eq!(
            decision.notice.as_deref(),
            Some("project untrusted: foreign docs skipped, memory unread (/trust always to load them)")
        );

        std::fs::write(&store, "not a trust line\n").expect("store writes");
        let decision = resolve_project_trust_with(&project, Ok(store.clone()));
        assert_eq!(decision.trust, None);
        let notice = decision.notice.expect("unreadable store speaks");
        assert!(notice.starts_with("project trust unchecked ("), "{notice}");
        assert!(
            notice.ends_with("; foreign docs load YOLO-style"),
            "{notice}"
        );

        // A path that cannot canonicalize is also undecided, with one
        // honest line rather than a fabricated decision.
        let missing = resolve_project_trust_with(
            &scratch.path().join("missing"),
            Ok(scratch.path().join("trust")),
        );
        assert_eq!(missing.trust, None);
        assert!(missing
            .notice
            .is_some_and(|line| line.starts_with("project trust unchecked (")));

        // A path-resolution failure (HOME unset) takes the same arm.
        let no_home = resolve_project_trust_with(
            &project,
            Err(config::trust::TrustError::Io {
                path: PathBuf::from("trust"),
                message: "HOME unset".to_string(),
            }),
        );
        assert_eq!(no_home.trust, None);
        assert!(no_home
            .notice
            .is_some_and(|line| line.contains("HOME unset")));

        // Dynamic schedule creator check: never denies; always and
        // undecided allow; an unreadable store is an error (fail closed).
        std::fs::remove_file(&store).expect("remove store");
        assert_eq!(
            creator_trust_standing_with(&project, Ok(store.clone())).expect("missing store"),
            None
        );
        std::fs::write(&store, format!("{key} = always\n")).expect("store writes");
        assert_eq!(
            creator_trust_standing_with(&project, Ok(store.clone())).expect("always"),
            Some(Trust::Always)
        );
        std::fs::write(&store, format!("{key} = never\n")).expect("store writes");
        assert_eq!(
            creator_trust_standing_with(&project, Ok(store.clone())).expect("never"),
            Some(Trust::Never)
        );
        std::fs::write(&store, "not a trust line\n").expect("store writes");
        assert!(creator_trust_standing_with(&project, Ok(store.clone())).is_err());
        assert!(creator_trust_standing_with(
            &project,
            Err(config::trust::TrustError::Io {
                path: PathBuf::from("trust"),
                message: "HOME unset".to_string(),
            })
        )
        .is_err());
    }

    #[test]
    fn posture_words_name_policy_trust_and_denied_tools() {
        assert_eq!(approval_word(PolicyRule::Allow).0, "allow by default");
        assert_eq!(
            approval_word(PolicyRule::Allow).1,
            "non-denied tools run without prompts"
        );
        assert_eq!(
            approval_word(PolicyRule::Ask),
            ("ask first", "tools ask first")
        );
        assert_eq!(approval_word(PolicyRule::Deny), ("denied", "tools denied"));
        assert_eq!(
            trust_word(Some(Trust::Always)),
            ("trusted", "project trusted")
        );
        assert_eq!(
            trust_word(Some(Trust::Never)),
            ("untrusted", "project untrusted (foreign docs skipped)")
        );
        assert_eq!(
            trust_word(None),
            (
                "trust undecided",
                "project trust undecided (/trust always|never)"
            )
        );
        assert_eq!(policy_state_word(PolicyRule::Ask), "ask");
        assert_eq!(policy_state_word(PolicyRule::Deny), "deny");
        assert_eq!(policy_state_word(PolicyRule::Allow), "allow-explicit");

        let none = BTreeSet::new();
        assert_eq!(
            posture_facts(PolicyRule::Allow, &none, None),
            "non-denied tools run without prompts; denied exact tools: none; project trust undecided (/trust always|never)"
        );
        let denied: BTreeSet<String> = ["bash/run".to_string(), "tool/shell".to_string()]
            .into_iter()
            .collect();
        assert_eq!(
            posture_facts(PolicyRule::Ask, &denied, Some(Trust::Always)),
            "tools ask first; denied exact tools: bash/run, tool/shell; project trusted"
        );
    }

    #[test]
    fn offered_schemas_skip_denied_tools_and_keep_required_fields() {
        let catalog = chat_catalog();
        let offered = provider_tools(
            &catalog,
            &|name| BUILTIN_HARD_DENY_TOOLS.contains(&name),
            &BTreeSet::new(),
        );
        let names: Vec<&str> = offered.iter().map(|tool| tool.name.as_str()).collect();
        assert!(names.contains(&SHELL_TOOL));
        assert!(names.contains(&EDIT_TOOL));
        assert!(names.contains(&SEARCH_TOOL));

        let withheld = provider_tools(&catalog, &|name| name == SHELL_TOOL, &BTreeSet::new());
        assert!(!withheld.iter().any(|tool| tool.name == SHELL_TOOL));
        let edit = withheld
            .iter()
            .find(|tool| tool.name == EDIT_TOOL)
            .expect("edit stays offered");
        assert_eq!(edit.description, "replace one unique anchor in a file");
        assert!(edit
            .parameters_json
            .contains("\"required\":[\"path\",\"old\",\"new\"]"));
        assert!(edit
            .parameters_json
            .contains("\"old\":{\"type\":\"string\"}"));
    }

    #[test]
    fn optional_diagnostics_catalog_adds_one_bounded_host_tool() {
        let plain = chat_catalog();
        assert!(plain.get(crate::diagnostics::DIAGNOSTICS_TOOL).is_none());
        let enabled = chat_catalog_with(true);
        assert!(enabled.get(crate::diagnostics::DIAGNOSTICS_TOOL).is_some());
        let offered = provider_tools(
            &enabled,
            &|name| BUILTIN_HARD_DENY_TOOLS.contains(&name),
            &BTreeSet::new(),
        );
        let tool = offered
            .iter()
            .find(|tool| tool.name == crate::diagnostics::DIAGNOSTICS_TOOL)
            .expect("diagnostics offered when enabled");
        assert!(tool.parameters_json.contains("\"required\":[\"action\"]"));
        assert!(tool
            .parameters_json
            .contains("\"path\":{\"type\":\"string\"}"));
        assert!(tool
            .parameters_json
            .contains("\"query\":{\"type\":\"string\"}"));
        let wire_bytes = provider::esc(&tool.name).len()
            + provider::esc(&tool.description).len()
            + provider::esc(&tool.parameters_json).len();
        assert!(
            wire_bytes < 640,
            "optional diagnostics schema adds {wire_bytes} bytes per request; keep it bounded"
        );
        // The same catalog gate withholds a denied optional tool.
        let denied = provider_tools(
            &enabled,
            &|name| name == crate::diagnostics::DIAGNOSTICS_TOOL,
            &BTreeSet::new(),
        );
        assert!(!denied
            .iter()
            .any(|tool| tool.name == crate::diagnostics::DIAGNOSTICS_TOOL));
    }

    #[test]
    fn host_catalog_offers_the_five_reserved_catalog_tools_by_default() {
        let catalog = chat_catalog();
        assert_eq!(
            crate::catalog_tools::CATALOG_TOOL_NAMES.len(),
            5,
            "five catalog tools ship"
        );
        for name in crate::catalog_tools::CATALOG_TOOL_NAMES {
            let entry = catalog
                .get(name)
                .unwrap_or_else(|| panic!("{name} is a core default host tool"));
            assert_eq!(
                entry.plugin.as_str(),
                pluginapi::approval::HOST_TOOL_PLUGIN_ID,
                "{name} is owned by eve-host"
            );
        }
        assert!(catalog.get("eve__subscribe").is_none());
        assert!(catalog.get("eve__subscription_stop").is_none());
        let enabled =
            chat_catalog_with_builtins(true, true, true, true, true, true, true, true, true);
        assert!(enabled.get(crate::schedule_tool::TOOL).is_some());
        assert!(catalog.get(crate::sleep_tool::TOOL).is_none());
        assert!(
            enabled.get(crate::sleep_tool::TOOL).is_some(),
            "tool/sleep is opt-in"
        );
        assert!(
            catalog.get(crate::agent_tool::TOOL).is_none(),
            "tool/agent is opt-in"
        );
        assert!(enabled.get(crate::agent_tool::TOOL).is_some());
        assert!(catalog.get(crate::code_mode::TOOL).is_none());
        assert!(
            enabled.get(crate::code_mode::TOOL).is_some(),
            "tool/code is opt-in"
        );
        assert!(catalog.get(crate::state_slots::TOOL).is_none());
        assert!(
            enabled.get(crate::state_slots::TOOL).is_some(),
            "tool/state is opt-in"
        );
        for name in crate::catalog_tools::CATALOG_TOOL_NAMES {
            assert!(
                enabled.get(name).is_some(),
                "{name} is not gated by tools.builtins"
            );
        }
        let offered = provider_tools(
            &catalog,
            &|name: &str| name == "eve__search",
            &BTreeSet::new(),
        );
        assert!(!offered.iter().any(|tool| tool.name == "eve__search"));
        assert!(offered.iter().any(|tool| tool.name == "eve__tool"));
    }

    #[test]
    fn one_shot_approver_matches_exact_call_and_consumes_answer() {
        let plugin = corelib::PluginId::new("eve-host").expect("plugin id");
        let args = br#"{"command":"true"}"#;
        let request = ApprovalRequest {
            tool: SHELL_TOOL,
            plugin: &plugin,
            args,
        };
        let mut approver = OneShot::new(SHELL_TOOL.to_string(), args.to_vec(), Some(true));
        assert_eq!(approver.decide(&request), Ok(true));
        assert_eq!(
            approver.decide(&request),
            Err("no pending approval answer".to_string())
        );
        assert!(!approver.remember_approval());

        let mut mismatch = OneShot::new(EDIT_TOOL.to_string(), args.to_vec(), Some(true));
        assert_eq!(
            mismatch.decide(&request),
            Err("approval does not match this call".to_string())
        );
    }

    #[test]
    fn sandbox_verdict_keeps_user_125_and_flags_stamped_setup_failure() {
        let stamp = b"WISP_SANDBOX: workspace read-only remount failed\n";
        assert_eq!(
            workspace_sandbox_verdict(true, Some(125), stamp),
            Err("WISP_SANDBOX: workspace read-only remount failed".to_string())
        );
        assert_eq!(
            workspace_sandbox_verdict(true, Some(125), b"sh: fatal\n"),
            Ok(())
        );
        assert_eq!(
            workspace_sandbox_verdict(false, Some(0), b""),
            Err("WISP_SANDBOX: namespace setup did not start".to_string())
        );
        assert_eq!(workspace_sandbox_verdict(true, Some(7), stamp), Ok(()));
        assert!(is_destructive_tool_name(SHELL_TOOL));
        assert!(!is_destructive_tool_name(EDIT_TOOL));
    }

    #[test]
    fn deferred_tools_stay_out_of_the_advertised_list_until_surfaced() {
        let catalog = deferred_catalog();
        let deny = |_: &str| false;
        let hidden: Vec<String> = provider_tools(&catalog, &deny, &BTreeSet::new())
            .into_iter()
            .map(|tool| tool.name)
            .collect();
        assert!(
            !hidden.iter().any(|name| name == "tool/lazy"),
            "a deferred tool is not advertised: {hidden:?}"
        );
        let surfaced: BTreeSet<String> = ["tool/lazy".to_string()].into_iter().collect();
        let shown: Vec<String> = provider_tools(&catalog, &deny, &surfaced)
            .into_iter()
            .map(|tool| tool.name)
            .collect();
        assert!(
            shown.iter().any(|name| name == "tool/lazy"),
            "a surfaced deferred tool is advertised: {shown:?}"
        );
        let withheld = provider_tools(&catalog, &|name: &str| name == "tool/lazy", &surfaced);
        assert!(
            !withheld.iter().any(|tool| tool.name == "tool/lazy"),
            "a denied tool stays hidden even when surfaced"
        );
    }

    #[test]
    fn ends_turn_sentence_rides_only_the_advertisement() {
        let catalog = ends_turn_catalog();
        let deny = |_: &str| false;
        let offered = provider_tools(&catalog, &deny, &BTreeSet::new());
        let tool = offered
            .iter()
            .find(|tool| tool.name == "tool/finish")
            .expect("the endsTurn tool is offered");
        assert!(tool
            .description
            .ends_with(pluginapi::approval::ENDS_TURN_DESCRIPTION));
        assert!(tool.description.starts_with("finishes the turn when asked"));
        let authored = catalog
            .get("tool/finish")
            .expect("cataloged")
            .descriptor
            .description
            .clone();
        assert!(!authored.contains(pluginapi::approval::ENDS_TURN_DESCRIPTION));
        assert_eq!(authored, "finishes the turn when asked");
        let plain = offered
            .iter()
            .find(|tool| tool.name == "tool/plain")
            .expect("plain tool offered");
        assert_eq!(plain.description, "plain tool");
    }
}
