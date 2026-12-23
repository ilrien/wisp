//! Whole-journal recall: one question, one request, the entire session.
//!
//! Every other reading of a long session in Wisp trades history for
//! room. Compaction folds the older turns into a summary so the next
//! turn fits; `/find` greps the transcript with a literal matcher so
//! an answer never costs a token. Both are honest about their loss:
//! the summary covers a range and says which, and the search returns
//! lines with the sequences it matched.
//!
//! `wisp recall` refuses to trade at all. It sends the **whole** journal
//! transcript — every operator note, every assistant message, every
//! tool output, in order, with the sequence numbers that `wisp replay`
//! and `/find` print — in exactly one request, and answers one
//! question about all of it.
//!
//! That is the point, and it is also the constraint: the plan is
//! measured before anything is sent, and a transcript over the budget
//! is **refused**, never silently chunked, summarised, or retrieved
//! into. A recall that quietly dropped history would answer with the
//! same confidence as one that read it all, and the operator would
//! have no way to tell which they got. So the budget is a refusal
//! line, and the receipt says exactly what went to the model.
//!
//! The transcript is what `/find` reads, so a frame this module sends
//! is a frame `/find` can cite: an answer can be checked against the
//! journal at the sequence numbers it came from.

use std::io::Write;
use std::path::Path;

use provider::{ChatMessage, ChatRequest, ChatRole, OpenAiAdapter, ProviderConfig, ThinkingLevel};

use crate::find::{collect_transcript, TranscriptLine};

/// The most transcript bytes one recall may send.
///
/// The ceiling is the product claim: a session that fits here is read
/// whole, and one that does not is refused with the measured size.
/// 8 MiB is roughly two million tokens of English — the scale of a
/// repository, not of a chat — and it is deliberately a *byte* bound,
/// so the refusal names a number the operator can compare against the
/// model's window without trusting a tokenizer Wisp does not vendor.
pub const RECALL_BUDGET_BYTES: u64 = 8 << 20;

/// The bytes the wrapper around the transcript takes: the question,
/// the instructions, and the frame markers added around each line.
const WRAPPER_RESERVE_BYTES: u64 = 4 << 10;

/// The system prompt a recall sends.
///
/// It names the one rule that makes the answer checkable: cite the
/// sequence numbers, because the operator can read them back with
/// `/find` or `wisp replay`.
pub const RECALL_SYSTEM: &str = "\
You are reading the complete, unabridged journal of one Wisp session: \
every operator message, every assistant reply, and every tool call \
output, in order, each prefixed with its journal sequence number.

Answer the operator's question using only this journal. You have the \
whole session, so answer the cross-cutting question — the one that \
needs several moments together — rather than the last few frames.

Rules:
- Cite the sequence numbers your claims rest on, like `#42` or `#41-#47`.
- A sequence range in a citation is read from the journal by the \
  operator, so never cite a number the text does not support.
- When the journal does not contain the answer, say exactly that and \
  name what would have been needed. Never fill the gap from general \
  knowledge of how such projects usually look.
- Be specific: name the file, the command, the error text, and the \
  decision as the journal writes them.";

/// One prepared recall: the measured prompt and what it will cost.
#[derive(Debug, Clone)]
pub struct RecallPlan {
    /// How many journals this plan reads (1 for a chat, more for a team).
    pub sessions: usize,
    /// Sequence numbers of the frames that will be sent.
    pub frames: Vec<u64>,
    /// The transcript bytes (not counting the wrapper).
    pub transcript_bytes: u64,
    /// The whole user message: instructions, transcript, question.
    pub message: String,
}

impl RecallPlan {
    /// What the operator is shown after an answer (or a dry run).
    ///
    /// Every number here is measured from the plan, never promised:
    /// the receipt is the evidence that the claim "one request, the
    /// whole session" held for this run.
    pub fn receipt(&self, provider: &str, model: &str) -> String {
        let span = match (self.frames.first(), self.frames.last()) {
            (Some(first), Some(last)) if first != last => format!("#{first}-#{last}"),
            (Some(only), _) => format!("#{only}"),
            _ => "none".to_string(),
        };
        // Across several journals a bare `#2-#3` would read as one
        // namespace, and two workers both have a `#2`. The count carries
        // the claim instead.
        let (team, span) = if self.sessions > 1 {
            (format!("{} sessions · ", self.sessions), String::new())
        } else {
            (String::new(), span)
        };
        format!(
            "recall · 1 request · {team}{} frame(s) {span} · {} · no chunking, no retrieval, no summary · {provider}/{model}",
            self.frames.len(),
            human(self.transcript_bytes),
        )
    }
}

