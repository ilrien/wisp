//! Journal-to-view projection seam (RD-37).
//!
//! `/resume`, session open, `/diff`, the report, and the terminal
//! surfaces read one projection of the journal into the shared
//! presentation-neutral view. This module owns that projection and the
//! replay accounting rebuilt beside it, so a resumed session and a live
//! one converge through one tested interface. The journal format is
//! untouched.

use frontend::view::{SessionView as ChatView, ToolStatus};
use looplib::CallUsage;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// What the session has spent so far.
///
/// Seeded from the journal at open — a resumed session has spent
/// already — and accumulated per round. The strip's state line says
/// it as the tokens so far and the cost so far.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct SessionUsage {
    /// A request may have reached the provider without a settled charge.
    pub(crate) estimated_attempt_pending: bool,
    /// A legacy strict reservation whose usage could still be unknown.
    pub(crate) legacy_reservation_pending: bool,
    /// The attempt id of an outstanding strict paid reservation, or 0.
    pub(crate) paid_pending_attempt: u64,
    /// The ceiling recorded by the outstanding strict paid reservation.
    pub(crate) paid_pending_reserved_micro: u64,
    /// Highest strict paid attempt id seen by replay.
    pub(crate) paid_attempt_high: u64,
    /// A settled paid request exceeded its recorded reservation ceiling.
    pub(crate) paid_overrun: bool,
    /// Paid reservation records were malformed, nested, or mismatched.
    pub(crate) paid_inconsistent: bool,
    /// How many provider rounds were billed.
    pub(crate) turns: u64,
    /// Prompt tokens billed so far.
    pub(crate) prompt: u64,
    /// Completion tokens billed so far.
    pub(crate) completion: u64,
    /// Cost billed so far, in micro-USD.
    pub(crate) cost_micro: u64,
    /// Provider latency summed over the billed rounds, in ms.
    pub(crate) latency_ms: u64,
    /// How many billed rounds carried no price estimate.
    pub(crate) unpriced: u64,
    /// Provider rounds whose usage was not reported. Unknown is not zero.
    pub(crate) incomplete: u64,
    /// The tokens the model was last given: the context's own size.
    ///
    /// A reading of the last round, not a sum: the context is what
    /// the model was handed most recently, and it grows with the
    /// conversation rather than accumulating.
    pub(crate) context_used: u64,
}

impl SessionUsage {
    /// Adds one round: reported usage is billed, unreported usage is
    /// counted as incomplete and never added to token or cost totals.
    pub(crate) fn add(&mut self, billed: &CallUsage) {
        if !billed.reported {
            self.incomplete = self.incomplete.saturating_add(1);
            return;
        }
        self.turns = self.turns.saturating_add(1);
        self.prompt = self.prompt.saturating_add(billed.prompt_tokens);
        self.completion = self.completion.saturating_add(billed.completion_tokens);
        self.latency_ms = self.latency_ms.saturating_add(billed.latency_ms);
        match billed.cost_usd_micro {
            Some(micro) => self.cost_micro = self.cost_micro.saturating_add(micro),
            None => self.unpriced = self.unpriced.saturating_add(1),
        }
        // The context is what the model was handed: fresh prompt
        // plus cache. Reading only the fresh side would understate a
        // cached turn's fill against the window.
        self.context_used = billed
            .prompt_tokens
            .saturating_add(billed.cache_read_tokens)
            .saturating_add(billed.cache_write_tokens);
    }
}

