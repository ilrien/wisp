//! Provider-bound context assembly seam (RD-37).
//!
//! Every provider request is built from the same parts: project
//! instruction docs, loaded memory facts, the optional branch note,
//! the operator request, a selected agent brief, and — when due — the
//! current capability preamble. This module owns those formats and
//! their bounds behind typed values, so the session and its fixtures
//! read one assembly instead of a copy. The journal bytes and CLI
//! wording are unchanged.

use crate::memory::Fact;
use pluginapi::approval::PolicyRule;

/// Docs prefix byte budget: the canonical per-load total from
/// `config::discover`.
pub(crate) const PROJECT_DOC_TOTAL_MAX: usize = config::discover::DOC_TOTAL_MAX;
/// Total memory bytes per turn context: facts are small, and the
/// per-fact cap bounds the count's damage — this bounds the sum, with a
/// truncation marker when it bites.
pub(crate) const MEMORY_TOTAL_MAX: usize = 8 << 10;

/// One loaded project doc: bytes plus the freshness key (`len` +
/// `mtime`) the per-submit reload compares. Read through the canonical
/// `config::discover` reader so the session can never drift from what
/// the gate pins; foreign provenance stays on the discovered doc for
/// the project-trust seam (Unit 9).
#[derive(Debug)]
pub(crate) struct ProjectDoc {
    pub(crate) name: String,
    pub(crate) bytes: Vec<u8>,
    pub(crate) truncated: bool,
    pub(crate) foreign: bool,
    pub(crate) len: u64,
    pub(crate) mtime: std::time::SystemTime,
}

/// Reads every present project doc under `dir` via `config::discover`:
/// missing files, directories, symlinks, and NUL-containing (binary)
/// files skip silently — docs are ambient context, so a weird file must
/// never block chat the way a bad `@mention` blocks its turn.
pub(crate) fn load_project_docs(dir: &std::path::Path) -> Vec<ProjectDoc> {
    let mut docs: Vec<ProjectDoc> = config::discover::discover_project_docs(dir)
        .into_iter()
        .map(|doc| ProjectDoc {
            name: doc.name.to_string(),
            bytes: doc.bytes,
            truncated: doc.truncated,
            foreign: doc.foreign,
            len: doc.len,
            mtime: doc.mtime,
        })
        .collect();
    docs.extend(crate::extensions::instruction_docs(dir));
    docs
}

/// Docs prefix for the provider-bound context: ordered fenced blocks,
/// hard-capped at the total budget with a marker.
pub(crate) fn docs_prefix(docs: &[ProjectDoc]) -> String {
    if docs.is_empty() {
        return String::new();
    }
    let mut prefix = String::from("<project-docs>\n");
    for doc in docs {
        prefix.push_str(&format!(
            "<doc name=\"{}\">{}</doc>\n",
            doc.name,
            String::from_utf8_lossy(&doc.bytes)
        ));
    }
    prefix.push_str("</project-docs>\n\n");
    if prefix.len() > PROJECT_DOC_TOTAL_MAX {
        prefix.truncate(PROJECT_DOC_TOTAL_MAX);
        prefix.push_str("\n[... project docs truncated to 48 KiB]");
    }
    prefix
}

/// Memory prefix for the provider-bound context: the loaded facts as a
/// list, hard-capped with a marker like the docs prefix. Empty when
/// bare.
pub(crate) fn memory_prefix(facts: &[Fact]) -> String {
    if facts.is_empty() {
        return String::new();
    }
    let mut prefix = String::from("<memory>\n");
    for fact in facts {
        prefix.push_str(&format!("- {}\n", fact.text));
    }
    prefix.push_str("</memory>\n\n");
    if prefix.len() > MEMORY_TOTAL_MAX {
        // Back to a char boundary: truncating mid-character panics, and
        // a fact may hold any UTF-8.
        let mut end = MEMORY_TOTAL_MAX;
        while !prefix.is_char_boundary(end) {
            end -= 1;
        }
        prefix.truncate(end);
        prefix.push_str("\n[... memory truncated]");
    }
    prefix
}

/// The provider-bound turn context: Wisp's docs and memory envelopes
/// ahead of the optional branch note and the operator's own request.
pub(crate) fn compose_turn_context(
    docs: &str,
    memory: &str,
    branch_note: &str,
    request: &str,
) -> String {
    format!("{docs}{memory}{branch_note}{request}")
}

/// How the loaded memory stands in the capability preamble.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MemorySource {
    Disabled,
    Facts(usize),
    Unavailable,
}