/// Measures the whole transcript of `root` for one question.
///
/// Fails when the journal cannot be read and **refuses** when the
/// transcript does not fit [`RECALL_BUDGET_BYTES`]. The refusal is the
/// contract: this command either reads everything or sends nothing.
pub fn plan(root: &Path, question: &str, budget: u64) -> Result<RecallPlan, String> {
    plan_sessions(&[root.to_path_buf()], question, budget)
}

/// Discovers the worker sessions a parent journal is supervising.
///
/// Wisp's board runs each worker as a sibling journal named
/// `<parent>-board-<id>`, so a coordinator's whole team is one
/// directory listing away. That is the shape the long-context contest's
/// "agent workflow" lane actually needs: not one long chat, but a
/// *team* whose combined transcript no window would otherwise hold.
pub fn children(root: &Path) -> Vec<std::path::PathBuf> {
    let Some(parent) = root.parent() else {
        return Vec::new();
    };
    let Some(name) = root.file_name().and_then(|name| name.to_str()) else {
        return Vec::new();
    };
    let prefix = format!("{name}-board-");
    let mut found: Vec<std::path::PathBuf> = std::fs::read_dir(parent)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().is_dir())
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|dir| dir.starts_with(&prefix))
        })
        .map(|entry| entry.path())
        .collect();
    found.sort();
    found
}

/// Measures several journals as **one** request.
///
/// The coordinator's own journal and every worker's, in one context,
/// each section headed by its session name so a citation is still
/// checkable. This is the multi-agent reading: a worker's summary is a
/// model's account of the worker, while the worker's journal is the
/// worker — and a coordinator that can hold all of them stops relaying
/// findings through prose.
pub fn plan_sessions(
    roots: &[std::path::PathBuf],
    question: &str,
    budget: u64,
) -> Result<RecallPlan, String> {
    if roots.is_empty() {
        return Err("no journals to recall".to_string());
    }
    let mut message = String::new();
    let mut frames: Vec<u64> = Vec::new();
    let mut transcript_bytes = 0u64;
    let mut sessions = 0usize;
    for root in roots {
        if !root.is_dir() {
            return Err(format!(
                "no session at {} — name the journal with --session-root (a chat keeps one in .wisp-chat)",
                root.display()
            ));
        }
        let session = crate::session::live_session_id(root);
        let lines =
            collect_transcript(root, &session).map_err(|error| format!("journal: {error}"))?;
        if lines.is_empty() {
            continue;
        }
        sessions += 1;
        if roots.len() > 1 {
            // The session name is the citation namespace: two journals
            // both have a `#12`, so a bare sequence number would point at
            // two different frames.
            let name = root
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("session");
            message.push_str(&format!("=== session {name} ===\n"));
        }
        for line in &lines {
            message.push_str(&frame(line));
            transcript_bytes += line.text.len() as u64;
            frames.push(line.seq);
        }
        message.push('\n');
    }
    if frames.is_empty() {
        return Err("the journal holds no conversation to recall".to_string());
    }
    if transcript_bytes.saturating_add(WRAPPER_RESERVE_BYTES) > budget {
        return Err(format!(
            "refused: the whole transcript is {} and the budget is {} — \
             recall reads everything or sends nothing (raise --budget-kb, or use /compact \
             and ask the summary instead)",
            human(transcript_bytes),
            human(budget)
        ));
    }
    message.push_str("Question: ");
    message.push_str(question.trim());
    message.push('\n');
    Ok(RecallPlan {
        frames,
        transcript_bytes,
        message,
        sessions,
    })
}

/// One journal frame as the model reads it.
///
/// The sequence number leads, because it is the citation the operator
/// can check: `/find` and `wisp replay` print the same number for the
/// same frame.
fn frame(line: &TranscriptLine) -> String {
    let mut out = String::with_capacity(line.text.len() + 32);
    out.push_str(&format!("#{} {}\n", line.seq, line.role));
    out.push_str(line.text.trim_end());
    out.push_str("\n\n");
    out
}