/// Rebuilt-transcript statistics for resume notices.
pub(crate) struct RebuildStats {
    pub(crate) users: usize,
    pub(crate) turns: usize,
    pub(crate) summaries: usize,
    pub(crate) settled_done: usize,
    pub(crate) settled_failed: usize,
    /// Terminal outcomes that are neither success nor failure: the
    /// loop settles a cancelled call as unknown with the reason
    /// `cancelled`. A crash-orphaned call the reconciler settles is
    /// outcome-unknown too, but with the reconciler's own reason —
    /// and that one counts as failed, the way it always has: a process
    /// that died is not an operator who stopped. The report reads a
    /// true cancellation as `cancelled`, never as `done`.
    pub(crate) settled_cancelled: usize,
    /// Admissions with no settle: the previous process died first.
    pub(crate) admitted_failed: usize,
    /// Highest `call-N` sequence seen, for post-resume id seeding.
    pub(crate) max_call_seq: u64,
    /// Every durable call id, including provider-originated ids.
    pub(crate) call_ids: BTreeSet<String>,
    /// Whether replay saw a recovered torn tail. A repair can leave a
    /// valid prefix while still hiding an unknown call-id frame, so the
    /// provider-call namespace must remain fail-closed.
    pub(crate) incomplete: bool,
    /// The delivery tokens of the steered messages the journal records.
    ///
    /// A token here is a message that was delivered: the journal is the
    /// receipt, so a session that restarts does not deliver those
    /// messages a second time.
    pub(crate) steered_tokens: BTreeSet<String>,
    /// The delivery tokens of the commands the journal records.
    ///
    /// A token here is a command that ran: the journal is the receipt,
    /// so a session that restarts does not run those commands a second
    /// time.
    pub(crate) command_tokens: BTreeSet<String>,
    /// What the replayed rounds billed, so a resumed session's strip
    /// says the tokens and the cost it has already spent.
    pub(crate) usage: SessionUsage,
}

fn call_seq(name: &str) -> Option<u64> {
    name.strip_prefix("call-")?.parse().ok()
}

/// Recover the human-facing tool label written by `AgentLoop`'s
/// admission frame. The call id remains the durable identity; the
/// label is presentation-only, so malformed/empty legacy payloads
/// safely fall back to that identity.
fn replay_tool_label(payload: &[u8], call: &str) -> String {
    let text = String::from_utf8_lossy(payload);
    // The admission's first line is the tool name; a second line, when
    // the journal carries one, is the call's arguments.
    let first = text.lines().next().unwrap_or("");
    first
        .strip_prefix("tool=")
        .filter(|name| !name.is_empty() && name.len() <= 256)
        .map(str::to_string)
        .unwrap_or_else(|| call.to_string())
}

/// The arguments an admission frame carries after the tool name, when
/// the journal has them. Older journals carry the name alone; the
/// replay then learns the arguments from the settle's run fact.
fn replay_admission_args(payload: &[u8]) -> Option<&[u8]> {
    let newline = payload.iter().position(|&byte| byte == b'\n')?;
    let rest = &payload[newline + 1..];
    if rest.is_empty() {
        None
    } else {
        Some(rest)
    }
}

/// The echo fallback's tail: the pointer that says no provider
/// answered this turn. It lives here, in one place, because the replay
/// has to recognise an older echo by its shape — the prefix and this
/// tail together are what say "this line is a fallback, not a model's
/// answer".
pub(crate) const ECHO_TAIL: &str = "(run `wisp login` for live chat)";

/// The provider's envelope, stripped out of a replayed turn.
///
/// The envelope — `<project-docs>` around the docs Wisp injected, and a
/// `<doc name="...">` fence around each one — is wire syntax for the
/// provider, not conversation. A turn that no provider answered used
/// to echo its whole provider-bound context back, so the envelope came
/// back with it: the operator's transcript showed markup they never
/// typed, and the journal recorded it, so a resumed session replayed it
/// too.
///
/// The echo no longer produces the envelope, and this strips it out of
/// the older journals that hold one. The journal keeps its bytes — the
/// record is the record — and the transcript shows the conversation.
///
/// The strip is narrow on purpose. Only a line that is an echo in
/// shape is rewritten, only the envelope at the head of its context is
/// removed, and a model that answers with markup of its own is left
/// alone.
pub(crate) fn strip_provider_envelope(text: &str) -> String {
    const PREFIX: &str = "echo: ";
    const OPEN: &str = "<project-docs>";
    const CLOSE: &str = "</project-docs>";
    let Some(rest) = text.strip_prefix(PREFIX) else {
        return text.to_string();
    };
    let Some(body) = rest.strip_suffix(ECHO_TAIL) else {
        return text.to_string();
    };
    let Some(start) = body.find(OPEN) else {
        return text.to_string();
    };
    let Some(end) = body[start..].find(CLOSE).map(|at| start + at + CLOSE.len()) else {
        return text.to_string();
    };
    // The envelope belongs at the head of the context. Anywhere else
    // it is the operator's own text, and their words are not ours to
    // cut.
    if !body[..start].trim().is_empty() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    out.push_str(PREFIX);
    out.push_str(&body[..start]);
    out.push_str(body[end..].trim_start_matches('\n'));
    out.push_str(ECHO_TAIL);
    out
}