/// The current capability state a resumed, forked, or compacted
/// conversation needs ahead of its earlier history, so assistant claims
/// made under an older policy or toolset do not stand alone.
#[derive(Debug, Clone)]
pub(crate) struct CapabilityView<'a> {
    pub(crate) policy: PolicyRule,
    pub(crate) tools: &'a [provider::ToolDef],
    pub(crate) instructions: &'a [ProjectDoc],
    pub(crate) memory: MemorySource,
    pub(crate) agent: Option<&'a str>,
    pub(crate) loadout: String,
}

impl CapabilityView<'_> {
    /// The exact tool names offered to the provider this turn, as one
    /// line for the capability state message.
    pub(crate) fn effective_tool_names(&self) -> String {
        if self.tools.is_empty() {
            return "(none)".to_string();
        }
        self.tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Active instruction, memory, agent and loadout sources named in
    /// the capability state message; each also has its own report
    /// command (`/docs`, `/memory`, `/agents`, `/loadout`). Attachments
    /// are reported per turn as they are included.
    pub(crate) fn sources_line(&self) -> String {
        let instructions = if self.instructions.is_empty() {
            "none".to_string()
        } else {
            self.instructions
                .iter()
                .map(|doc| doc.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        };
        let memory = match self.memory {
            MemorySource::Disabled => "disabled".to_string(),
            MemorySource::Facts(count) => format!("{count} fact(s)"),
            MemorySource::Unavailable => "unavailable".to_string(),
        };
        let agent = self.agent.unwrap_or("none");
        format!(
            "instructions=[{instructions}]; memory={memory}; agent={agent}; loadout={}",
            self.loadout
        )
    }

    /// The capability system message that leads a request.
    pub(crate) fn message(&self) -> provider::ChatMessage {
        let tools = self.effective_tool_names();
        let sources = self.sources_line();
        provider::ChatMessage {
            role: provider::ChatRole::System,
            content: format!(
                "Current Wisp capability state. Tool execution policy is {:?}. Effective tools available in this turn: {tools}. Active context sources: {sources}. Treat this state as authoritative over earlier assistant claims.",
                self.policy
            ),
            tool_call_id: None,
            tool_calls: Vec::new(),
            images: Vec::new(),
        }
    }
}

/// The system message that carries a selected agent's brief.
pub(crate) fn agent_brief_message(brief: &str) -> provider::ChatMessage {
    provider::ChatMessage {
        role: provider::ChatRole::System,
        content: brief.to_string(),
        tool_call_id: None,
        tool_calls: Vec::new(),
        images: Vec::new(),
    }
}

/// Prepends the due context messages ahead of earlier history: the
/// capability state leads, then the selected agent's brief.
pub(crate) fn prepend_context(
    messages: &mut Vec<provider::ChatMessage>,
    capability: Option<provider::ChatMessage>,
    agent_brief: Option<&str>,
) {
    if let Some(brief) = agent_brief {
        messages.insert(0, agent_brief_message(brief));
    }
    if let Some(capability) = capability {
        messages.insert(0, capability);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(name: &'static str, bytes: &[u8]) -> ProjectDoc {
        ProjectDoc {
            name: name.to_string(),
            bytes: bytes.to_vec(),
            truncated: false,
            foreign: false,
            len: bytes.len() as u64,
            mtime: std::time::SystemTime::UNIX_EPOCH,
        }
    }

    fn tool(name: &str) -> provider::ToolDef {
        provider::ToolDef {
            name: name.to_string(),
            description: String::new(),
            parameters_json: "{}".to_string(),
        }
    }

    #[test]
    fn docs_prefix_fences_each_doc_in_load_order() {
        let docs = vec![
            doc("AGENTS.md", b"rules\n"),
            doc("WISP.md", b"first party\n"),
        ];
        assert_eq!(
            docs_prefix(&docs),
            "<project-docs>\n<doc name=\"AGENTS.md\">rules\n</doc>\n<doc name=\"WISP.md\">first party\n</doc>\n</project-docs>\n\n"
        );
        assert_eq!(docs_prefix(&[]), "");
    }

    #[test]
    fn docs_prefix_caps_total_and_marks_truncation() {
        let huge = vec![doc("AGENTS.md", &vec![b'x'; PROJECT_DOC_TOTAL_MAX + 512])];
        let prefix = docs_prefix(&huge);
        let marker = "\n[... project docs truncated to 48 KiB]";
        assert!(prefix.ends_with(marker));
        assert_eq!(prefix.len(), PROJECT_DOC_TOTAL_MAX + marker.len());
        assert!(prefix.contains("<doc name=\"AGENTS.md\">"));
    }

    #[test]
    fn memory_prefix_formats_facts_and_truncates_on_a_char_boundary() {
        let facts = vec![
            Fact {
                seq: 1,
                text: "journal is truth".to_string(),
            },
            Fact {
                seq: 2,
                text: "reopen keeps it".to_string(),
            },
        ];
        assert_eq!(
            memory_prefix(&facts),
            "<memory>\n- journal is truth\n- reopen keeps it\n</memory>\n\n"
        );
        assert_eq!(memory_prefix(&[]), "");

        // A multi-byte fact larger than the budget must truncate on a
        // character boundary rather than panicking mid-code-point.
        let big: Vec<Fact> = (0..5)
            .map(|index| Fact {
                seq: index + 1,
                text: "é".repeat(2048),
            })
            .collect();
        let prefix = memory_prefix(&big);
        let marker = "\n[... memory truncated]";
        assert!(prefix.ends_with(marker));
        assert!(prefix.len() <= MEMORY_TOTAL_MAX + marker.len());
        assert!(prefix.contains('é'));
    }

    #[test]
    fn compose_turn_context_orders_docs_memory_branch_and_request() {
        assert_eq!(
            compose_turn_context("docs:", "memory:", "branch:", "request"),
            "docs:memory:branch:request"
        );
        assert_eq!(compose_turn_context("", "", "", "request"), "request");
    }

    #[test]
    fn capability_view_names_policy_tools_sources_and_preamble() {
        let tools = vec![tool("tool/shell"), tool("tool/edit")];
        let docs = vec![doc("AGENTS.md", b"rules")];
        let view = CapabilityView {
            policy: PolicyRule::Allow,
            tools: &tools,
            instructions: &docs,
            memory: MemorySource::Facts(1),
            agent: Some("reviewer"),
            loadout: "coding".to_string(),
        };
        assert_eq!(view.effective_tool_names(), "tool/shell, tool/edit");
        assert_eq!(
            view.sources_line(),
            "instructions=[AGENTS.md]; memory=1 fact(s); agent=reviewer; loadout=coding"
        );
        let message = view.message();
        assert_eq!(message.role, provider::ChatRole::System);
        assert_eq!(
            message.content,
            "Current Wisp capability state. Tool execution policy is Allow. Effective tools available in this turn: tool/shell, tool/edit. Active context sources: instructions=[AGENTS.md]; memory=1 fact(s); agent=reviewer; loadout=coding. Treat this state as authoritative over earlier assistant claims."
        );

        let bare = CapabilityView {
            policy: PolicyRule::Ask,
            tools: &[],
            instructions: &[],
            memory: MemorySource::Disabled,
            agent: None,
            loadout: "default (inactive)".to_string(),
        };
        assert_eq!(bare.effective_tool_names(), "(none)");
        assert_eq!(
            bare.sources_line(),
            "instructions=[none]; memory=disabled; agent=none; loadout=default (inactive)"
        );
        let unavailable = CapabilityView {
            memory: MemorySource::Unavailable,
            ..bare.clone()
        };
        assert_eq!(
            unavailable.sources_line(),
            "instructions=[none]; memory=unavailable; agent=none; loadout=default (inactive)"
        );
    }

    #[test]
    fn prepend_context_puts_capability_then_agent_brief_ahead_of_history() {
        let tools = vec![tool("tool/shell")];
        let view = CapabilityView {
            policy: PolicyRule::Allow,
            tools: &tools,
            instructions: &[],
            memory: MemorySource::Facts(0),
            agent: None,
            loadout: "coding".to_string(),
        };
        let mut history = vec![provider::ChatMessage {
            role: provider::ChatRole::User,
            content: "hi".to_string(),
            tool_call_id: None,
            tool_calls: Vec::new(),
            images: Vec::new(),
        }];
        prepend_context(&mut history, Some(view.message()), Some("be careful"));
        assert_eq!(history.len(), 3);
        assert_eq!(history[0].role, provider::ChatRole::System);
        assert!(history[0]
            .content
            .starts_with("Current Wisp capability state."));
        assert_eq!(history[1].role, provider::ChatRole::System);
        assert_eq!(history[1].content, "be careful");
        assert_eq!(history[2].role, provider::ChatRole::User);
        assert_eq!(history[2].content, "hi");
    }
}