/// The one request a recall makes.
///
/// Both surfaces build it here, so the shell and the slash command
/// cannot drift into asking different questions: a system prompt that
/// names the citation rule, and the whole measured transcript as one
/// user message. No tools — a recall answers, it does not act — and
/// thinking off, because the answer is a reading, not a turn.
pub fn request(plan: &RecallPlan, model: &str) -> ChatRequest {
    ChatRequest {
        model: model.to_string(),
        messages: vec![
            ChatMessage {
                role: ChatRole::System,
                content: RECALL_SYSTEM.to_string(),
                tool_calls: Vec::new(),
                tool_call_id: None,
                images: Vec::new(),
            },
            ChatMessage {
                role: ChatRole::User,
                content: plan.message.clone(),
                tool_calls: Vec::new(),
                tool_call_id: None,
                images: Vec::new(),
            },
        ],
        tools: Vec::new(),
        thinking: ThinkingLevel::Off,
    }
}

/// Prints the answer, or the measured refusal, and returns the exit code.
///
/// Kept out of [`crate::main`]'s arm so the argv layer stays a parser:
/// everything a recall decides is decided here, against a plan.
pub fn report(
    plan: &RecallPlan,
    provider: &str,
    model: &str,
    dry_run: bool,
    out: &mut impl Write,
    err: &mut impl Write,
) -> std::io::Result<()> {
    if dry_run {
        writeln!(
            out,
            "would send {} frame(s), {}, in one request to {provider}/{model}",
            plan.frames.len(),
            human(plan.transcript_bytes),
        )?;
        writeln!(out, "{}", plan.receipt(provider, model))?;
    }
    err.flush()?;
    Ok(())
}

/// Resolves the adapter for a provider from the stored credentials.
///
/// Recall never invents an endpoint: it uses the same credential store
/// and the same shape table as every other call, so a provider that
/// works in a session works here.
pub fn adapter(provider: &str) -> Result<OpenAiAdapter, String> {
    let path = config::credentials::default_path().map_err(|error| error.to_string())?;
    let entries = config::credentials::load_file(&path).map_err(|error| error.to_string())?;
    let creds = config::credentials::resolve(&entries, provider)
        .map_err(|error| format!("{error} — run `wisp login {provider}` first"))?;
    let url = if creds.base_url.trim().is_empty() {
        provider::default_base_url(provider)
            .ok_or_else(|| format!("no base URL stored for {provider}"))?
            .to_string()
    } else {
        creds.base_url.trim().to_string()
    };
    OpenAiAdapter::with_shape(
        &ProviderConfig::new(&url, &creds.api_key, "recall"),
        provider::shape_for_provider(provider),
    )
    .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(seq: u64, role: &str, text: &str) -> TranscriptLine {
        TranscriptLine {
            seq,
            role: role.to_string(),
            text: text.to_string(),
        }
    }

    #[test]
    fn a_frame_leads_with_the_sequence_a_reader_can_cite() {
        let rendered = frame(&line(42, "assistant", "the migration failed\n"));
        assert_eq!(rendered, "#42 assistant\nthe migration failed\n\n");
    }

    #[test]
    fn the_receipt_names_the_count_the_span_and_the_bytes() {
        let plan = RecallPlan {
            sessions: 1,
            frames: vec![3, 7, 11],
            transcript_bytes: 4096,
            message: String::new(),
        };
        let receipt = plan.receipt("subq", "subq-savant-latest");
        assert!(receipt.contains("1 request"), "{receipt}");
        assert!(receipt.contains("3 frame(s)"), "{receipt}");
        assert!(receipt.contains("#3-#11"), "{receipt}");
        assert!(receipt.contains("4 KB"), "{receipt}");
        assert!(receipt.contains("no chunking"), "{receipt}");
        assert!(receipt.contains("subq"), "{receipt}");
    }

    #[test]
    fn one_frame_reads_as_one_number_not_a_range() {
        let plan = RecallPlan {
            sessions: 1,
            frames: vec![9],
            transcript_bytes: 1,
            message: String::new(),
        };
        let receipt = plan.receipt("loopback", "m");
        assert!(receipt.contains("#9"), "{receipt}");
        assert!(!receipt.contains("#9-#9"), "{receipt}");
    }
}