#[cfg(test)]
/// A journal whose facts exercise both replay projections: an
/// admission that carries its arguments, a settle whose run fact
/// carries raw argument JSON and no subject (the loop's writer),
/// an approval the gate decided, and a second call that never
/// settles. The parity and render tests read the same fixture.
pub(crate) fn replay_parity_fixture(dir: &Path) -> corelib::SessionId {
    let segdir = dir.join("segments");
    std::fs::create_dir_all(&segdir).expect("segments dir");
    let session_id = corelib::SessionId::new("chat").expect("static session id");
    let branch = corelib::BranchId::new("b").expect("static branch");
    let args = br#"{"path":"docs/roadmap.md"}"#;
    let shell_args = br#"{"command":"sleep 8"}"#;
    use corelib::segments::{LockedSegmentWriter, SegmentConfig};
    let (mut writer, _notice) = LockedSegmentWriter::create_or_recover_with_quota(
        &segdir,
        session_id.clone(),
        corelib::writer::WriteMode::Strict,
        SegmentConfig {
            max_segment_bytes: 1 << 20,
        },
        corelib::quota::QuotaConfig {
            budget_bytes: 1 << 26,
        },
    )
    .expect("writer opens");
    let mut seq = 0u64;
    let mut append = |kind: corelib::EventKind, call: Option<&str>, payload: Vec<u8>| {
        seq += 1;
        let event = corelib::EventEnvelope {
            session: session_id.clone(),
            branch: branch.clone(),
            sequence: corelib::Sequence::new(seq).expect("valid seq"),
            parent: if seq == 1 {
                None
            } else {
                Some(corelib::Sequence::new(seq - 1).expect("valid seq"))
            },
            kind,
            call: call.map(|call| corelib::CallId::new(call).expect("valid call")),
            plugin: matches!(kind, corelib::EventKind::Custom)
                .then_some(corelib::PluginId::new("loop").expect("valid plugin")),
            schema: corelib::SchemaVersion::V0,
            payload,
        };
        writer
            .append(&corelib::encode_envelope(&event).into_bytes())
            .expect("frame appends");
    };
    let mut admission = b"tool=fs/read\n".to_vec();
    admission.extend_from_slice(args);
    append(corelib::EventKind::CallAdmitted, Some("call-1"), admission);
    append(
        corelib::EventKind::Message,
        Some("call-1"),
        b"ok\n".to_vec(),
    );
    append(
        corelib::EventKind::CallSettled,
        Some("call-1"),
        vec![0, 0, 0, 0],
    );
    let fact = looplib::RunFact::Call {
        call: "call-1".to_string(),
        tool: "fs/read".to_string(),
        subject: String::new(),
        arguments: String::from_utf8_lossy(args).into_owned(),
        status: "done".to_string(),
        took_ms: 4200,
        reason: String::new(),
    };
    let mut tagged = looplib::RUN_FACT_SCHEMA.as_bytes().to_vec();
    tagged.push(b'\n');
    tagged.extend_from_slice(fact.encode().expect("call fact encodes").as_bytes());
    append(corelib::EventKind::Custom, Some("call-1"), tagged);
    let approval = looplib::RunFact::Approval {
        tool: "fs/read".to_string(),
        scope: "docs/roadmap.md".to_string(),
        decision: "AllowedByAsk".to_string(),
        detail: "approver allowed".to_string(),
    };
    let mut tagged = looplib::RUN_FACT_SCHEMA.as_bytes().to_vec();
    tagged.push(b'\n');
    tagged.extend_from_slice(approval.encode().expect("approval fact encodes").as_bytes());
    append(corelib::EventKind::Custom, None, tagged);
    let mut admission = b"tool=bash/run\n".to_vec();
    admission.extend_from_slice(shell_args);
    append(corelib::EventKind::CallAdmitted, Some("call-2"), admission);
    writer.commit().expect("frames commit");
    session_id
}

/// Shared journal-to-view projection (EVE-67): `/resume` and session
/// open converge through this one path. Assistant messages rebuild the
/// transcript; a call's own output joins the call's row, which the
/// admission frame opens, so a resumed session reads like the session
/// that was recorded. User-prompt notes and compaction summaries
/// rebuild the transcript too; the tool strip restores from
/// admission/settle pairs with outcomes read through the core
/// terminal codec. Turn markers are loop bookkeeping (skipped);
/// unknown customs stay system lines; usage frames stay billing
/// facts for `wisp usage`. Admissions with no settle fail closed.
pub(crate) fn rebuild_view_from_journal(
    view: &mut ChatView,
    root: &Path,
    session: &corelib::SessionId,
) -> Result<RebuildStats, String> {
    use std::collections::HashSet;
    let mut stats = RebuildStats {
        users: 0,
        turns: 0,
        summaries: 0,
        settled_done: 0,
        settled_failed: 0,
        settled_cancelled: 0,
        admitted_failed: 0,
        max_call_seq: 0,
        call_ids: BTreeSet::new(),
        incomplete: false,
        steered_tokens: BTreeSet::new(),
        command_tokens: BTreeSet::new(),
        usage: SessionUsage::default(),
    };
    let mut admitted: BTreeMap<String, String> = BTreeMap::new();
    let mut call_rows: BTreeMap<String, usize> = BTreeMap::new();
    let mut settled: HashSet<String> = HashSet::new();
    corelib::segments::replay_session_dir(&root.join("segments"), session, |item| {
        let corelib::journal::ReplayItem::Record(record) = item else {
            stats.incomplete = true;
            view.push_system("recovered torn journal tail; the dropped frame is not projected");
            return true;
        };
        let event = record.event();
        match event.kind {
            corelib::EventKind::Message => {
                // A message frame with a call id is that call's
                // *output*; one without is the assistant's text. The
                // live view puts the output in the call's row, and
                // the replay puts it in the same row: a resumed
                // session has to read like the session that was
                // recorded, or the transcript is two documents.
                //
                // An output whose admission is missing has no row to
                // join, so it stays an assistant line — the honest
                // answer for a frame that says what came back and
                // not what asked for it.
                //
                // Only the frames that become assistant LINES count
                // as assistant turns. A tool output is a message
                // frame too, and counting it inflates the number the
                // operator reads ("restored 1 user line(s), 4
                // assistant turn(s)") and feeds the `/compact`
                // nudge a count that is not turns.
                let text = String::from_utf8_lossy(&event.payload);
                match event
                    .call
                    .as_ref()
                    .and_then(|call| call_rows.get(call.as_str()))
                {
                    Some(&row) => view.attach_result(row, &text),
                    None => {
                        stats.turns += 1;
                        view.begin_assistant();
                        // An older echo carries the provider's envelope
                        // in the journal; the transcript does not show
                        // wire syntax, so the replay drops it.
                        view.append_chunk(&strip_provider_envelope(&text));
                    }
                }
            }
            corelib::EventKind::Custom => {
                let text = String::from_utf8_lossy(&event.payload);
                if let Some(body) = text
                    .strip_prefix(looplib::RUN_FACT_SCHEMA)
                    .and_then(|body| body.strip_prefix('\n'))
                {
                    // A run fact: a settled call's duration, or an
                    // approval the gate decided. The transcript rows
                    // are already rebuilt from the call frames; the
                    // fact says how each call ended and what each
                    // approval covered, so the report reads the same
                    // document from the journal as from the screen.
                    match looplib::RunFact::parse(body) {
                        Some(looplib::RunFact::Call {
                            call,
                            tool,
                            subject,
                            arguments,
                            status,
                            took_ms,
                            reason,
                        }) => {
                            if let Some(&row) = call_rows.get(call.as_str()) {
                                let done = status == "done";
                                let status = if done {
                                    ToolStatus::Done
                                } else {
                                    ToolStatus::Failed
                                };
                                // Two writers journal run facts: the
                                // loop's dispatch carries the raw
                                // argument JSON, the session's drain
                                // carries the detail the live row
                                // shows. The replay reads both as the
                                // live row reads them — named detail,
                                // never wire JSON — so a resumed row
                                // and a live row say the same thing.
                                let detail = crate::callargs::detail(
                                    arguments.as_bytes(),
                                    crate::session::CALL_ARGS_MAX,
                                )
                                .unwrap_or_else(|| arguments.clone());
                                view.settle_call_fact(
                                    row,
                                    &detail,
                                    status,
                                    &reason,
                                    Some(std::time::Duration::from_millis(took_ms)),
                                );
                                // The strip's row names what the call
                                // acted on, as the live strip does;
                                // the fact carries the subject the
                                // live row drew, with the arguments
                                // as the fallback for older facts.
                                let name = admitted.get(call.as_str()).cloned().unwrap_or(tool);
                                let subject = if subject.is_empty() {
                                    crate::callargs::subject(&name, arguments.as_bytes())
                                } else {
                                    subject
                                };
                                view.set_tool_detail(&name, status, &subject, &reason);
                                // The strip's elapsed is a settle fact,
                                // not a detail: set_tool_detail clears
                                // it, so the replay writes it back the
                                // way the live strip does — a resumed
                                // row says how long the call took, just
                                // as the live row did.
                                view.settle_tool(
                                    &name,
                                    status,
                                    std::time::Duration::from_millis(took_ms),
                                );
                            }
                        }
                        Some(looplib::RunFact::Approval {
                            tool,
                            scope,
                            decision,
                            detail,
                        }) => {
                            // The view draws a human-decided approval
                            // and keeps every fact; an automatic grant
                            // or a denial draws no line. The journal
                            // carries the verdict either way.
                            view.push_approval(&tool, &scope, &decision, &detail);
                        }
                        None => {
                            view.push_system("unrecognised run fact; the report may miss a row");
                        }
                    }
                } else if let Some(note) = text
                    .strip_prefix(looplib::USER_NOTE_SCHEMA)
                    .and_then(|body| body.strip_prefix('\n'))
                {
                    stats.users += 1;
                    view.push_user(note);
                } else if let Some(body) = text
                    .strip_prefix(looplib::STEER_NOTE_SCHEMA)
                    .and_then(|body| body.strip_prefix('\n'))
                {
                    // A steered message: the token is the receipt, and
                    // the message is a user line like any other — the
                    // supervisor's words are the operator's words as
                    // far as the transcript is concerned.
                    let (token, message) = body.split_once('\n').unwrap_or((body, ""));
                    if !token.is_empty() {
                        stats.steered_tokens.insert(token.to_string());
                    }
                    stats.users += 1;
                    view.push_user(message);
                } else if let Some(body) = text
                    .strip_prefix(looplib::CMD_NOTE_SCHEMA)
                    .and_then(|body| body.strip_prefix('\n'))
                {
                    // A command a supervisor ran: the token is the
                    // receipt, and the command is not a line of the
                    // conversation — it is control the session
                    // executed, and the transcript shows what it did.
                    let (token, _rest) = body.split_once('\n').unwrap_or((body, ""));
                    if !token.is_empty() {
                        stats.command_tokens.insert(token.to_string());
                    }
                } else if text.starts_with(looplib::COMPACTION_SCHEMA) {
                    stats.summaries += 1;
                    let header = text.lines().nth(1).unwrap_or("");
                    view.push_system(&format!("compacted history ({header})"));
                } else if text.starts_with(looplib::TURN_MARKER_SCHEMA) {
                    // Loop bookkeeping, not transcript.
                } else if let Some(body) = text
                    .strip_prefix(looplib::PROVIDER_FAILURE_SCHEMA)
                    .and_then(|body| body.strip_prefix('\n'))
                {
                    // A provider failure replays as the live one drew
                    // it: one human line, the raw payload behind the
                    // expand chord. The fact carries both readings, so
                    // a resumed session says exactly what the live one
                    // said — and still keeps the raw body out of the
                    // chat lines.
                    if let Some(failure) = looplib::ProviderFailure::parse(body) {
                        let human = crate::session::provider_failure_line(
                            &failure.provider,
                            &failure.class,
                            &failure.detail,
                        );
                        view.push_provider_error(&human, &failure.raw);
                    }
                } else if let Some(body) = text
                    .strip_prefix(looplib::IMAGE_ATTACHED_SCHEMA)
                    .and_then(|body| body.strip_prefix('\n'))
                {
                    // An attachment replays as the live one drew it:
                    // the same human line, the same image record. The
                    // stored path rejoins this root, so a moved
                    // session still finds its assets beside its
                    // journal; a missing file keeps its row with no
                    // bytes behind it, and the row says so.
                    if let Some(attached) = looplib::ImageAttached::parse(body) {
                        view.push_system(&format!(
                            "included @{} as image ({} byte(s) → {})",
                            attached.path,
                            attached.bytes_len,
                            root.join(&attached.stored).display()
                        ));
                        view.push_image(
                            &attached.path,
                            root.join(&attached.stored),
                            &attached.media,
                            attached.bytes_len,
                            attached.width,
                            attached.height,
                        );
                    }
                } else if let Some(body) = text
                    .strip_prefix(looplib::SPEND_ATTEMPT_SCHEMA)
                    .and_then(|body| body.strip_prefix('\n'))
                {
                    stats.usage.estimated_attempt_pending = !matches!(
                        looplib::SpendAttempt::parse_body(body),
                        Some(looplib::SpendAttempt::Settled)
                    );
                } else if let Some(body) = text
                    .strip_prefix(looplib::SPEND_RESERVATION_SCHEMA)
                    .and_then(|body| body.strip_prefix('\n'))
                {
                    stats.usage.legacy_reservation_pending = !matches!(
                        looplib::SpendReservation::parse_body(body),
                        Some(looplib::SpendReservation::Settled)
                    );
                } else if let Some(body) = text
                    .strip_prefix(looplib::PAID_RESERVATION_SCHEMA)
                    .and_then(|body| body.strip_prefix('\n'))
                {
                    match looplib::PaidReservationRecord::parse(body) {
                        Some(looplib::PaidReservationRecord::Reserved {
                            attempt,
                            reserved_micro,
                            ..
                        }) => {
                            if stats.usage.paid_pending_attempt != 0
                                || attempt <= stats.usage.paid_attempt_high
                            {
                                stats.usage.paid_inconsistent = true;
                            }
                            stats.usage.paid_pending_attempt = attempt;
                            stats.usage.paid_pending_reserved_micro = reserved_micro;
                            stats.usage.paid_attempt_high =
                                stats.usage.paid_attempt_high.max(attempt);
                        }
                        Some(looplib::PaidReservationRecord::Settled {
                            attempt,
                            cost_micro,
                            reserved_micro,
                            within,
                            ..
                        }) => {
                            if stats.usage.paid_pending_attempt != attempt
                                || reserved_micro != stats.usage.paid_pending_reserved_micro
                            {
                                stats.usage.paid_inconsistent = true;
                            }
                            if stats.usage.paid_pending_attempt == attempt {
                                stats.usage.paid_pending_attempt = 0;
                                stats.usage.paid_pending_reserved_micro = 0;
                            }
                            if !within || cost_micro > reserved_micro {
                                stats.usage.paid_overrun = true;
                            }
                            stats.usage.paid_attempt_high =
                                stats.usage.paid_attempt_high.max(attempt);
                        }
                        None => {
                            stats.usage.paid_inconsistent = true;
                        }
                    }
                } else if text.starts_with("eve/") {
                    // An internal protocol event — session-phase and
                    // kin: machinery talking to itself. The journal
                    // keeps the fact; the transcript is not its
                    // surface. A plugin's own custom event is not
                    // Wisp's protocol, and still reads below.
                } else {
                    view.push_system(&format!("custom: {text}"));
                }
            }
            corelib::EventKind::CallAdmitted => {
                if let Some(call) = event.call.as_ref().map(|call| call.as_str().to_string()) {
                    stats.call_ids.insert(call.clone());
                    if let Some(seq) = call_seq(&call) {
                        stats.max_call_seq = stats.max_call_seq.max(seq);
                    }
                    let label = replay_tool_label(&event.payload, &call);
                    // The admission carries the arguments when the
                    // journal has them, so the replayed row names what
                    // the call acted on from the moment it appears —
                    // even a call that never settles. Older journals
                    // carry the name alone; the run fact fills the
                    // row at settle.
                    let args = replay_admission_args(&event.payload);
                    let subject = args
                        .map(|args| crate::callargs::subject(&label, args))
                        .unwrap_or_default();
                    let detail = args
                        .and_then(|args| {
                            crate::callargs::detail(args, crate::session::CALL_ARGS_MAX)
                        })
                        .unwrap_or_default();
                    view.set_tool_detail(&label, ToolStatus::Running, &subject, "");
                    // The call is a row in the transcript, as it is in
                    // the live view: the same name and the same named
                    // detail the live row drew.
                    let row = view.push_call(&label, &detail);
                    call_rows.insert(call.clone(), row);
                    admitted.insert(call, label);
                }
            }
            corelib::EventKind::CallSettled => {
                if let Some(call) = event.call.as_ref().map(|call| call.as_str().to_string()) {
                    stats.call_ids.insert(call.clone());
                    if let Some(seq) = call_seq(&call) {
                        stats.max_call_seq = stats.max_call_seq.max(seq);
                    }
                    let outcome = corelib::segments::terminal_outcome(record.raw_bytes()).ok();
                    let done = matches!(outcome, Some(corelib::segments::CallOutcome::Settled));
                    // The reason tells a stop apart from a death: the
                    // loop journals `cancelled` for the first and the
                    // reconciler its own reason for the second, under
                    // the same outcome code.
                    let reason = event
                        .payload
                        .get(4..)
                        .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
                        .unwrap_or_default();
                    let cancelled =
                        matches!(outcome, Some(corelib::segments::CallOutcome::Unknown))
                            && reason == looplib::CANCEL_SETTLE_REASON;
                    let label = admitted
                        .get(&call)
                        .cloned()
                        .unwrap_or_else(|| replay_tool_label(&event.payload, &call));
                    let status = if done {
                        ToolStatus::Done
                    } else {
                        ToolStatus::Failed
                    };
                    view.set_tool(&label, status);
                    if !done {
                        view.set_tool_reason(&label, &reason);
                    }
                    if let Some(&row) = call_rows.get(&call) {
                        view.settle_call_fact(
                            row,
                            "",
                            status,
                            if done { "" } else { &reason },
                            None,
                        );
                    }
                    if done {
                        stats.settled_done += 1;
                    } else if cancelled {
                        stats.settled_cancelled += 1;
                    } else {
                        stats.settled_failed += 1;
                    }
                    settled.insert(call);
                }
            }
            // Billing facts (`wisp usage` reads these). The strip's
            // state line says what the session has spent, and the
            // replay that rebuilds the transcript already walks these
            // records — so the spend comes back with the transcript
            // instead of costing a second replay.
            corelib::EventKind::Usage => {
                let payload = String::from_utf8_lossy(&event.payload);
                if let Some(billed) = looplib::CallUsage::parse(&payload) {
                    stats.usage.add(&billed);
                }
            }
        }
        true
    })
    .map_err(|error| error.to_string())?;
    for (call, label) in admitted {
        if !settled.contains(&call) {
            view.set_tool(&label, ToolStatus::Failed);
            stats.admitted_failed += 1;
        }
    }
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> std::path::PathBuf {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let serial = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "wisp-projection-{name}-{}-{serial}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch");
        dir
    }

    #[test]
    fn journal_projection_rebuilds_calls_approvals_and_pending_admission_stats() {
        let dir = scratch("parity");
        let session = replay_parity_fixture(&dir);
        let mut view = ChatView::new();
        let stats = rebuild_view_from_journal(&mut view, &dir, &session).expect("rebuilds");

        assert_eq!(stats.users, 0);
        assert_eq!(stats.turns, 0, "a call frame is not an assistant turn");
        assert_eq!(stats.summaries, 0);
        assert_eq!(stats.settled_done, 1);
        assert_eq!(stats.settled_failed, 0);
        assert_eq!(stats.settled_cancelled, 0);
        assert_eq!(stats.admitted_failed, 1);
        assert_eq!(stats.max_call_seq, 2);
        assert!(stats.call_ids.contains("call-1"));
        assert!(stats.call_ids.contains("call-2"));
        assert!(!stats.incomplete);
        assert!(stats.steered_tokens.is_empty());
        assert!(stats.command_tokens.is_empty());

        let calls = view.calls();
        assert_eq!(calls.len(), 2);
        assert!(calls
            .iter()
            .any(|call| call.name == "fs/read" && call.status == ToolStatus::Done));
        assert!(calls
            .iter()
            .any(|call| call.name == "bash/run" && call.status == ToolStatus::Pending));
        assert!(view
            .tools()
            .iter()
            .any(|tool| tool.name == "bash/run" && tool.status == ToolStatus::Failed));
        assert_eq!(view.approvals().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unreported_usage_counts_as_incomplete_not_billed() {
        let mut usage = SessionUsage::default();
        let unreported = CallUsage {
            model: "m".to_string(),
            via: None,
            prompt_tokens: 99,
            completion_tokens: 99,
            total_tokens: 198,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            cost_usd_micro: Some(99),
            latency_ms: 99,
            attempts: 1,
            pricing_version: 1,
            reported: false,
        };
        usage.add(&unreported);
        assert_eq!(usage.turns, 0, "unreported usage is not a billed round");
        assert_eq!(usage.incomplete, 1);
        assert_eq!(usage.prompt, 0);
        assert_eq!(usage.completion, 0);
        assert_eq!(usage.cost_micro, 0);

        let reported = CallUsage {
            model: "m".to_string(),
            via: None,
            prompt_tokens: 10,
            completion_tokens: 5,
            total_tokens: 15,
            cache_read_tokens: 2,
            cache_write_tokens: 1,
            cost_usd_micro: Some(7),
            latency_ms: 9,
            attempts: 1,
            pricing_version: 1,
            reported: true,
        };
        usage.add(&reported);
        assert_eq!(usage.turns, 1);
        assert_eq!(usage.incomplete, 1);
        assert_eq!(usage.prompt, 10);
        assert_eq!(usage.completion, 5);
        assert_eq!(usage.cost_micro, 7);
        assert_eq!(usage.latency_ms, 9);
        assert_eq!(usage.context_used, 13);
        assert_eq!(usage.unpriced, 0);
    }

    #[test]
    fn strip_provider_envelope_keeps_only_leading_echo_envelopes() {
        let tail = " (run `wisp login` for live chat)";
        let old = format!(
            "echo: <project-docs>\n<doc name=\"AGENTS.md\">rules</doc>\n</project-docs>\n\nhello{tail}"
        );
        assert_eq!(strip_provider_envelope(&old), format!("echo: hello{tail}"));
        let spoken = format!("echo: hello <project-docs>rules</project-docs>{tail}");
        assert_eq!(strip_provider_envelope(&spoken), spoken);
        let clean = "plain answer";
        assert_eq!(strip_provider_envelope(clean), clean);
    }
}