/// The prompt the baseline asks for: the lossy machine, on purpose.
///
/// `--baseline summary` does what every harness without a giant window
/// does — compress first, answer second — so the two answers can be
/// compared on the same session and the same question. It is not a
/// straw man: it is the ordinary practice, and the compression target is
/// the ordinary one.
pub const SUMMARY_SYSTEM: &str = "\
Compress this session for another engineer who has to continue the work. \
Keep: the goal, the constraints, what was tried, what failed and why, \
the decisions made and the current state. Be dense and specific; name \
files, commands and error text. You are compressing, so a detail that \
does not obviously matter yet should be dropped.";

/// The instruction that keeps the baseline honest: the summary is the
/// only context it gets.
const BASELINE_SYSTEM: &str = "\
Answer the operator's question from the session summary below. The \
summary was written by compressing the session, so answer only what it \
supports and name any gap it leaves. Do not infer the missing frames.";

/// A recall's request built from an arbitrary context instead of the
/// journal — the baseline half of `--baseline summary`.
pub fn from_context(system: &str, context: &str, question: &str, model: &str) -> ChatRequest {
    ChatRequest {
        model: model.to_string(),
        messages: vec![
            ChatMessage {
                role: ChatRole::System,
                content: system.to_string(),
                tool_calls: Vec::new(),
                tool_call_id: None,
                images: Vec::new(),
            },
            ChatMessage {
                role: ChatRole::User,
                content: context.to_string(),
                tool_calls: Vec::new(),
                tool_call_id: None,
                images: Vec::new(),
            },
            ChatMessage {
                role: ChatRole::User,
                content: format!("Question: {}", question.trim()),
                tool_calls: Vec::new(),
                tool_call_id: None,
                images: Vec::new(),
            },
        ],
        tools: Vec::new(),
        thinking: ThinkingLevel::Off,
    }
}

/// The compression request: one message carrying the whole transcript.
pub fn summary_request(plan: &RecallPlan, model: &str) -> ChatRequest {
    from_context(
        SUMMARY_SYSTEM,
        &plan.message,
        "Compress this session.",
        model,
    )
}

/// The baseline's answer request: the summary, then the question.
pub fn baseline_request(summary: &str, question: &str, model: &str) -> ChatRequest {
    let context = format!("Session summary (compressed):\n\n{summary}");
    from_context(BASELINE_SYSTEM, &context, question, model)
}

/// A byte count the way an operator reads it.
///
/// A receipt is a claim about size, so "0 KB" for a small session would
/// be a claim the measurement does not support.
pub fn human(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{} KB", bytes / 1024)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

/// How much of the session the baseline kept, as a percentage.
///
/// The number the comparison exists for: the compressed context is what
/// the ordinary harness would have put in front of the model, and the
/// operator never sees how small it was.
pub fn kept_percent(transcript_bytes: u64, summary_bytes: u64) -> f64 {
    if transcript_bytes == 0 {
        return 0.0;
    }
    (summary_bytes as f64 / transcript_bytes as f64) * 100.0
}

#[cfg(test)]
mod human_tests {
    use super::human;

    #[test]
    fn a_receipt_never_rounds_a_real_session_to_zero() {
        assert_eq!(human(0), "0 B");
        assert_eq!(human(812), "812 B");
        assert_eq!(human(4096), "4 KB");
        assert_eq!(human(3_686_400), "3.5 MB");
    }
}

#[cfg(test)]
mod team_tests {
    use super::*;

    #[test]
    fn a_team_receipt_counts_the_sessions_it_read() {
        let plan = RecallPlan {
            sessions: 3,
            frames: vec![1, 2, 3],
            transcript_bytes: 2 << 20,
            message: String::new(),
        };
        let receipt = plan.receipt("subq", "subq-savant-latest");
        assert!(receipt.contains("3 sessions"), "{receipt}");
        assert!(receipt.contains("2.0 MB"), "{receipt}");
    }

    #[test]
    fn a_lone_session_receipt_keeps_its_old_shape() {
        let plan = RecallPlan {
            sessions: 1,
            frames: vec![4],
            transcript_bytes: 1024,
            message: String::new(),
        };
        assert!(!plan.receipt("subq", "m").contains("sessions"));
    }
}
