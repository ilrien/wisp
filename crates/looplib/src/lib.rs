//! Minimal core agent loop (EVE-19): scripted provider streams, tool
//! dispatch through the approval (EVE-18) and admission (EVE-12)
//! contracts, bounded per-turn output, and durable per-turn settlement
//! on the segment journal (EVE-08/10).
//!
//! The loop invents no new durability, authorization, or concurrency
//! primitive. Authorization is not containment: tool effects run in the
//! injected [`ToolExecutor`], and an approval grant never implies a
//! sandbox.

pub mod channel;

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use corelib::context::ContextEvent;
use corelib::journal::ReplayItem;
use corelib::quota::QuotaConfig;
use corelib::segments::{AdmissionConfig, CallOutcome, LockedSegmentWriter, SegmentConfig};
use corelib::writer::{WriteMode, WriterError};
use corelib::{
    encode_envelope, BranchId, CallId, EventEnvelope, EventKind, PluginId, SchemaVersion, Sequence,
    SessionId,
};
use pluginapi::approval::{
    ApprovalGate, ApprovalPolicy, ApprovalRecord, ApprovalShape, Approver, AutoClassifier,
    PolicyRule, ToolCatalog,
};

/// Journal/wire schema tag for turn-boundary markers.
pub const TURN_MARKER_SCHEMA: &str = "eve/loop-turn-v0";
/// Snapshot of the exact agent tool allowlist referenced by a turn marker.
pub const AGENT_TOOL_SCOPE_SCHEMA: &str = "eve/agent-tool-scope-v0";
/// Journal/wire schema tag for compaction summaries (EVE-36). A
/// summary is an appended `Custom` entry like any other: it narrows
/// future model-context views, never history.
pub const COMPACTION_SCHEMA: &str = "eve/loop-compact-v0";
/// Journal/wire schema tag for an in-place context clear (`/clear`).
///
/// The record carries no payload: it marks the sequence after which
/// the conversation builder sends no earlier turns or summaries, so
/// the next model request starts empty. The journal keeps every frame
/// — the clear narrows what the model reads, never history.
pub const CLEAR_SCHEMA: &str = "eve/session-clear-v0";
/// Journal/wire schema tag for host-side user-prompt notes (EVE-67).
/// The payload is the raw submitted line; replay projects it back as
/// the user transcript line so a resumed view converges with what
/// the killed session showed.
pub const USER_NOTE_SCHEMA: &str = "eve/chat-user-v0";
/// Journal/wire schema tag for a message that arrived from outside
/// the session — a supervisor's steer, carried in the session's inbox
/// (`docs/design/steer-inbox-v0.md`). The payload is the delivery
/// token, a newline, and then the text: the token has no newline in
/// it, so the text is the rest of the frame. The token is the receipt
/// — a session that restarts reads it back and does not deliver the
/// same message twice.
pub const STEER_NOTE_SCHEMA: &str = "eve/chat-steer-v0";
/// Journal/wire schema tag for a command a supervisor ran in this
/// session.
///
/// The note is the **receipt** of the command: the command inbox says
/// what was *asked for*, and this says what was *run*. A session that
/// restarts reads the note and does not run the same command twice.
///
/// The payload is the schema, then the token, the outcome and the
/// command line — one per line, so the command's own spaces stay
/// inside it.
pub const CMD_NOTE_SCHEMA: &str = "eve/chat-cmd-v0";
/// Journal/wire schema tag for the summary of an abandoned branch.
///
/// A branch is a parent pointer on the turn markers
/// (`docs/design/session-branch-v0.md`): forking leaves the old path
/// in the journal and writes down what that path was doing, so the
/// branch the operator left is not a path that silently vanished.
///
/// The payload is a header line and then the summary: the header names
/// the turns the summary covers, so a reader knows *what* is being
/// described and not only that something was.
pub const ABANDONED_SCHEMA: &str = "eve/loop-abandoned-v0";
/// Host-verified inverse context for a successfully settled file edit.
pub const EDIT_RECEIPT_SCHEMA: &str = "eve/edit-receipt-v0";
/// Physical provider and model selected for a submitted prompt.
pub const TURN_PROVIDER_SCHEMA: &str = "eve/turn-provider-v0";
/// Journal/wire schema tag for a parked `tool/sleep` timer wait.
/// The payload is the tool's own JSON park record (call id, arguments,
/// deadline); it rides the existing `Custom` envelope and is committed
/// before the wait starts so a restart finds it.
pub const SLEEP_PARK_SCHEMA: &str = "eve/sleep-park-v0";
/// Journal/wire schema tag for a settled `tool/sleep` park. The payload
/// is the tool's own JSON settle record; the pair (park, settle) and the
/// journaled call frames dedupe a resumed park.
pub const SLEEP_SETTLE_SCHEMA: &str = "eve/sleep-settle-v0";
/// Journal/wire schema tag for a started `tool/code` script. The
/// payload is the tool's own JSON start record (outer call id, optional
/// label, step count); it rides the existing `Custom` envelope and is
/// committed before the first step dispatches.
pub const CODE_START_SCHEMA: &str = "eve/code-start-v0";
/// Journal/wire schema tag for a finished `tool/code` script. The
/// payload is the tool's own JSON terminal record (outer call id,
/// outcome word, executed step count).
pub const CODE_TERMINAL_SCHEMA: &str = "eve/code-terminal-v0";
/// Journal/wire schema tag for one declarative dynamic-capability
/// resolution decision (`docs/design/dynamic-capabilities-v0.md`). The
/// payload is the rule name and chosen targets, or the fail-closed
/// reason.
pub const DYNAMIC_RESOLUTION_SCHEMA: &str = "eve/dynamic-resolution-v0";
/// Journal/wire schema tag for one durable session-state slot mutation
/// (`docs/design/session-state-v0.md`). The payload is the slot name,
/// the revision the mutation produced, and the complete value. The
/// journal is the source of truth: a reopened session reconstructs
/// every declared slot from these facts.
pub const STATE_SET_SCHEMA: &str = "eve/state-set-v0";
/// Largest state-set payload the loop will write or parse.
pub const MAX_STATE_SET_BYTES: usize = 32768;

/// Journal/wire schema tag for a **run fact**: one settled call, or
/// one approval the gate decided.
///
/// The journal already carries the transcript, the call frames, the
/// call outputs and the billed usage, but it carried neither the
/// *duration* of a call nor the *verdict* of an approval. Those two
/// facts are what a run report reads (`docs/design/run-report-v0.md`),
/// and a fact that is not durable is a fact only while the process
/// lives: a finished run has to stay reportable after the session
/// that ran it is gone.
///
/// So the facts are journaled, one `Custom` frame each, under this
/// schema. A run-fact frame adds to the record; it never replaces one:
/// the call frames still say what ran and how it ended, and the
/// run-fact frame says how long it took and what was asked about.
pub const RUN_FACT_SCHEMA: &str = "eve/run-fact-v0";
/// Version of the run-fact payload. Bumped when the fields change;
/// a reader that does not recognise the version skips the frame.
pub const RUN_FACT_SCHEMA_VERSION: u32 = 1;
/// Largest run-fact payload the loop will write or parse.
pub const MAX_RUN_FACT_BYTES: usize = 4096;
/// The settle reason a cancelled call journals.
///
/// A terminal frame carries an outcome *and* a reason: the reconciler
/// settles crash-orphaned calls as unknown too, with its own reason,
/// so the reason is what tells a run the operator stopped apart from
/// a run whose previous process died. Readers that need the
/// distinction match on this, never on a retyped literal.
pub const CANCEL_SETTLE_REASON: &str = "cancelled";
/// Largest turn-marker payload the loop will write or parse.
pub const MAX_TURN_MARKER_BYTES: usize = 128;
/// Provenance stamped on turn markers. The journal requires plugin
/// provenance on custom entries; this names the core loop as the
/// producer for forensics. It claims no sandbox and grants nothing.
pub const LOOP_PLUGIN: &str = "loop";
/// Journal schema tag for host-owned session phase facts. They use the
/// existing `Custom` envelope, leaving the frozen event-kind contract
/// unchanged while giving observers a versioned status vocabulary.
pub const SESSION_PHASE_SCHEMA: &str = "eve/session-phase-v0";
/// Version of the session-phase payload shape.
pub const SESSION_PHASE_VERSION: u32 = 1;

/// Schema tag for journaled sandbox lifecycle facts
/// (`created` / `exec` / `settled` / `stopped`, one JSON object per
/// frame). The opt-in Docker sandbox provider writes them so every
/// container lifecycle step is auditable; they ride the existing
/// `Custom` envelope, leaving the frozen event-kind contract
/// unchanged. See `docs/design/docker-sandbox-v0.md`.
pub const SANDBOX_LIFECYCLE_SCHEMA: &str = "eve/sandbox-lifecycle-v0";
/// Largest sandbox lifecycle payload the loop will write.
pub const MAX_SANDBOX_LIFECYCLE_BYTES: usize = 4096;

/// Schema tag of a journaled provider failure. Like the session-phase
/// fact it rides the existing `Custom` envelope, so the frozen
/// event-kind contract is unchanged. The transcript draws one human
/// line; the raw provider payload is kept here and behind the results
/// chord, never as a chat line.
pub const PROVIDER_FAILURE_SCHEMA: &str = "eve/provider-failure-v0";
/// Version of the provider-failure payload shape.
pub const PROVIDER_FAILURE_VERSION: u32 = 1;

/// Schema tag of a journaled image attachment. Like the
/// provider-failure fact it rides the existing `Custom` envelope,
/// so the frozen event-kind contract is unchanged. The fact
/// references the stored asset by session-relative path — the 1 MiB
/// envelope cap cannot hold image bytes, and the assets directory
/// lives and dies with the session root, so one copy is enough.
pub const IMAGE_ATTACHED_SCHEMA: &str = "eve/image-attached-v0";
/// Version of the image-attached payload shape.
pub const IMAGE_ATTACHED_VERSION: u32 = 1;

/// Durable boundary for an estimated-spend provider attempt.
pub const SPEND_ATTEMPT_SCHEMA: &str = "eve/spend-attempt-v0";
/// Durable boundary for a strict, preflight spend reservation.
pub const SPEND_RESERVATION_SCHEMA: &str = "eve/spend-reservation-v0";
/// Durable boundary for a strict paid reservation: the recorded tariff
/// snapshot and bounded request ceiling committed before dispatch, and
/// the snapshot-priced settlement committed after usage.
pub const PAID_RESERVATION_SCHEMA: &str = "eve/paid-reservation-v0";
/// Version of the paid-reservation payload shape.
pub const PAID_RESERVATION_VERSION: u32 = 1;
/// Largest paid-reservation payload the loop will write or parse.
pub const MAX_PAID_RESERVATION_BYTES: usize = 4096;

/// A request is outstanding until its usage has been committed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpendAttempt {
    Started,
    Settled,
}

impl SpendAttempt {
    fn body(self) -> &'static [u8] {
        match self {
            Self::Started => b"started",
            Self::Settled => b"settled",
        }
    }

    /// Recognizes the journal payload after the schema line.
    pub fn parse_body(body: &str) -> Option<Self> {
        match body.as_bytes() {
            b"started" => Some(Self::Started),
            b"settled" => Some(Self::Settled),
            _ => None,
        }
    }
}

/// Legacy strict spend record. Existing journals can contain a proposed
/// bound in micro-USD and a later settlement record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpendReservation {
    Reserved(u64),
    Settled,
}

impl SpendReservation {
    fn body(self) -> String {
        match self {
            Self::Reserved(micro) => format!("reserved:{micro}"),
            Self::Settled => "settled".to_string(),
        }
    }

    /// Recognizes the journal payload after the schema line.
    pub fn parse_body(body: &str) -> Option<Self> {
        if body == "settled" {
            return Some(Self::Settled);
        }
        body.strip_prefix("reserved:")
            .and_then(|amount| amount.parse::<u64>().ok())
            .map(Self::Reserved)
    }
}

/// Tariff snapshot recorded at strict paid admission and reused at
/// settlement, so a pricing overlay change between admission and
/// settlement cannot reprice a reserved request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaidTariffSnapshot {
    /// `builtin` for the compiled-in table or `registry` for a fresh overlay.
    pub source: String,
    /// Pricing table version behind the snapshot (1 static, 0 overlay).
    pub pricing_version: u32,
    /// Overlay fetch time in unix seconds; 0 for the built-in table.
    pub fetched_at: u64,
    /// Fresh prompt tokens, micro-USD per million.
    pub prompt_per_million_micro: u64,
    /// Completion tokens, micro-USD per million.
    pub completion_per_million_micro: u64,
    /// Cache-read prompt tokens, micro-USD per million.
    pub cache_read_per_million_micro: u64,
    /// Cache-write prompt tokens, micro-USD per million.
    pub cache_write_per_million_micro: u64,
    /// Upper bound on total input tokens for the admitted request.
    pub input_token_ceiling: u64,
    /// Upper bound on completion tokens for the admitted request.
    pub output_token_ceiling: u64,
}

/// One strict paid-reservation journal transition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaidReservationRecord {
    /// Committed before dispatch with the complete tariff snapshot and
    /// bounded request shape.
    Reserved {
        attempt: u64,
        provider: String,
        model: String,
        shape: String,
        tariff: PaidTariffSnapshot,
        reserved_micro: u64,
        wire_bytes: u64,
        messages: u64,
        tools: u64,
        thinking: String,
    },
    /// Committed after usage is durable, priced from the same snapshot.
    Settled {
        attempt: u64,
        provider: String,
        model: String,
        prompt_tokens: u64,
        completion_tokens: u64,
        cache_read_tokens: u64,
        cache_write_tokens: u64,
        cost_micro: u64,
        reserved_micro: u64,
        within: bool,
    },
}

impl PaidReservationRecord {
    /// Encodes one JSON object line carried after the schema tag.
    pub fn encode(&self) -> String {
        match self {
            Self::Reserved {
                attempt,
                provider,
                model,
                shape,
                tariff,
                reserved_micro,
                wire_bytes,
                messages,
                tools,
                thinking,
            } => format!(
                "{{\"v\":{v},\"kind\":\"reserved\",\"attempt\":{attempt},\"provider\":\"{provider}\",\"model\":\"{model}\",\"shape\":\"{shape}\",\"tariff\":\"{tariff_source}\",\"pricing_v\":{pricing_v},\"fetched_at\":{fetched_at},\"prompt_rate\":{prompt_rate},\"completion_rate\":{completion_rate},\"cache_read_rate\":{cache_read_rate},\"cache_write_rate\":{cache_write_rate},\"input_ceiling\":{input_ceiling},\"output_ceiling\":{output_ceiling},\"reserved_micro\":{reserved_micro},\"wire_bytes\":{wire_bytes},\"messages\":{messages},\"tools\":{tools},\"thinking\":\"{thinking}\"}}",
                v = PAID_RESERVATION_VERSION,
                provider = esc(provider),
                model = esc(model),
                shape = esc(shape),
                tariff_source = esc(&tariff.source),
                pricing_v = tariff.pricing_version,
                fetched_at = tariff.fetched_at,
                prompt_rate = tariff.prompt_per_million_micro,
                completion_rate = tariff.completion_per_million_micro,
                cache_read_rate = tariff.cache_read_per_million_micro,
                cache_write_rate = tariff.cache_write_per_million_micro,
                input_ceiling = tariff.input_token_ceiling,
                output_ceiling = tariff.output_token_ceiling,
                thinking = esc(thinking),
            ),
            Self::Settled {
                attempt,
                provider,
                model,
                prompt_tokens,
                completion_tokens,
                cache_read_tokens,
                cache_write_tokens,
                cost_micro,
                reserved_micro,
                within,
            } => format!(
                "{{\"v\":{v},\"kind\":\"settled\",\"attempt\":{attempt},\"provider\":\"{provider}\",\"model\":\"{model}\",\"prompt\":{prompt_tokens},\"completion\":{completion_tokens},\"cache_read\":{cache_read_tokens},\"cache_write\":{cache_write_tokens},\"cost_micro\":{cost_micro},\"reserved_micro\":{reserved_micro},\"within\":{within}}}",
                v = PAID_RESERVATION_VERSION,
                provider = esc(provider),
                model = esc(model),
            ),
        }
    }

    /// Parses exactly what [`Self::encode`] emits; any other shape is
    /// `None` so callers fail closed instead of guessing.
    pub fn parse(body: &str) -> Option<Self> {
        let body = body.trim();
        if body.len() > MAX_PAID_RESERVATION_BYTES || !is_object_frame(body) {
            return None;
        }
        if field_number(body, "\"v\":")? != u64::from(PAID_RESERVATION_VERSION) {
            return None;
        }
        match field_string(body, "\"kind\":\"")?.as_str() {
            "reserved" => Some(Self::Reserved {
                attempt: field_number(body, "\"attempt\":")?,
                provider: field_string(body, "\"provider\":\"")?,
                model: field_string(body, "\"model\":\"")?,
                shape: field_string(body, "\"shape\":\"")?,
                tariff: PaidTariffSnapshot {
                    source: field_string(body, "\"tariff\":\"")?,
                    pricing_version: u32::try_from(field_number(body, "\"pricing_v\":")?).ok()?,
                    fetched_at: field_number(body, "\"fetched_at\":")?,
                    prompt_per_million_micro: field_number(body, "\"prompt_rate\":")?,
                    completion_per_million_micro: field_number(body, "\"completion_rate\":")?,
                    cache_read_per_million_micro: field_number(body, "\"cache_read_rate\":")?,
                    cache_write_per_million_micro: field_number(body, "\"cache_write_rate\":")?,
                    input_token_ceiling: field_number(body, "\"input_ceiling\":")?,
                    output_token_ceiling: field_number(body, "\"output_ceiling\":")?,
                },
                reserved_micro: field_number(body, "\"reserved_micro\":")?,
                wire_bytes: field_number(body, "\"wire_bytes\":")?,
                messages: field_number(body, "\"messages\":")?,
                tools: field_number(body, "\"tools\":")?,
                thinking: field_string(body, "\"thinking\":\"")?,
            }),
            "settled" => Some(Self::Settled {
                attempt: field_number(body, "\"attempt\":")?,
                provider: field_string(body, "\"provider\":\"")?,
                model: field_string(body, "\"model\":\"")?,
                prompt_tokens: field_number(body, "\"prompt\":")?,
                completion_tokens: field_number(body, "\"completion\":")?,
                cache_read_tokens: field_number(body, "\"cache_read\":")?,
                cache_write_tokens: field_number(body, "\"cache_write\":")?,
                cost_micro: field_number(body, "\"cost_micro\":")?,
                reserved_micro: field_number(body, "\"reserved_micro\":")?,
                within: field_bool(body, "\"within\":")?,
            }),
            _ => None,
        }
    }
}

#[cfg(test)]
mod spend_reservation_tests {
    use super::{PaidReservationRecord, PaidTariffSnapshot, SpendReservation};

    #[test]
    fn reservation_payload_round_trips_and_rejects_malformed_values() {
        assert_eq!(
            SpendReservation::parse_body("reserved:42"),
            Some(SpendReservation::Reserved(42))
        );
        assert_eq!(
            SpendReservation::parse_body("settled"),
            Some(SpendReservation::Settled)
        );
        assert_eq!(SpendReservation::parse_body("reserved:-1"), None);
        assert_eq!(SpendReservation::parse_body("reserved:42x"), None);
    }

    #[test]
    fn paid_reservation_records_round_trip_and_reject_tampering() {
        let reserved = PaidReservationRecord::Reserved {
            attempt: 7,
            provider: "anthropic".to_string(),
            model: "claude-sonnet-4".to_string(),
            shape: "anthropic".to_string(),
            tariff: PaidTariffSnapshot {
                source: "builtin".to_string(),
                pricing_version: 1,
                fetched_at: 0,
                prompt_per_million_micro: 3_000_000,
                completion_per_million_micro: 15_000_000,
                cache_read_per_million_micro: 3_000_000,
                cache_write_per_million_micro: 6_000_000,
                input_token_ceiling: 1234,
                output_token_ceiling: 4096,
            },
            reserved_micro: 57_813,
            wire_bytes: 900,
            messages: 5,
            tools: 12,
            thinking: "high".to_string(),
        };
        assert_eq!(
            PaidReservationRecord::parse(&reserved.encode()),
            Some(reserved)
        );
        let settled = PaidReservationRecord::Settled {
            attempt: 7,
            provider: "anthropic".to_string(),
            model: "claude-sonnet-4".to_string(),
            prompt_tokens: 100,
            completion_tokens: 20,
            cache_read_tokens: 10,
            cache_write_tokens: 5,
            cost_micro: 450,
            reserved_micro: 57_813,
            within: true,
        };
        assert_eq!(
            PaidReservationRecord::parse(&settled.encode()),
            Some(settled)
        );
        assert_eq!(
            PaidReservationRecord::parse(
                "{\"v\":1,\"kind\":\"settled\",\"attempt\":1,\"provider\":\"p\",\"model\":\"m\",\"prompt\":1,\"completion\":1,\"cache_read\":0,\"cache_write\":0,\"cost_micro\":1,\"reserved_micro\":2}"
            ),
            None,
            "a settled record without within is refused"
        );
        assert_eq!(PaidReservationRecord::parse("{"), None);
        assert_eq!(
            PaidReservationRecord::parse(
                "{\"v\":2,\"kind\":\"settled\",\"attempt\":1,\"provider\":\"p\",\"model\":\"m\",\"prompt\":1,\"completion\":1,\"cache_read\":0,\"cache_write\":0,\"cost_micro\":1,\"reserved_micro\":2,\"within\":true}"
            ),
            None
        );
    }
}

/// The durable state of the latest submitted run. Each transition is
/// an ordered journal fact, not a projection reconstructed from prose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionPhase {
    Running,
    WaitingForHuman,
    Done,
    Failed,
}

impl SessionPhase {
    /// Stable phase tag written into the versioned payload.
    pub const fn tag(self) -> &'static str {
        match self {
            Self::Running => "RUNNING",
            Self::WaitingForHuman => "WAITING_FOR_HUMAN",
            Self::Done => "DONE",
            Self::Failed => "FAILED",
        }
    }

    /// Encodes the versioned JSON body stored after the schema tag.
    pub fn encode_payload(self) -> Vec<u8> {
        format!(
            r#"{{"v":{SESSION_PHASE_VERSION},"phase":"{}"}}"#,
            self.tag()
        )
        .into_bytes()
    }

    /// Parses only the exact supported payload shape. Unknown versions
    /// and phases remain opaque custom facts to older readers.
    pub fn parse_payload(payload: &[u8]) -> Option<Self> {
        let body = payload
            .strip_prefix(SESSION_PHASE_SCHEMA.as_bytes())?
            .strip_prefix(b"\n")?;
        Some(match body {
            b"{\"v\":1,\"phase\":\"RUNNING\"}" => Self::Running,
            b"{\"v\":1,\"phase\":\"WAITING_FOR_HUMAN\"}" => Self::WaitingForHuman,
            b"{\"v\":1,\"phase\":\"DONE\"}" => Self::Done,
            b"{\"v\":1,\"phase\":\"FAILED\"}" => Self::Failed,
            _ => return None,
        })
    }
}

/// Something said in the conversation, and who said it.
///
/// The loop owns the note schemas and writes the model's own answers,
/// so the loop owns the rule for what counts as *said*. A host that
/// projects the journal into a conversation asks the loop rather than
/// keeping a second copy of the rule — two copies of "what the model
/// reads" is two truths about the model's context.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Spoken<'a> {
    /// The operator's own line, without the schema prefix.
    Operator(&'a [u8]),
    /// A supervisor's steered line: the operator's words as far as the
    /// conversation is concerned. The receipt token is not part of it.
    Supervisor(&'a [u8]),
    /// The model's own answer.
    Model(&'a [u8]),
}

/// Classifies a journal event as something said in the conversation.
///
/// Only what somebody said is said: the operator's line, a
/// supervisor's steered line, and the model's own answer. A call's
/// output belongs to the call's row, not to the conversation, and the
/// loop's own bookkeeping is not said by anybody.
///
/// The bytes are the raw payload without the framing the schema adds:
/// a host that wants text makes it lossy, the same way it would for
/// any other journal payload.
pub fn spoken(event: &EventEnvelope) -> Option<Spoken<'_>> {
    match event.kind {
        EventKind::Message => {
            // A message frame with a call id is that call's output; one
            // without is the model's own text.
            if event.call.is_some() {
                return None;
            }
            Some(Spoken::Model(&event.payload))
        }
        EventKind::Custom => {
            let payload = event.payload.as_slice();
            if let Some(body) = payload.strip_prefix(USER_NOTE_SCHEMA.as_bytes()) {
                Some(Spoken::Operator(body.strip_prefix(b"\n").unwrap_or(body)))
            } else if let Some(body) = payload.strip_prefix(STEER_NOTE_SCHEMA.as_bytes()) {
                let body = body.strip_prefix(b"\n").unwrap_or(body);
                // The first line is the receipt token; the rest is the
                // message.
                let message = match body.iter().position(|byte| *byte == b'\n') {
                    Some(at) => &body[at + 1..],
                    None => &body[body.len()..],
                };
                Some(Spoken::Supervisor(message))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Classifies a journal event as an in-place context clear marker.
///
/// The record is a `Custom` frame whose payload is exactly the schema
/// tag and its newline: no fields, nothing to misread. A reader that
/// finds one drops every turn and summary at or before its sequence
/// from the conversation it builds.
pub fn context_clear(event: &EventEnvelope) -> bool {
    event.kind == EventKind::Custom
        && event
            .payload
            .as_slice()
            .strip_prefix(CLEAR_SCHEMA.as_bytes())
            .and_then(|rest| rest.strip_prefix(b"\n"))
            .is_some()
}

/// One scripted model-stream event. The loop executes the stream
/// exactly once, in order; v0 is open-loop (tool results are settled
/// durably but not fed back into the stream).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderEvent {
    TextChunk(Vec<u8>),
    ToolCall {
        id: String,
        name: String,
        args: Vec<u8>,
    },
    TurnEnd,
    /// The provider's stream failed with this detail (already
    /// token-cleaned by the provider): the loop journals the turn
    /// `Failed` and ends the run, instead of journaling it
    /// `Completed` and keeping ending empty turns until
    /// `max_turns`.
    TurnFailed(String),
    RunEnd,
    /// One provider call's billed usage. Journaled as an
    /// `EventKind::Usage` frame; marks the turn dirty so a
    /// usage-only turn still closes. Decorators pass it through
    /// untouched — it carries facts, not stream control.
    Usage(CallUsage),
}

/// Ledger schema version for [`CallUsage`] payloads.
pub const USAGE_SCHEMA_VERSION: u32 = 4;

/// One provider call's billed usage (EVE-55 ledger). Tokens are
/// exact provider-reported facts; `cost_usd_micro` is a labeled
/// estimate (`None` when the model has no price row); `latency_ms`
/// is wall time for the turn including retry backoff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallUsage {
    /// Model id as sent to the provider. For a routed (virtual)
    /// turn this is the physical id — pricing and every existing
    /// consumer key on it untouched — and `via` names the
    /// selection that routed here.
    pub model: String,
    /// Virtual selection that routed this call, when routed.
    /// `None` for direct turns. v1 lines predate the field and
    /// parse as `None`.
    pub via: Option<String>,
    /// Fresh prompt tokens consumed, excluding cache below.
    pub prompt_tokens: u64,
    /// Completion tokens generated.
    pub completion_tokens: u64,
    /// Provider-reported total (not recomputed).
    pub total_tokens: u64,
    /// Prompt tokens served from the provider's cache. v1/v2
    /// lines predate the field and parse as zero.
    pub cache_read_tokens: u64,
    /// Prompt tokens written to the provider's cache. v1/v2
    /// lines predate the field and parse as zero.
    pub cache_write_tokens: u64,
    /// Estimated cost in micro-USD, or `None` when unpriced.
    pub cost_usd_micro: Option<u64>,
    /// Turn wall time in ms.
    pub latency_ms: u64,
    /// Attempts used (1 when the first try succeeded).
    pub attempts: u32,
    /// Pricing table version behind `cost_usd_micro`.
    pub pricing_version: u32,
    /// Whether the provider actually reported usage for this call.
    /// `false` marks an incomplete record: the token counters and
    /// cost are unknown placeholders, never zero-billed facts.
    /// v1-v3 lines predate the field and parse as `true`.
    pub reported: bool,
}

impl CallUsage {
    /// Fresh and cached input tokens presented to the model for this call.
    pub fn context_tokens(&self) -> u64 {
        self.prompt_tokens
            .saturating_add(self.cache_read_tokens)
            .saturating_add(self.cache_write_tokens)
    }

    /// Encodes one JSON object line. The model string is escaped;
    /// every other field is numeric or null, so the payload is
    /// one line with no framing ambiguity.
    pub fn encode(&self) -> String {
        let cost = match self.cost_usd_micro {
            Some(micro) => micro.to_string(),
            None => "null".to_string(),
        };
        let via = match &self.via {
            Some(name) => format!("\"{}\"", esc(name)),
            None => "null".to_string(),
        };
        format!(
            "{{\"v\":{v},\"model\":\"{model}\",\"via\":{via},\"prompt\":{prompt},\"completion\":{completion},\"total\":{total},\"cache_read\":{cache_read},\"cache_write\":{cache_write},\"cost_usd_micro\":{cost},\"latency_ms\":{latency},\"attempts\":{attempts},\"pricing_v\":{pricing},\"reported\":{reported}}}",
            v = USAGE_SCHEMA_VERSION,
            model = esc(&self.model),
            prompt = self.prompt_tokens,
            completion = self.completion_tokens,
            total = self.total_tokens,
            cache_read = self.cache_read_tokens,
            cache_write = self.cache_write_tokens,
            latency = self.latency_ms,
            attempts = self.attempts,
            pricing = self.pricing_version,
            reported = self.reported,
        )
    }

    /// Parses exactly what [`CallUsage::encode`] emits: version
    /// pinned, required fields present, unknown fields ignored.
    /// Anything else is `None` — a corrupt usage line must never
    /// poison the summary, it is skipped and counted. v1 lines
    /// (before `via`) still parse, with `via: None`, v1/v2 lines
    /// (before the cache split) parse with zero cache, and pre-v4
    /// lines (before the reported flag) parse as reported, so old
    /// journals keep their usage.
    pub fn parse(payload: &str) -> Option<CallUsage> {
        let body = payload.trim();
        if !is_object_frame(body) {
            return None;
        }
        let version = field_number(body, "\"v\":")?;
        if !matches!(version, 1..=3) && version != u64::from(USAGE_SCHEMA_VERSION) {
            return None;
        }
        let reported = if version < 4 {
            true
        } else {
            field_bool(body, "\"reported\":")?
        };
        let via = if version == 1 {
            None
        } else {
            field_string_or_null(body, "\"via\":")?
        };
        let (cache_read_tokens, cache_write_tokens) = if matches!(version, 1..=2) {
            (0, 0)
        } else {
            (
                field_number(body, "\"cache_read\":")?,
                field_number(body, "\"cache_write\":")?,
            )
        };
        Some(CallUsage {
            model: field_string(body, "\"model\":\"")?,
            via,
            prompt_tokens: field_number(body, "\"prompt\":")?,
            completion_tokens: field_number(body, "\"completion\":")?,
            total_tokens: field_number(body, "\"total\":")?,
            cache_read_tokens,
            cache_write_tokens,
            cost_usd_micro: field_number_or_null(body, "\"cost_usd_micro\":")?,
            latency_ms: field_number(body, "\"latency_ms\":")?,
            attempts: u32::try_from(field_number(body, "\"attempts\":")?).ok()?,
            pricing_version: u32::try_from(field_number(body, "\"pricing_v\":")?).ok()?,
            reported,
        })
    }
}

/// One durable fact about a settled run.
///
/// Two kinds, because a run report reads two kinds of fact: what a
/// call did (tool, what it acted on, how it ended, how long it took)
/// and what the gate decided (tool, scope, verdict, why). Both are
/// facts at settle time — a duration is measured around the work, and
/// a verdict is the gate's answer — so both are journaled when they
/// happen and never re-derived from a clock afterwards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunFact {
    /// A call that settled.
    Call {
        /// The call's durable id, the same id the call frames carry.
        call: String,
        /// The tool's name.
        tool: String,
        /// What the call acted on: the path, the command, the subject.
        subject: String,
        /// The call's arguments as the transcript row shows them.
        arguments: String,
        /// How the call ended: `done` or `failed`.
        status: String,
        /// How long the call took, in milliseconds.
        took_ms: u64,
        /// Why it failed, when it failed.
        reason: String,
    },
    /// An approval the gate decided.
    Approval {
        /// The tool the approval was about.
        tool: String,
        /// The scope the approval covered.
        scope: String,
        /// The verdict, in the gate's own words (`AllowedByAsk`).
        decision: String,
        /// The detail the gate recorded with the verdict.
        detail: String,
    },
}

impl RunFact {
    /// Encodes one run fact as a single JSON object line.
    ///
    /// The shape follows [`CallUsage::encode`]: one line, every
    /// free-text field escaped, no framing ambiguity. A payload that
    /// would exceed [`MAX_RUN_FACT_BYTES`] is refused rather than
    /// written — a fact too large to journal is a fact the report
    /// cannot carry, and silently truncating it would be a lie about
    /// the run.
    pub fn encode(&self) -> Result<String, String> {
        let line = match self {
            Self::Call {
                call,
                tool,
                subject,
                arguments,
                status,
                took_ms,
                reason,
            } => format!(
                "{{\"v\":{v},\"kind\":\"call\",\"call\":\"{call}\",\"tool\":\"{tool}\",\"subject\":\"{subject}\",\"arguments\":\"{arguments}\",\"status\":\"{status}\",\"took_ms\":{took_ms},\"reason\":\"{reason}\"}}",
                v = RUN_FACT_SCHEMA_VERSION,
                call = esc(call),
                tool = esc(tool),
                subject = esc(subject),
                arguments = esc(arguments),
                status = esc(status),
                took_ms = took_ms,
                reason = esc(reason),
            ),
            Self::Approval {
                tool,
                scope,
                decision,
                detail,
            } => format!(
                "{{\"v\":{v},\"kind\":\"approval\",\"tool\":\"{tool}\",\"scope\":\"{scope}\",\"decision\":\"{decision}\",\"detail\":\"{detail}\"}}",
                v = RUN_FACT_SCHEMA_VERSION,
                tool = esc(tool),
                scope = esc(scope),
                decision = esc(decision),
                detail = esc(detail),
            ),
        };
        if line.len() > MAX_RUN_FACT_BYTES {
            return Err(format!(
                "the run fact is {} bytes, over the {MAX_RUN_FACT_BYTES}-byte cap",
                line.len()
            ));
        }
        Ok(line)
    }

    /// Parses exactly what [`RunFact::encode`] emits.
    ///
    /// A frame this reader does not recognise is `None`, never a
    /// guess: a corrupt or newer run-fact frame is skipped by the
    /// replay, and skipping it leaves the report without one row
    /// rather than with a wrong one.
    pub fn parse(payload: &str) -> Option<RunFact> {
        let body = payload.trim();
        if !is_object_frame(body) {
            return None;
        }
        if field_number(body, "\"v\":")? != u64::from(RUN_FACT_SCHEMA_VERSION) {
            return None;
        }
        match field_string(body, "\"kind\":\"")?.as_str() {
            "call" => Some(Self::Call {
                call: field_string(body, "\"call\":\"")?,
                tool: field_string(body, "\"tool\":\"")?,
                subject: field_string(body, "\"subject\":\"")?,
                arguments: field_string(body, "\"arguments\":\"")?,
                status: field_string(body, "\"status\":\"")?,
                took_ms: field_number(body, "\"took_ms\":")?,
                reason: field_string(body, "\"reason\":\"")?,
            }),
            "approval" => Some(Self::Approval {
                tool: field_string(body, "\"tool\":\"")?,
                scope: field_string(body, "\"scope\":\"")?,
                decision: field_string(body, "\"decision\":\"")?,
                detail: field_string(body, "\"detail\":\"")?,
            }),
            _ => None,
        }
    }
}

/// One provider failure, journaled whole.
///
/// `detail` is the human classification the transcript shows ("rate
/// limited (HTTP 429)"); `raw` is the payload the provider returned,
/// kept for the operator who expands the row and for the audit. The
/// split is the point: the chat line carries the actionable human
/// reading, and the raw body — which may be a wall of provider JSON —
/// stays in this fact and behind the expand chord, not in the
/// transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderFailure {
    /// The provider the operator has to fix (the routed landing, not
    /// a virtual selection marker).
    pub provider: String,
    /// The liveness class: `unreachable`, `failing`, or `cancelled`.
    pub class: String,
    /// The human classification drawn in the transcript line.
    pub detail: String,
    /// The raw provider payload, whole — the expand-chord and journal
    /// reading, never a chat line.
    pub raw: String,
}

impl ProviderFailure {
    /// Encodes the versioned JSON body stored after the schema tag,
    /// every free-text field escaped.
    pub fn encode(&self) -> String {
        format!(
            "{{\"v\":{v},\"provider\":\"{provider}\",\"class\":\"{class}\",\"detail\":\"{detail}\",\"raw\":\"{raw}\"}}",
            v = PROVIDER_FAILURE_VERSION,
            provider = esc(&self.provider),
            class = esc(&self.class),
            detail = esc(&self.detail),
            raw = esc(&self.raw),
        )
    }

    /// Parses exactly what [`ProviderFailure::encode`] emits. An
    /// unrecognised frame is `None`, never a guess.
    pub fn parse(payload: &str) -> Option<Self> {
        let body = payload.trim();
        if !is_object_frame(body) {
            return None;
        }
        if field_number(body, "\"v\":")? != u64::from(PROVIDER_FAILURE_VERSION) {
            return None;
        }
        Some(Self {
            provider: field_string(body, "\"provider\":\"")?,
            class: field_string(body, "\"class\":\"")?,
            detail: field_string(body, "\"detail\":\"")?,
            raw: field_string(body, "\"raw\":\"")?,
        })
    }
}

/// One attached image: the mention as typed, the stored asset it
/// resolved to (session-relative), and the readings the row draws.
/// Dimensions are `None` when the header parser knew no shape for
/// the bytes — the row draws without them rather than guessing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageAttached {
    /// The mention token as typed (`pic.png`, not the stored copy).
    pub path: String,
    /// The stored asset, relative to the session root
    /// (`assets/pic.png`).
    pub stored: String,
    /// The wire media type (`image/png`).
    pub media: String,
    /// The file's bytes on attach.
    pub bytes_len: usize,
    /// Pixel width, when the header named one.
    pub width: Option<u32>,
    /// Pixel height, when the header named one.
    pub height: Option<u32>,
}

impl ImageAttached {
    /// Encodes the versioned JSON body stored after the schema tag,
    /// every free-text field escaped.
    pub fn encode(&self) -> String {
        let number_or_null =
            |value: Option<u32>| value.map_or("null".to_string(), |number| number.to_string());
        format!(
            "{{\"v\":{v},\"path\":\"{path}\",\"stored\":\"{stored}\",\"media\":\"{media}\",\"bytes_len\":{bytes_len},\"width\":{width},\"height\":{height}}}",
            v = IMAGE_ATTACHED_VERSION,
            path = esc(&self.path),
            stored = esc(&self.stored),
            media = esc(&self.media),
            bytes_len = self.bytes_len,
            width = number_or_null(self.width),
            height = number_or_null(self.height),
        )
    }

    /// Parses exactly what [`ImageAttached::encode`] emits. An
    /// unrecognised frame is `None`, never a guess.
    pub fn parse(payload: &str) -> Option<Self> {
        let body = payload.trim();
        if !is_object_frame(body) {
            return None;
        }
        if field_number(body, "\"v\":")? != u64::from(IMAGE_ATTACHED_VERSION) {
            return None;
        }
        Some(Self {
            path: field_string(body, "\"path\":\"")?,
            stored: field_string(body, "\"stored\":\"")?,
            media: field_string(body, "\"media\":\"")?,
            bytes_len: field_number(body, "\"bytes_len\":")? as usize,
            width: field_number_or_null(body, "\"width\":")?.map(|number| number as u32),
            height: field_number_or_null(body, "\"height\":")?.map(|number| number as u32),
        })
    }
}

/// JSON string escaping for the one free-text field (`model`).
fn esc(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for char in raw.chars() {
        match char {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out
}

/// Largest escaped byte count one free-text run-fact field may carry.
///
/// The malformed-call-id path journals provider-supplied text, and a
/// provider can send megabytes of arguments: a fact that overflows
/// `MAX_RUN_FACT_BYTES` turns one bad call into a run abort, and the
/// branch's own promise — this call fails, not the turn — is lost.
const RUN_FACT_TEXT_BUDGET: usize = (MAX_RUN_FACT_BYTES - RUN_FACT_FIXED_BYTES) / 3;

/// Upper bound on the escaped bytes the fixed part of a call run fact
/// occupies: the JSON template, the schema version, the status, the
/// duration and the reason.
const RUN_FACT_FIXED_BYTES: usize = MAX_RUN_FACT_BYTES / 4;

/// Escaped width of one character, mirroring [`esc`] exactly.
///
/// `esc` writes every control character below 0x20 as the six-byte
/// `\u00xx` form, except the three it spells out (`\n`, `\r`, `\t`),
/// and copies every other character through as its UTF-8 bytes. A
/// hand-written width table claimed two bytes for a backspace and a
/// form feed, and then one byte for every multi-byte character, so a
/// fact bounded on that width overflowed the cap and aborted the
/// run; the table below mirrors `esc`, and a unit test holds the two
/// in step across the whole Unicode range.
fn escaped_width(ch: char) -> usize {
    match ch {
        '"' | '\\' => 2,
        '\n' | '\r' | '\t' => 2,
        c if (c as u32) < 0x20 => 6,
        _ => ch.len_utf8(),
    }
}

/// Cuts free text so its ESCAPED form fits `budget` bytes.
///
/// The budget is measured on the escaped form because the encoder
/// expands a control character into six bytes: a raw budget alone
/// would not bound the encoded line. The cut is marked, never
/// silent — a truncated record that claims to be whole is a lie
/// about the run.
fn bound_fact_text(text: &str, budget: usize) -> String {
    const MARKER: &str = "...[cut]";
    let marker_len = MARKER.len();
    if text.chars().map(escaped_width).sum::<usize>() <= budget {
        return text.to_string();
    }
    let mut cut = 0usize;
    let mut escaped = 0usize;
    for (index, ch) in text.char_indices() {
        let width = escaped_width(ch);
        if escaped + width + marker_len > budget {
            break;
        }
        escaped += width;
        cut = index + ch.len_utf8();
    }
    let mut out = String::with_capacity(cut + marker_len);
    out.push_str(&text[..cut]);
    out.push_str(MARKER);
    out
}

/// The run fact that records a malformed provider call id.
///
/// The three free-text fields are bounded so the fact always fits
/// `MAX_RUN_FACT_BYTES` whatever the provider sends — the escaped
/// width of every character, control bytes included, decides the cut.
/// The fallback is the belt to that braces: if the bound is ever
/// broken, the record loses its free text instead of the run losing
/// its turn, because this branch promises that a malformed id fails
/// THIS call and not the whole turn.
fn malformed_call_fact(call: &str, tool: &str, args: &[u8]) -> String {
    let fact = RunFact::Call {
        call: bound_fact_text(call, RUN_FACT_TEXT_BUDGET),
        tool: bound_fact_text(tool, RUN_FACT_TEXT_BUDGET),
        subject: String::new(),
        arguments: bound_fact_text(&String::from_utf8_lossy(args), RUN_FACT_TEXT_BUDGET),
        status: "failed".to_string(),
        took_ms: 0,
        reason: "malformed call id".to_string(),
    };
    fact.encode().unwrap_or_else(|_reason| {
        RunFact::Call {
            call: String::new(),
            tool: String::new(),
            subject: String::new(),
            arguments: String::new(),
            status: "failed".to_string(),
            took_ms: 0,
            reason: "malformed call id".to_string(),
        }
        .encode()
        .unwrap_or_default()
    })
}

/// Number following the first occurrence of `key`, or `None`.
/// Frame check for the hand-rolled field readers below: the payload
/// must be exactly one JSON object line. A torn tail (no closing
/// brace) or trailing bytes after the object are not "what the
/// encoder emits" and must fail the record rather than parse.
fn is_object_frame(body: &str) -> bool {
    body.starts_with('{') && body.ends_with('}')
}

fn field_number(body: &str, key: &str) -> Option<u64> {
    let rest = body.split_once(key)?.1;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return None;
    }
    // The number must end the field: `"prompt":10x` is not the
    // encoder's integer, and accepting its prefix would take a
    // torn or tampered value as billed truth.
    let after = &rest[digits.len()..];
    if !after.starts_with(',') && !after.starts_with('}') {
        return None;
    }
    digits.parse().ok()
}

/// Number or literal `null` following the first `key`.
fn field_number_or_null(body: &str, key: &str) -> Option<Option<u64>> {
    let rest = body.split_once(key)?.1;
    if let Some(after) = rest.strip_prefix("null") {
        return if after.starts_with(',') || after.starts_with('}') {
            Some(None)
        } else {
            None
        };
    }
    field_number(body, key).map(Some)
}

/// Boolean literal following the first `key`.
fn field_bool(body: &str, key: &str) -> Option<bool> {
    let rest = body.split_once(key)?.1;
    for (text, value) in [("true", true), ("false", false)] {
        if let Some(after) = rest.strip_prefix(text) {
            if after.starts_with(',') || after.starts_with('}') {
                return Some(value);
            }
        }
    }
    None
}

/// Quoted string or literal `null` following the first `key`.
/// `key` excludes the opening quote (unlike [`field_string`]'s
/// keys): `null` has no quote to include.
fn field_string_or_null(body: &str, key: &str) -> Option<Option<String>> {
    let rest = body.split_once(key)?.1;
    if let Some(after) = rest.strip_prefix("null") {
        return if after.starts_with(',') || after.starts_with('}') {
            Some(None)
        } else {
            None
        };
    }
    let quoted = format!("{key}\"");
    field_string(body, &quoted).map(Some)
}

/// Quoted string (with backslash escapes) following `key`.
fn field_string(body: &str, key: &str) -> Option<String> {
    let mut rest = body.split_once(key)?.1.chars();
    let mut out = String::new();
    loop {
        match rest.next()? {
            '"' => return Some(out),
            '\\' => match rest.next()? {
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                'u' => {
                    let hex: String = rest.by_ref().take(4).collect();
                    let code = u32::from_str_radix(&hex, 16).ok()?;
                    out.push(char::from_u32(code)?);
                }
                _ => return None,
            },
            c => out.push(c),
        }
    }
}

/// Model-stream source. `now_ms` comes from the caller's clock; the
/// loop never reads wall time, so scripted streams stay deterministic.
pub trait Provider {
    fn poll(&mut self, now_ms: u64) -> ProviderEvent;
    fn cancel(&mut self);
}

/// Why a tool invocation failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolError {
    /// The tool ran and reported failure; the bytes are its report.
    Failed(Vec<u8>),
    /// The invocation failed and produced output worth retaining.
    FailedWithOutput { reason: Vec<u8>, output: Vec<u8> },
    /// The tool never ran (missing binary, refused spawn, ...).
    Unavailable(&'static str),
}

/// Handle handed to the executor so a running tool can request
/// cancellation of the loop.
#[derive(Debug, Clone)]
pub struct ExecutorCtx {
    cancel: Arc<AtomicBool>,
    /// The call this execution belongs to.
    ///
    /// The loop knows the durable call id before it dispatches, and
    /// the executor is the only place that measures how long the work
    /// took. So the id travels with the handle: the executor can say
    /// *which* call it ran and how long it took, which is what a run
    /// report reads (`docs/design/run-report-v0.md`).
    call: Option<CallId>,
    /// The session context the call runs inside: session identity,
    /// branch, and turn number (`docs/design/session-state-v0.md`).
    session: Option<SessionContext>,
}

/// The session identity a loop-dispatched tool call runs under.
///
/// Read by executors through [`ExecutorCtx::session`]. The loop owns
/// these three values; the executor only borrows them for the call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionContext {
    /// The session this call journals into.
    pub session: SessionId,
    /// The branch the call's frames land on.
    pub branch: BranchId,
    /// The turn number the call belongs to.
    pub turn: u32,
}

impl ExecutorCtx {
    /// Test handle with no cancellation requested, so plugin crates
    /// can exercise their [`ToolExecutor`] impls outside a loop.
    pub fn for_tests() -> Self {
        Self {
            cancel: Arc::new(AtomicBool::new(false)),
            call: None,
            session: None,
        }
    }

    /// The session context of the in-flight call, when the loop
    /// dispatched it as part of a session turn.
    pub fn session(&self) -> Option<&SessionContext> {
        self.session.as_ref()
    }

    /// The call this execution belongs to, when the loop dispatched it
    /// as part of a durable call.
    pub fn call(&self) -> Option<&CallId> {
        self.call.as_ref()
    }
    /// Requests loop cancellation. Checked at the next checkpoint;
    /// in-flight admitted calls settle as outcome-unknown, never as
    /// phantom successes.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    /// Whether cancellation was requested (by anyone holding a handle).
    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }
}

/// Executes approved tool calls. Runs inside the loop's dispatch step;
/// deterministic tests inject a scripted executor.
pub trait ToolExecutor {
    fn execute(&mut self, ctx: &ExecutorCtx, name: &str, args: &[u8])
        -> Result<Vec<u8>, ToolError>;

    /// Executes an approved call with a live hook.
    ///
    /// The hook runs while the call is in flight, so a caller that is
    /// blocked on a slow tool can still repaint and read the keyboard
    /// instead of holding the turn for the call's whole deadline. It
    /// answers one question: does the caller want the call stopped?
    ///
    /// The default implementation ignores the hook, so an executor
    /// with no frame to repaint needs no change.
    fn execute_with_live(
        &mut self,
        ctx: &ExecutorCtx,
        name: &str,
        args: &[u8],
        live: &mut dyn FnMut() -> bool,
    ) -> Result<Vec<u8>, ToolError> {
        let _ = live;
        self.execute(ctx, name, args)
    }
}

/// Static loop bounds. Quota and segment budgets live with the writer
/// open arguments, not here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoopConfig {
    /// Maximum turns per `run` call. The run stops with
    /// [`RunOutcome::TurnLimit`] as soon as `max_turns` turns complete,
    /// even mid-stream..
    pub max_turns: u32,
    /// Maximum journaled text bytes per turn; the first chunk that
    /// would cross the bound ends the turn as output-bound.
    pub max_turn_bytes: u32,
    /// Per-call admission bounds (EVE-12).
    pub admission: AdmissionConfig,
}

/// How a run stopped. Counts live in [`RunReport`]; the journal
/// remains the authority on what is durable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunOutcome {
    /// Provider emitted `RunEnd`; every turn committed.
    Completed,
    /// Cancellation won at a checkpoint; in-flight calls are durable
    /// Unknown (or were never admitted).
    Cancelled,
    /// `max_turns` reached; the stream may have more events.
    TurnLimit,
    /// An admission refused `QuotaExceeded`: no new turns, the
    /// refused call journaled nothing.
    QuotaExhausted,
    /// The provider's own stream failed: the run ended on a driver
    /// failure, and the failing turn is journaled `Failed`, not
    /// `Completed`.
    Failed,
}

/// Loop-observed counts: journaled facts plus approval-log denials.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RunReport {
    pub outcome: Option<RunOutcome>,
    pub turns_completed: u32,
    pub calls_settled: u32,
    pub calls_failed: u32,
    pub calls_unknown: u32,
    pub calls_denied: u32,
}

/// Outcome of one compaction pass ([`AgentLoop::compact_range`]).
///
/// The counts are the pass's whole report: a summary journaled, or a
/// refusal. The history stays journaled either way, so a failure costs
/// the session its summary and nothing else.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CompactReport {
    /// Summaries journaled by this pass.
    pub done: u32,
    /// Hook failures (or refused summary writes) this pass.
    pub failed: u32,
}

/// Turn-marker outcomes journaled in `eve/loop-turn-v0` payloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnOutcome {
    Completed,
    OutputBound,
    Cancelled,
    QuotaHalted,
    /// The provider's own stream failed: the turn ended on a driver
    /// failure (transport death, plugin error, or stall), not on a
    /// clean completion. Journaling this as `Completed` used to put
    /// empty, dishonestly-marked turns in the journal until
    /// `max_turns`, because the loop-facing provider contract had
    /// no error channel.
    Failed,
}

impl TurnOutcome {
    /// The word the marker payload carries.
    pub fn word(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::OutputBound => "output-bound",
            Self::Cancelled => "cancelled",
            Self::QuotaHalted => "quota-halted",
            Self::Failed => "failed",
        }
    }

    /// Parses a marker's outcome word.
    pub fn parse(word: &str) -> Option<Self> {
        match word {
            "completed" => Some(Self::Completed),
            "output-bound" => Some(Self::OutputBound),
            "cancelled" => Some(Self::Cancelled),
            "quota-halted" => Some(Self::QuotaHalted),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }
}

/// One turn marker, located in the journal.
///
/// A turn marker is the loop's own record of a turn's boundary, and
/// since the branch pointer landed it also records **where the turn
/// came from**: `parent` is the marker of the turn this one descends
/// from. The journal is linear — frames are appended, never rewritten
/// — so the markers' parent pointers are what make the turns a *tree*.
///
/// The parent is the marker's **journal sequence**, not a turn number:
/// turn numbers count the turns of the journal, and the two branches
/// of one fork point would otherwise share a number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnMarker {
    /// The turn's own number: 1 for the session's first turn.
    pub turn: u32,
    /// How the turn ended.
    pub outcome: TurnOutcome,
    /// Where this marker sits in the journal.
    pub at: Sequence,
    /// The marker of the turn this one descends from, or `None` for a
    /// root turn.
    pub parent: Option<Sequence>,
    /// The named agent the turn ran under, or `None` for an
    /// unselected turn. Optional like the parent pointer: journals
    /// written before agents existed carry no field.
    pub agent: Option<String>,
    /// Sequence of the recorded tool allowlist, when the agent restricts tools.
    pub agent_tool_scope: Option<Sequence>,
}

impl TurnMarker {
    /// Parses one turn-marker payload.
    ///
    /// The payload is `"<schema>\nturn=<n> outcome=<word> parent=<p>"`,
    /// where `<p>` is a journal sequence or the word `root`, plus an
    /// optional `agent=<name>` naming the worker the turn ran under.
    /// A restricted agent can also carry `scope=<hex sequence>` pointing
    /// to its allowlist record earlier in the same journal.
    ///
    /// The parent field is **optional** in what this accepts: a
    /// journal written before the parent pointer existed carries
    /// markers without one, and those are roots of their own chain.
    /// Refusing them would make an old journal unreadable, which is a
    /// worse failure than reading it as the linear chain it was.
    /// The agent field is optional the same way — and lenient where
    /// the parent is strict: an annotation that fails its shape
    /// reads as unselected rather than voiding the turn, because a
    /// bad annotation is not a bad marker.
    pub fn parse(payload: &[u8], at: Sequence) -> Option<TurnMarker> {
        let body = payload
            .strip_prefix(TURN_MARKER_SCHEMA.as_bytes())?
            .strip_prefix(b"\n")?;
        let text = core::str::from_utf8(body).ok()?;
        let mut turn = None;
        let mut outcome = None;
        let mut parent = None;
        let mut agent = None;
        let mut agent_tool_scope = None;
        for field in text.split(' ') {
            if let Some(value) = field.strip_prefix("turn=") {
                turn = value.parse::<u32>().ok();
            } else if let Some(value) = field.strip_prefix("outcome=") {
                outcome = TurnOutcome::parse(value);
            } else if let Some(value) = field.strip_prefix("parent=") {
                parent = match value {
                    "root" => None,
                    other => Some(Sequence::new(other.parse::<u64>().ok()?).ok()?),
                };
            } else if let Some(value) = field.strip_prefix("agent=") {
                if is_agent_name(value) {
                    agent = Some(value.to_string());
                }
            } else if let Some(value) = field.strip_prefix("scope=") {
                agent_tool_scope = (value.len() <= 16
                    && value.bytes().all(|b| b.is_ascii_hexdigit()))
                .then(|| u64::from_str_radix(value, 16).ok())
                .flatten()
                .and_then(|sequence| Sequence::new(sequence).ok())
                .filter(|sequence| *sequence < at);
            }
        }
        Some(TurnMarker {
            turn: turn?,
            outcome: outcome?,
            at,
            parent,
            agent_tool_scope: agent.as_ref().and(agent_tool_scope),
            agent,
        })
    }
}

/// Why a fork was refused.
#[derive(Debug)]
pub enum ForkError {
    /// The sequence is not a turn marker of this journal: a fork from a
    /// frame that is not a turn would put the branch somewhere the tree
    /// cannot describe.
    NotATurn(Sequence),
    /// The journal could not be read, so the fork cannot be trusted.
    Journal(WriterError),
}

impl core::fmt::Display for ForkError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::NotATurn(sequence) => write!(
                f,
                "sequence {} is not a turn marker of this journal",
                sequence.get()
            ),
            Self::Journal(error) => write!(f, "journal read failed: {error}"),
        }
    }
}

impl std::error::Error for ForkError {}

impl From<WriterError> for ForkError {
    fn from(error: WriterError) -> Self {
        Self::Journal(error)
    }
}

/// The turns of one session, as a tree.
///
/// The tree is read out of the journal's turn markers: each marker
/// names the marker it descends from, so a turn's ancestors are a walk
/// up the parent pointers and a branch is the set of turns that are
/// *not* on the path the session continues on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TurnTree {
    nodes: Vec<TurnMarker>,
}

impl TurnTree {
    /// Builds the tree from markers in journal order.
    pub fn build(nodes: Vec<TurnMarker>) -> TurnTree {
        TurnTree { nodes }
    }

    /// The markers, in journal order.
    pub fn nodes(&self) -> &[TurnMarker] {
        &self.nodes
    }

    /// The marker at a journal sequence.
    pub fn at(&self, at: Sequence) -> Option<&TurnMarker> {
        self.nodes.iter().find(|node| node.at == at)
    }

    /// The marker of a turn number.
    ///
    /// Turn numbers are journal-wide, so a number names one marker.
    pub fn turn(&self, turn: u32) -> Option<&TurnMarker> {
        self.nodes.iter().find(|node| node.turn == turn)
    }

    /// The newest marker: the turn the session was on when it was last
    /// written.
    ///
    /// Every marker descends from the one before it unless a fork
    /// redirected it, and a fork's marker is newer than the branch it
    /// left — so the newest marker is the tip of the path the session
    /// continues on.
    pub fn newest(&self) -> Option<&TurnMarker> {
        self.nodes.last()
    }

    /// The turns that descend from a marker, in journal order.
    pub fn children_of(&self, at: Sequence) -> Vec<&TurnMarker> {
        self.nodes
            .iter()
            .filter(|node| node.parent == Some(at))
            .collect()
    }

    /// The path from the root to a marker, oldest first.
    ///
    /// A marker whose parent is not in the tree is a root of its own
    /// chain: the walk stops there rather than guessing where the
    /// chain began.
    pub fn path_to(&self, at: Sequence) -> Vec<&TurnMarker> {
        let mut path: Vec<&TurnMarker> = Vec::new();
        let mut seen: Vec<Sequence> = Vec::new();
        let mut cursor = self.at(at);
        while let Some(node) = cursor {
            if seen.contains(&node.at) {
                break;
            }
            seen.push(node.at);
            path.push(node);
            cursor = node.parent.and_then(|parent| self.at(parent));
        }
        path.reverse();
        path
    }

    /// The turns a fork at `fork_at` leaves behind: the turns of the
    /// current path that are **not** ancestors of `fork_at`.
    ///
    /// Forking back to an earlier turn of the current path abandons
    /// everything after it. Forking *into* an abandoned branch
    /// abandons whatever the current path did past the common
    /// ancestor, and resumes the branch — the same rule, read the
    /// other way round.
    ///
    /// A fork at the current tip abandons nothing: there was no branch
    /// to leave.
    pub fn abandoned_by(&self, fork_at: Sequence, current: Option<Sequence>) -> Vec<&TurnMarker> {
        let Some(current) = current else {
            return Vec::new();
        };
        let ancestors: Vec<Sequence> = self.path_to(fork_at).iter().map(|node| node.at).collect();
        self.path_to(current)
            .into_iter()
            .filter(|node| !ancestors.contains(&node.at))
            .collect()
    }
}

/// What a compaction summary is.
///
/// An **account** is the model's own account of the history it covers:
/// the turns it stands for are not sent again, because the account says
/// what they said. A **ledger** records only the coverage — how much
/// was elided, not what was said — so the turns it covers are still
/// worth sending, and a ledger is what a session with no model to ask
/// writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SummaryKind {
    Account,
    Ledger,
}

impl SummaryKind {
    /// The word the summary header carries.
    pub const fn word(self) -> &'static str {
        match self {
            Self::Account => "account",
            Self::Ledger => "ledger",
        }
    }

    /// The word a summary header carries, read back.
    ///
    /// A header with no word is a ledger: the word did not exist before
    /// accounts did, and a summary that predates the distinction
    /// covered its history with a count and nothing else.
    pub fn from_word(word: &str) -> Self {
        match word {
            "account" => Self::Account,
            _ => Self::Ledger,
        }
    }
}

/// What `CompactPolicy::summarize` returns: the summary bytes plus
/// the usage the summary call billed, if the policy made one. A ledger
/// policy made no call, so its usage is `None` and the loop journals
/// no usage frame for the pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SummaryOutcome {
    /// The summary that stands for the covered range.
    pub summary: Vec<u8>,
    /// The summary call's billed usage, when the policy made a call.
    pub usage: Option<CallUsage>,
}

/// What `CompactPolicy::summarize` fails with: the reason plus the
/// failed call's billed usage, when the provider reported any. A
/// refused call still billed its prompt; the loop journals that
/// usage without inventing the coverage the call never produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SummaryFailure {
    /// Why no summary stands for the covered range.
    pub reason: String,
    /// The failed call's billed usage, when the provider reported any.
    /// Boxed: the struct is a `Result` error variant, and an inline
    /// `CallUsage` pushes it over clippy's large-error bar.
    pub usage: Option<Box<CallUsage>>,
}

impl From<String> for SummaryFailure {
    fn from(reason: String) -> Self {
        Self {
            reason,
            usage: None,
        }
    }
}

/// Host-owned compaction policy (EVE-36). The host names the range of
/// history the model is losing, and the policy writes the summary that
/// stands for it. `covered` is the events inside that range, oldest
/// first; `detail` carries their payload bytes. Failure is ordinary —
/// the loop counts it and continues — so policies must fail closed,
/// never partial.
pub trait CompactPolicy: core::fmt::Debug {
    /// What kind of summary this policy writes.
    fn kind(&self) -> SummaryKind;

    /// The most history this policy reads for one summary.
    ///
    /// The summary is a model call like any other, so the history it
    /// reads has to fit the model's window. The policy knows the model
    /// it writes with, so the policy says how much it may read.
    ///
    /// `None` means it reads none of it: a ledger records the coverage
    /// — how much was elided — and nothing about what was said, so
    /// there is nothing to read, and the whole range it is given is
    /// covered. `Some(bytes)` is the most it may read, and it covers
    /// only what it read: a summary that stands for history it never
    /// saw would be a provenance claim without evidence.
    fn detail_cap(&self) -> Option<u64>;

    /// Writes the summary that stands for the history `covered` names.
    ///
    /// `previous` is the summary that already stands for the history
    /// *before* `covered` — empty when there is none. A policy that
    /// writes prose needs it: each pass covers only the slice that fell
    /// out this time, so without the previous summary the account would
    /// describe one turn instead of the session. A policy that writes a
    /// ledger may ignore it.
    fn summarize(
        &mut self,
        covered: &[ContextEvent],
        detail: &[u8],
        previous: &[u8],
    ) -> Result<SummaryOutcome, SummaryFailure>;
}

/// Live compaction state: the host policy, the highest covered
/// sequence (recovered from journaled summaries at attach, so resume
/// never re-compacts a provenanced range), and the summary that stands
/// for the history covered so far (recovered the same way, so a
/// resumed session's next summary carries the earlier one forward).
struct Compactor {
    policy: Box<dyn CompactPolicy>,
    covered_through: Option<Sequence>,
    last_summary: Vec<u8>,
}

impl core::fmt::Debug for Compactor {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Compactor")
            .field("covered_through", &self.covered_through)
            .finish_non_exhaustive()
    }
}

/// Minimal core agent loop. Owns one writer, one approval gate, one
/// executor and one provider; exactly one `run` at a time (`&mut`).
pub struct AgentLoop<P, E> {
    writer: LockedSegmentWriter,
    session: SessionId,
    branch: BranchId,
    gate: ApprovalGate,
    /// The merged catalog the gate was built from, kept so hosts can
    /// re-derive provider-facing schemas after a reopen. Cloned at
    /// open; the gate owns the approving copy.
    catalog: ToolCatalog,
    executor: E,
    provider: P,
    config: LoopConfig,
    cancel: Arc<AtomicBool>,
    parent: Option<Sequence>,
    next_turn: u32,
    /// The marker of the turn this session is on: the leaf.
    ///
    /// The journal is append-only, so the leaf is not a pointer that
    /// moves over history — it is the marker the *next* turn descends
    /// from, and a fork replaces it with an earlier marker. Nothing is
    /// rewritten when the leaf moves; the abandoned path stays in the
    /// journal.
    leaf: Option<Sequence>,
    /// A fork waiting to happen: the next turn descends from this
    /// marker rather than from the leaf.
    pending_parent: Option<Sequence>,
    /// The named agent turns run under, if one is selected: every
    /// turn marker carries it until the selection clears. Session
    /// memory, not journal state — a resumed session reselects.
    current_agent: Option<String>,
    compactor: Option<Compactor>,
    /// Recovery evidence observed while opening the durable journal.
    /// The CLI projects this into its visible transcript; lower-level
    /// embedders can inspect it without losing the notice.
    recovery_notice: Option<corelib::journal::RecoveryNotice>,
}

impl<P, E> core::fmt::Debug for AgentLoop<P, E> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("AgentLoop")
            .field("session", &self.session)
            .field("next_turn", &self.next_turn)
            .finish_non_exhaustive()
    }
}

impl<P: Provider, E: ToolExecutor> AgentLoop<P, E> {
    /// Opens (creating or recovering) the session journal, then replays
    /// to resume turn numbering. The provider is never polled before
    /// persistence is open and replayed: initialization order is
    /// persistence first, stream second, by construction.
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        dir: &Path,
        session: SessionId,
        branch: BranchId,
        segment: SegmentConfig,
        quota: QuotaConfig,
        catalog: ToolCatalog,
        policy: ApprovalPolicy,
        config: LoopConfig,
        executor: E,
        provider: P,
    ) -> Result<Self, WriterError> {
        let (mut writer, recovery_notice) = LockedSegmentWriter::create_or_recover_with_quota(
            dir,
            session.clone(),
            WriteMode::Strict,
            segment,
            quota,
        )?;
        let (turn_count, leaf) = scan_turn_markers(&mut writer)?;
        let next_turn = turn_count + 1;
        let parent = writer.high_water();
        Ok(Self {
            writer,
            session,
            branch,
            gate: ApprovalGate::new(catalog.clone(), policy),
            catalog,
            executor,
            provider,
            config,
            cancel: Arc::new(AtomicBool::new(false)),
            parent,
            next_turn,
            leaf,
            pending_parent: None,
            current_agent: None,
            compactor: None,
            recovery_notice,
        })
    }

    /// Returns recovery evidence observed while opening the journal.
    pub fn recovery_notice(&self) -> Option<corelib::journal::RecoveryNotice> {
        self.recovery_notice
    }

    /// Attaches a host compaction policy. Recovers the highest journaled
    /// summary coverage, so a resumed session never re-compacts a
    /// provenanced range, and the summary that stands for the covered
    /// history, so the next one carries it forward instead of
    /// describing only the slice that fell out this time. No policy
    /// without this call: the loop journals everything and compacts
    /// nothing by default.
    ///
    /// There is no budget here on purpose. The host knows what the model
    /// is losing — it measured the conversation the model reads — so it
    /// names the range, and the loop covers exactly that range. A
    /// budget inside the loop would be a second measure of the same
    /// thing, and the two would drift.
    pub fn with_compaction(mut self, policy: Box<dyn CompactPolicy>) -> Result<Self, WriterError> {
        let mut covered_through = None;
        let mut last_account: Option<(u64, Vec<u8>)> = None;
        self.writer.replay(|item| {
            if let ReplayItem::Record(record) = item {
                let event = record.event();
                let loop_owned = event
                    .plugin
                    .as_ref()
                    .is_some_and(|plugin| plugin.as_str() == LOOP_PLUGIN);
                if event.kind == EventKind::Custom && loop_owned {
                    if let Some(last) = parse_compact_last(&event.payload) {
                        if covered_through.is_none_or(|high: Sequence| last.get() > high.get()) {
                            covered_through = Some(last);
                        }
                        // The newest account is the account: it was
                        // written with the one before it. A ledger says
                        // how much was elided and nothing about what, so
                        // it is not carried forward — there is nothing
                        // in it to carry.
                        if parse_compact_kind(&event.payload) == SummaryKind::Account
                            && last_account
                                .as_ref()
                                .is_none_or(|(high, _)| last.get() > *high)
                        {
                            last_account = Some((
                                last.get(),
                                parse_compact_summary(&event.payload)
                                    .map(<[u8]>::to_vec)
                                    .unwrap_or_default(),
                            ));
                        }
                    }
                }
            }
            true
        })?;
        self.compactor = Some(Compactor {
            policy,
            covered_through,
            last_summary: last_account.map(|(_, body)| body).unwrap_or_default(),
        });
        Ok(self)
    }

    /// Covers a journal range with one summary.
    ///
    /// The host names the range because the host knows what the model
    /// is losing: it measured the conversation the model reads, so it
    /// knows which turns did not fit the model's window. The loop owns
    /// the durable write and the provenance — the summary says which
    /// turns it stands for — and covers exactly the range it was given.
    ///
    /// The covered events are the ones that were **said**: the
    /// operator's lines, a supervisor's steered lines, and the model's
    /// own answers. A call's output is not said, and neither is the
    /// loop's bookkeeping, so neither is summarized.
    ///
    /// The policy reads at most its own detail cap, and the summary
    /// covers only what the policy was given: a summary that stands for
    /// history it never saw would be a provenance claim without
    /// evidence. What it did not cover stays uncovered, and the next
    /// pass covers it.
    ///
    /// Never fails the session: a policy failure or a refused write
    /// lands in `failed`, and the history stays journaled either way.
    pub fn compact_range(
        &mut self,
        first: Sequence,
        last: Sequence,
    ) -> Result<CompactReport, WriterError> {
        let covered_through = match self.compactor.as_ref() {
            Some(compactor) => compactor.covered_through,
            None => return Ok(CompactReport::default()),
        };
        // An empty or backwards range covers nothing, and a range that
        // is already covered is not covered twice.
        if first.get() > last.get()
            || covered_through.is_some_and(|high: Sequence| last.get() <= high.get())
        {
            return Ok(CompactReport::default());
        }
        let cap = self
            .compactor
            .as_ref()
            .expect("attached above")
            .policy
            .detail_cap();
        // The covered events, oldest first, and their payload bytes. The
        // walk stops when the next event would not fit the cap: the
        // summary is written from what the policy was given, and the
        // range it covers is the range it was given.
        let mut candidates: Vec<ContextEvent> = Vec::new();
        let mut detail: Vec<u8> = Vec::new();
        self.writer.replay(|item| {
            if let ReplayItem::Record(record) = item {
                let event = record.event();
                let seq = event.sequence.get();
                if seq < first.get() || seq > last.get() {
                    return true;
                }
                if covered_through.is_some_and(|high: Sequence| seq <= high.get()) {
                    return true;
                }
                if spoken(event).is_none() {
                    return true;
                }
                if let Some(cap) = cap {
                    if detail.len().saturating_add(event.payload.len()) > cap as usize {
                        return false;
                    }
                    detail.extend_from_slice(&event.payload);
                }
                candidates.push(ContextEvent {
                    sequence: event.sequence,
                    branch: event.branch.clone(),
                    bytes: event.payload.len() as u64,
                    protected: false,
                });
            }
            true
        })?;
        if candidates.is_empty() {
            return Ok(CompactReport::default());
        }
        let first_covered = candidates.first().expect("guarded non-empty").sequence;
        let last_covered = candidates.last().expect("guarded non-empty").sequence;
        let bytes: u64 = candidates.iter().map(|e| e.bytes).sum();
        // The summary that already stands for the history before this
        // one. The policy carries it forward, so each pass describes the
        // session rather than the slice that fell out this time.
        let previous = self
            .compactor
            .as_ref()
            .expect("attached above")
            .last_summary
            .clone();
        let outcome = match self
            .compactor
            .as_mut()
            .expect("attached above")
            .policy
            .summarize(&candidates, &detail, &previous)
        {
            Ok(outcome) => outcome,
            Err(failure) => {
                // A failed summary call journals its billed usage, if
                // the provider reported any, and never its coverage:
                // the spend happened, the summary did not. A usage
                // write failure is the failure: the pass reports
                // failed, exactly like the success path.
                if let Some(usage) = failure.usage {
                    let payload = usage.encode().into_bytes();
                    if self.append_frame(EventKind::Usage, None, payload).is_err() {
                        return Ok(CompactReport { done: 0, failed: 1 });
                    }
                }
                return Ok(CompactReport { done: 0, failed: 1 });
            }
        };
        // The summary call billed before its compaction record exists,
        // so its usage is journalled first: a compaction write that
        // fails after this leaves an honest cost record, and the retry
        // re-summarizes — a new call with its own usage — rather than
        // duplicating one coverage record.
        if let Some(usage) = outcome.usage {
            let payload = usage.encode().into_bytes();
            if self.append_frame(EventKind::Usage, None, payload).is_err() {
                return Ok(CompactReport { done: 0, failed: 1 });
            }
        }
        let summary = outcome.summary;
        if summary.len() as u64 > self.config.admission.max_output_bytes {
            // Oversize summaries fail closed through the hook error path:
            // never a truncated provenance claim.
            return Ok(CompactReport { done: 0, failed: 1 });
        }
        let header = format!(
            "first={} last={} branch={} bytes={} kind={}",
            first_covered.get(),
            last_covered.get(),
            self.branch,
            bytes,
            self.compactor
                .as_ref()
                .expect("attached above")
                .policy
                .kind()
                .word()
        );
        let mut payload = header.into_bytes();
        payload.push(b'\n');
        payload.extend_from_slice(&summary);
        match self.append_custom(COMPACTION_SCHEMA, payload) {
            Ok(_) => {
                let compactor = self.compactor.as_mut().expect("attached above");
                compactor.covered_through = Some(last_covered);
                // The summary that stands for the history covered so
                // far: the next pass carries it forward, so the account
                // grows instead of restarting.
                compactor.last_summary = summary;
                Ok(CompactReport { done: 1, failed: 0 })
            }
            Err(_) => Ok(CompactReport { done: 0, failed: 1 }),
        }
    }

    /// Requests cancellation. Idempotent; checked before every
    /// provider poll, before dispatch, and after the executor returns.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    /// Uses a host-owned cancellation latch for this loop and its tools.
    /// For a one-shot group of loops, raise the latch once and leave it set
    /// until every loop has finished.
    pub fn with_shared_cancellation(mut self, cancel: Arc<AtomicBool>) -> Self {
        self.cancel = cancel;
        self
    }

    /// Clears a cancel that has already been accounted for.
    ///
    /// A cancel belongs to the turn it stopped, not to the session: the
    /// flag is a latch with no expiry, so a session that was cancelled once
    /// refused every later turn at the loop's first checkpoint. Only valid
    /// between turns -- clearing it while a round is in flight would
    /// resurrect a cancelled one.
    pub fn reset_cancel(&self) {
        self.cancel.store(false, Ordering::SeqCst);
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    /// Number of the turn the next `run` will journal first. Exposed
    /// so restart tests can assert replay-before-poll numbering.
    pub fn next_turn(&self) -> u32 {
        self.next_turn
    }

    /// The durable session this loop journals into. Exposed because a
    /// frontend can open a *second* session in the same directory
    /// (`/new`), and the operator is entitled to be told which one
    /// their next line lands in: a swap that only the loop knew about
    /// would leave the surface claiming a journal it no longer writes.
    /// The executor the loop dispatches through. The session uses
    /// it to reserve transcript rows the executor settles by — the
    /// same bargain the record keeps, with the row beside it.
    pub fn executor(&self) -> &E {
        &self.executor
    }

    /// Mutable view of the installed executor, so the host that owns
    /// the loop can stage one call's input (for example a settled
    /// `ask_question` answer) before dispatching it.
    pub fn executor_mut(&mut self) -> &mut E {
        &mut self.executor
    }

    pub fn session_id(&self) -> &SessionId {
        &self.session
    }

    /// Highest durable journal sequence currently owned by this loop.
    /// Frontends use this as a projection watermark; it never implies
    /// that an unflushed relaxed frame is durable.
    pub fn high_water(&self) -> Option<Sequence> {
        self.writer.high_water()
    }

    /// Session approval/denial log. Read-only view over the gate's
    /// audit trail in decision order, so integration gates can
    /// assert denials were logged without touching dispatch.
    pub fn approval_log(&self) -> Vec<ApprovalRecord> {
        self.gate.log().to_vec()
    }

    /// Peek at the rule one dispatch would apply — no audit row.
    /// Interactive hosts prompt on `Ask` before queueing the call.
    pub fn approval_rule(&self, tool: &str) -> PolicyRule {
        self.gate.rule_for(tool)
    }

    /// Names currently exposed through the approval catalog.
    pub fn tool_names(&self) -> Vec<String> {
        self.gate.tool_names()
    }

    /// The merged catalog this loop approves and executes against.
    /// Hosts re-derive provider-facing schemas from it after any
    /// reopen, so the offered tools can never drift from the gated
    /// ones.
    pub fn catalog(&self) -> &ToolCatalog {
        &self.catalog
    }

    /// Adds another validated catalog to the live loop, updating the
    /// approval gate's catalog as well. Policy, hard denies, session
    /// grants, and the audit log stay in place; a duplicate name is a
    /// collision and changes nothing.
    pub fn merge_catalog(
        &mut self,
        other: &ToolCatalog,
    ) -> Result<(), pluginapi::approval::CatalogError> {
        let merged = self.catalog.merge(other)?;
        self.gate.replace_catalog(merged.clone());
        self.catalog = merged;
        Ok(())
    }

    /// Tools approved for this session so far (asked and allowed).
    /// A second call needs no prompt; its dispatch still records
    /// `AllowedBySession`.
    pub fn session_approvals(&self) -> Vec<String> {
        self.gate.session_approvals()
    }

    /// Installs the decider for `Ask`-ruled tools. Replacing it
    /// mid-session keeps prior session approvals.
    pub fn set_approver(&mut self, approver: Box<dyn Approver>) {
        self.gate.set_approver(approver);
    }

    /// Drops a transient approver after dispatch.
    pub fn clear_approver(&mut self) {
        self.gate.clear_approver();
    }

    /// Replaces the default approval rule mid-session. Prior
    /// records stand; the next dispatch records under the new rule.
    pub fn set_approval_default(&mut self, rule: PolicyRule) {
        self.gate.set_default(rule);
    }

    /// Arms or disarms the shape-based destructive gate (EVE-85)
    /// on the held policy. When on and the default is `Allow`,
    /// classified catalog names pin to `Ask` without a per-tool
    /// entry, so dynamic catalogs (skills, local plugins, future
    /// ABI methods) route through the gate alongside the static
    /// four. The gate is suppressed under non-`Allow` defaults.
    /// See [`pluginapi::approval::ApprovalPolicy::with_destructive_gate`].
    pub fn set_approval_destructive_gate(&mut self, on: bool) {
        self.gate.set_destructive_gate(on);
    }

    /// Adds exact hard-denied names to the approval gate. The set
    /// only grows for this loop and outranks default rules, per-tool
    /// rules, and restored session grants.
    pub fn set_approval_hard_denies(&mut self, tools: impl IntoIterator<Item = String>) {
        self.gate.add_hard_denies(tools);
    }

    /// Pins one tool's approval rule mid-session (per-tool
    /// overrides survive default changes).
    pub fn set_approval_tool_rule(&mut self, tool: &str, rule: PolicyRule) {
        self.gate.set_tool_rule(tool, rule);
    }

    /// Drops one tool's pinned rule so the default applies again.
    pub fn clear_approval_tool_rule(&mut self, tool: &str) {
        self.gate.clear_tool_rule(tool);
    }

    /// Whether a per-tool approval override exists. See
    /// `pluginapi::approval::ApprovalPolicy::has_tool_rule`.
    pub fn has_approval_tool_rule(&self, tool: &str) -> bool {
        self.gate.has_tool_rule(tool)
    }

    /// Restores session-approved tools from durable UI state (resume
    /// across restarts). See `ApprovalGate::restore_session_approvals`.
    pub fn restore_session_approvals(&mut self, tools: Vec<String>) {
        self.gate.restore_session_approvals(tools);
    }

    /// Revokes all remembered approvals in this session.
    pub fn clear_session_approvals(&mut self) {
        self.gate.clear_session_approvals();
    }

    /// Sets the agent-wide approval shape (eve's `agent.ts` approval).
    pub fn set_approval_default_shape(&mut self, shape: ApprovalShape) {
        self.gate.set_default_shape(shape);
    }

    /// Declares one tool's own approval shape.
    pub fn set_approval_tool_shape(&mut self, tool: &str, shape: ApprovalShape) {
        self.gate.set_tool_shape(tool, shape);
    }

    /// Installs the decision-model seam behind `auto()`.
    pub fn set_approval_classifier(&mut self, classifier: Box<dyn AutoClassifier>) {
        self.gate.set_classifier(classifier);
    }

    /// Drops the decision-model seam; `auto()` asks from then on.
    pub fn clear_approval_classifier(&mut self) {
        self.gate.clear_classifier();
    }

    /// Sets the other-person steer list (`steeredBy`). Empty clears it.
    pub fn set_approval_steered_by(&mut self, tokens: Vec<String>) {
        self.gate.set_steered_by(tokens);
    }

    /// Records one other-person steer joining the running turn.
    pub fn mark_approval_steered(&mut self, token: String) {
        self.gate.mark_steered(token);
    }

    /// Clears `steeredBy`: the caller spoke or approved a call.
    pub fn clear_approval_steered(&mut self) {
        self.gate.clear_steered();
    }

    pub fn approval_steered_by(&self) -> &[String] {
        self.gate.steered_by()
    }

    /// Whether one call needs a person before dispatch: the full
    /// approval resolution (base rule + shapes + session grants +
    /// classifier seam) without recording or admitting anything. The
    /// classifier verdict is cached for the matching dispatch `check`.
    /// `caller_present` false means a surface with no interactive
    /// caller, where a `steered()` trigger denies instead of asking.
    pub fn approval_needs_prompt(&mut self, tool: &str, args: &[u8], caller_present: bool) -> bool {
        self.gate.needs_prompt(tool, args, caller_present)
    }

    /// Whether the gate refuses this call before any approval shape or
    /// prompt is consulted. Records nothing and admits nothing.
    pub fn approval_blocked(&mut self, tool: &str, args: &[u8]) -> bool {
        self.gate.blocked(tool, args)
    }

    /// Drives the provider stream to a terminal event. Each turn ends
    /// with a journaled marker plus `commit()`; only committed turns
    /// are acknowledged.
    pub fn run(&mut self, clock_ms: u64) -> Result<RunReport, WriterError> {
        let mut idle = || false;
        self.run_with_live(clock_ms, &mut idle)
    }

    /// Drives the provider stream to a terminal event, handing an
    /// admitted call a hook that runs while the call is in flight.
    ///
    /// The hook is the loop's half of the yield: a call that blocks
    /// for its whole deadline would otherwise hold the turn, and the
    /// surface would sit on one frame while the operator watched
    /// nothing move. The hook answers whether the caller wants the
    /// call stopped.
    pub fn run_with_live(
        &mut self,
        clock_ms: u64,
        live: &mut dyn FnMut() -> bool,
    ) -> Result<RunReport, WriterError> {
        let mut report = RunReport {
            outcome: None,
            ..RunReport::default()
        };
        let mut text_bytes: u32 = 0;
        let mut turn_dirty = false;
        if self.cancelled() {
            report.outcome = Some(RunOutcome::Cancelled);
            return Ok(report);
        }
        if self.config.max_turns == 0 {
            report.outcome = Some(RunOutcome::TurnLimit);
            return Ok(report);
        }
        loop {
            if self.cancelled() {
                self.end_turn(TurnOutcome::Cancelled, &mut report)?;
                report.outcome = Some(RunOutcome::Cancelled);
                return Ok(report);
            }
            match self.provider.poll(clock_ms) {
                ProviderEvent::TextChunk(chunk) => {
                    if text_bytes as u64 + chunk.len() as u64 > self.config.max_turn_bytes as u64 {
                        // Bound hit: drop the chunk whole (never journal a
                        // partial chunk) and close the turn as output-bound.
                        self.end_turn(TurnOutcome::OutputBound, &mut report)?;
                        text_bytes = 0;
                        turn_dirty = false;
                        if !self.more_turns(&report) {
                            report.outcome = Some(RunOutcome::TurnLimit);
                            return Ok(report);
                        }
                    } else {
                        text_bytes += chunk.len() as u32;
                        self.append_frame(EventKind::Message, None, chunk)?;
                        turn_dirty = true;
                    }
                }
                ProviderEvent::ToolCall { id, name, args } => {
                    turn_dirty = true;
                    match self.dispatch_call(&id, &name, &args, live) {
                        Ok(SettledAs::Settled) => report.calls_settled += 1,
                        Ok(SettledAs::Failed) => report.calls_failed += 1,
                        Ok(SettledAs::Denied) => report.calls_denied += 1,
                        Ok(SettledAs::Unknown) => report.calls_unknown += 1,
                        Ok(SettledAs::Skipped) => {}
                        Err(DispatchHalt::Quota) => {
                            // Each call settles inline, so no admitted work
                            // is left hanging; stop new turns here.
                            self.end_turn_quota_halt(&mut report)?;
                            report.outcome = Some(RunOutcome::QuotaExhausted);
                            return Ok(report);
                        }
                        Err(DispatchHalt::Writer(error)) => return Err(error),
                    }
                    self.sync_parent();
                    if self.cancelled() {
                        self.end_turn(TurnOutcome::Cancelled, &mut report)?;
                        report.outcome = Some(RunOutcome::Cancelled);
                        return Ok(report);
                    }
                }
                ProviderEvent::TurnEnd => {
                    self.end_turn(TurnOutcome::Completed, &mut report)?;
                    text_bytes = 0;
                    turn_dirty = false;
                    if !self.more_turns(&report) {
                        report.outcome = Some(RunOutcome::TurnLimit);
                        return Ok(report);
                    }
                }
                ProviderEvent::TurnFailed(_reason) => {
                    // The provider's own stream failed: the turn is
                    // failed, not completed, and the run ends here.
                    // The loop has no other failure channel, so this
                    // event is what a driver yields instead of a
                    // fake `TurnEnd` that would be journaled as a
                    // completed (then again and again: empty) turn.
                    self.end_turn(TurnOutcome::Failed, &mut report)?;
                    report.outcome = Some(RunOutcome::Failed);
                    return Ok(report);
                }
                ProviderEvent::Usage(record) => {
                    let payload = record.encode().into_bytes();
                    self.append_frame(EventKind::Usage, None, payload)?;
                    turn_dirty = true;
                }
                ProviderEvent::RunEnd => {
                    if turn_dirty {
                        self.end_turn(TurnOutcome::Completed, &mut report)?;
                    }
                    report.outcome = Some(RunOutcome::Completed);
                    return Ok(report);
                }
            }
        }
    }

    /// Turns may continue while fewer than `max_turns` completed.
    fn more_turns(&self, report: &RunReport) -> bool {
        report.turns_completed < self.config.max_turns
    }

    /// Journals one turn marker and commits. The marker is part of the
    /// committed turn: a crash before commit loses at most the
    /// uncommitted tail, and restart numbering replays markers only.
    ///
    /// The marker names its parent: the marker the turn descends from,
    /// or `root` for the session's first turn. A pending fork wins over
    /// the leaf — that is what a fork *is*: the next turn continues
    /// from an earlier marker, and the path it leaves stays in the
    /// journal.
    fn end_turn(
        &mut self,
        outcome: TurnOutcome,
        report: &mut RunReport,
    ) -> Result<(), WriterError> {
        let parent = self.pending_parent.take().or(self.leaf);
        let mut payload = format!(
            "turn={} outcome={} parent={}",
            self.next_turn,
            outcome.word(),
            parent_word(parent)
        );
        // The selected agent rides the marker: which worker ran is
        // a fact about the turn, not the session. Defensive shape
        // check — selection validates, but the writer must never
        // emit a marker its own parser would misread.
        if let Some(agent) = self
            .current_agent
            .as_deref()
            .filter(|name| is_agent_name(name))
        {
            payload.push_str(" agent=");
            payload.push_str(agent);
            if let Some(tools) = self.gate.tool_allowlist() {
                let mut scope = format!("agent={agent}\n");
                for tool in tools {
                    scope.push_str(tool);
                    scope.push('\n');
                }
                let at = self.append_custom(AGENT_TOOL_SCOPE_SCHEMA, scope.into_bytes())?;
                payload.push_str(&format!(" scope={:x}", at.get()));
            }
        }
        debug_assert!(payload.len() <= MAX_TURN_MARKER_BYTES);
        let at = self.append_custom(TURN_MARKER_SCHEMA, payload.into_bytes())?;
        self.writer.commit()?;
        self.leaf = Some(at);
        self.next_turn += 1;
        report.turns_completed += 1;
        Ok(())
    }

    /// Quota halt: the refused call journaled nothing. Journal a
    /// `quota-halted` marker when it still fits; when even the marker
    /// is over budget, commit the tail unmarked WITHOUT advancing the
    /// turn number, so restart reuses it instead of slipping.
    fn end_turn_quota_halt(&mut self, report: &mut RunReport) -> Result<(), WriterError> {
        let parent = self.pending_parent.take().or(self.leaf);
        let payload = format!(
            "turn={} outcome=quota-halted parent={}",
            self.next_turn,
            parent_word(parent)
        );
        match self.append_custom(TURN_MARKER_SCHEMA, payload.into_bytes()) {
            Ok(at) => {
                self.writer.commit()?;
                self.leaf = Some(at);
                self.next_turn += 1;
                report.turns_completed += 1;
                Ok(())
            }
            Err(WriterError::QuotaExceeded { .. }) => self.writer.commit().map(|_| ()),
            Err(error) => Err(error),
        }
    }

    /// Approval → admission → dispatch → executor → settlement for one
    /// call. Denials journal nothing; journal failures surface as
    /// `SettledAs::Unknown` exactly when the admission contract holds
    /// the call unknown, and halt the run loudly otherwise (a refused
    /// loop-built frame is a loop bug, not a call standing).
    fn dispatch_call(
        &mut self,
        id: &str,
        name: &str,
        args: &[u8],
        live: &mut dyn FnMut() -> bool,
    ) -> Result<SettledAs, DispatchHalt> {
        // A provider-supplied id that is not a valid CallId fails
        // THIS call, not the whole turn: the id cannot name any
        // journal frame, so there is nothing to admit it under, but
        // halting here killed the run with no terminal frame over
        // one malformed id. The call settles failed and the turn
        // continues to its own terminal.
        let Some(call_id) = CallId::new(id).ok() else {
            // A call that failed to be keyed still leaves a durable
            // record: the run fact names the raw id and the tool
            // even though no call frame can be keyed to it. An
            // unrecorded failure was a run report with a count but
            // no journal resolution.
            let payload = malformed_call_fact(id, name, args);
            let mut tagged = RUN_FACT_SCHEMA.as_bytes().to_vec();
            tagged.push(b'\n');
            tagged.extend_from_slice(payload.as_bytes());
            let sequence = self.peek_sequence().map_err(DispatchHalt::Writer)?;
            let event = EventEnvelope {
                session: self.session.clone(),
                branch: self.branch.clone(),
                sequence,
                parent: self.parent,
                kind: EventKind::Custom,
                call: None,
                plugin: Some(PluginId::new(LOOP_PLUGIN).expect("loop plugin id is valid")),
                schema: SchemaVersion::V0,
                payload: tagged,
            };
            let raw = encode_envelope(&event).into_bytes();
            self.writer.append(&raw).map_err(DispatchHalt::Writer)?;
            self.sync_parent();
            return Ok(SettledAs::Failed);
        };
        if self.gate.check(name, args).is_err() {
            return Ok(SettledAs::Denied);
        }
        if self.cancelled() {
            // Cancelled before admission: nothing journaled, nothing to
            // settle; the caller closes the turn as cancelled.
            return Ok(SettledAs::Skipped);
        }
        let intent = self.intent_frame(&call_id, name, args)?;
        let token = match self.writer.admit_call(
            call_id.clone(),
            self.branch.clone(),
            intent.len() as u64,
            self.config.admission,
        ) {
            Ok(token) => token,
            Err(WriterError::QuotaExceeded { .. }) => return Err(DispatchHalt::Quota),
            Err(error) => return Err(DispatchHalt::Writer(error)),
        };
        if self.cancelled() {
            return self.settle_cancelled(&call_id);
        }
        if let Err(error) = self.writer.dispatch_intent(&token, &intent) {
            if self.writer.unknown_calls().contains(&call_id) {
                return Ok(SettledAs::Unknown);
            }
            return Err(DispatchHalt::Writer(error));
        }
        self.sync_parent();
        let ctx = ExecutorCtx {
            cancel: Arc::clone(&self.cancel),
            call: Some(call_id.clone()),
            session: Some(SessionContext {
                session: self.session.clone(),
                branch: self.branch.clone(),
                turn: self.next_turn,
            }),
        };
        let executed = self.executor.execute_with_live(&ctx, name, args, live);
        if self.cancelled() {
            return self.settle_cancelled(&call_id);
        }
        match executed {
            Ok(output) | Err(ToolError::FailedWithOutput { output, .. })
                if output.len() as u64 > self.config.admission.max_output_bytes =>
            {
                // Oversize output fails closed: nothing journaled for
                // the output, call closed as Failed (EVE-12).
                self.writer
                    .fail_call(&token, self.branch.clone(), b"output over bound")
                    .map_err(DispatchHalt::Writer)?;
                Ok(SettledAs::Failed)
            }
            Ok(output) => {
                self.settle_call_output(&token, &call_id, &output, CallOutcome::Settled, b"ok")
            }
            Err(ToolError::FailedWithOutput { reason, output }) => self.settle_call_output(
                &token,
                &call_id,
                &output,
                CallOutcome::Failed,
                &truncate_reason(&reason),
            ),
            Err(ToolError::Failed(report_bytes)) => {
                let reason = truncate_reason(&report_bytes);
                match self.writer.fail_call(&token, self.branch.clone(), &reason) {
                    Ok(_) => Ok(SettledAs::Failed),
                    Err(_) => Ok(SettledAs::Unknown),
                }
            }
            Err(ToolError::Unavailable(_)) => {
                match self
                    .writer
                    .fail_call(&token, self.branch.clone(), b"tool unavailable")
                {
                    Ok(_) => Ok(SettledAs::Failed),
                    Err(_) => Ok(SettledAs::Unknown),
                }
            }
        }
    }

    fn settle_call_output(
        &mut self,
        token: &corelib::segments::AdmittedCall,
        call_id: &CallId,
        output: &[u8],
        outcome: CallOutcome,
        reason: &[u8],
    ) -> Result<SettledAs, DispatchHalt> {
        let output_frame = self.output_frame(call_id, output)?;
        match self.writer.settle_output(token, &output_frame) {
            Ok(_) => {
                self.sync_parent();
                match self
                    .writer
                    .settle_terminal(token, self.branch.clone(), outcome, reason)
                {
                    Ok(_) if outcome == CallOutcome::Failed => Ok(SettledAs::Failed),
                    Ok(_) => Ok(SettledAs::Settled),
                    // Mirror the dispatch arm: Unknown exactly
                    // when the admission contract holds the
                    // call unknown; anything else is a loop bug
                    // (refused loop-built frame) and halts loud.
                    Err(_) if self.writer.unknown_calls().contains(call_id) => {
                        Ok(SettledAs::Unknown)
                    }
                    Err(error) => Err(DispatchHalt::Writer(error)),
                }
            }
            // Oversize is unreachable (pre-checked above); any
            // other failure ran the effect without a durable
            // output record: honestly unknown.
            Err(_) => Ok(SettledAs::Unknown),
        }
    }

    /// Cancellation with an admitted call in flight: flip to Unknown
    /// without journaling intent, then persist the Unknown terminal
    /// (EVE-17 pattern, in-process). Also stops the scripted stream.
    fn settle_cancelled(&mut self, call: &CallId) -> Result<SettledAs, DispatchHalt> {
        self.writer
            .abandon_unknown(call)
            .map_err(DispatchHalt::Writer)?;
        self.writer
            .settle_unknown(call, CANCEL_SETTLE_REASON.as_bytes())
            .map_err(DispatchHalt::Writer)?;
        self.sync_parent();
        self.provider.cancel();
        Ok(SettledAs::Unknown)
    }

    /// Next dense sequence, read live from the writer: the journal is
    /// the single source of truth, so internally-consumed sequences
    /// (core-built terminal frames) can never slip the loop's cursor.
    /// Nothing is consumed by peeking; a refused frame burns nothing.
    /// The next sequence the journal will accept.
    ///
    /// Read the *written* high water, not the durable one: a call's intent
    /// frame is appended and not yet synced when the output frame is built, so
    /// the durable mark still pointed at the frame before it and the output
    /// was handed a sequence the intent had already used. The writer refused
    /// it as a non-dense sequence, and an approval the operator had just
    /// granted died with `turn failed` instead of running the call.
    fn peek_sequence(&self) -> Result<Sequence, WriterError> {
        match self.written_high_water() {
            None => Ok(Sequence::FIRST),
            Some(high) => high.next().map_err(|_| {
                WriterError::Journal(corelib::journal::JournalError::SequenceExhausted)
            }),
        }
    }

    fn written_high_water(&self) -> Option<Sequence> {
        self.writer
            .written_high_water()
            .or_else(|| self.writer.high_water())
    }

    /// Re-chains ancestry after a successful journal mutation.
    fn sync_parent(&mut self) {
        self.parent = self.written_high_water();
    }

    /// Appends one envelope frame with dense loop-tracked sequencing.
    fn append_frame(
        &mut self,
        kind: EventKind,
        call: Option<CallId>,
        payload: Vec<u8>,
    ) -> Result<(), WriterError> {
        let sequence = self.peek_sequence()?;
        let event = EventEnvelope {
            session: self.session.clone(),
            branch: self.branch.clone(),
            sequence,
            parent: self.parent,
            kind,
            call,
            plugin: None,
            schema: SchemaVersion::V0,
            payload,
        };
        let raw = encode_envelope(&event).into_bytes();
        self.writer.append(&raw)?;
        self.sync_parent();
        Ok(())
    }

    /// Records the resolved physical provider, not credentials or request data.
    pub fn append_turn_provider(&mut self, provider: &str, model: &str) -> Result<(), WriterError> {
        let payload = format!(
            r#"{{"provider":"{}","model":"{}"}}"#,
            esc(provider),
            esc(model)
        );
        if payload.len() > 4096 {
            return Err(WriterError::InvalidMetadata);
        }
        self.append_custom(TURN_PROVIDER_SCHEMA, payload.into_bytes())?;
        self.writer.commit()?;
        Ok(())
    }

    /// Records an edit receipt after the tool outcome is durable.
    pub fn append_edit_receipt(&mut self, payload: &[u8]) -> Result<(), WriterError> {
        if payload.len() > 64 * 1024 {
            return Err(WriterError::InvalidMetadata);
        }
        self.append_custom(EDIT_RECEIPT_SCHEMA, payload.to_vec())?;
        self.writer.commit()?;
        Ok(())
    }

    /// Journals a host-side note (the user's submitted line) as a
    /// loop-owned `Custom` frame under [`USER_NOTE_SCHEMA`]. Notes are
    /// transcript facts journaled before the turn they prompt, so
    /// replay orders user-before-assistant. Journal-first: callers
    /// abort the submit when this fails rather than painting lines
    /// the journal cannot prove.
    pub fn append_note(&mut self, payload: &[u8]) -> Result<(), WriterError> {
        self.append_custom(USER_NOTE_SCHEMA, payload.to_vec())
            .map(|_| ())
    }

    /// Journals a message that arrived from outside the session — a
    /// supervisor's steer, carried in the session's inbox.
    ///
    /// The note carries the message's **token** as well as its text:
    /// the token is the receipt. A session that restarts reads the
    /// journal, learns which tokens it has already delivered, and does
    /// not deliver them twice — while a message that was never
    /// delivered is still owed, because nothing in the journal says
    /// otherwise.
    ///
    /// The payload is the schema, the token, and then the text: the
    /// token has no newline in it, so the text is the rest of the
    /// frame.
    pub fn append_steer_note(&mut self, token: &str, text: &str) -> Result<(), WriterError> {
        let payload = format!("{token}\n{text}");
        self.append_custom(STEER_NOTE_SCHEMA, payload.into_bytes())
            .map(|_| ())
    }

    /// Journals the receipt of a command a supervisor ran in this
    /// session.
    ///
    /// The receipt is the command's token, the outcome (`ran` or
    /// `refused`) and the command line. The command inbox says what was
    /// asked for; this says what was run — and a session that restarts
    /// reads it and does not run the same command a second time.
    pub fn append_command_note(
        &mut self,
        token: &str,
        outcome: &str,
        line: &str,
    ) -> Result<(), WriterError> {
        let payload = format!("{token}\n{outcome}\n{line}");
        self.append_custom(CMD_NOTE_SCHEMA, payload.into_bytes())
            .map(|_| ())
    }

    /// Journals one run fact: a settled call, or an approval verdict.
    ///
    /// The fact is written as a `Custom` frame under
    /// [`RUN_FACT_SCHEMA`], so it adds to the record without touching
    /// the frozen call-frame layout. A call fact carries the call's
    /// durable id, so the replay can join it to the call frames that
    /// already say what ran; an approval fact has no call id, because
    /// an approval is about a tool, not about one invocation.
    ///
    /// A fact the journal refuses to take is an error the caller sees:
    /// a run whose facts cannot be recorded cannot be reported, and
    /// the report is part of what the run promised.
    pub fn append_run_fact(&mut self, fact: &RunFact) -> Result<(), WriterError> {
        let payload = fact
            .encode()
            .map_err(|_reason| WriterError::InvalidMetadata)?;
        let call = match fact {
            RunFact::Call { call, .. } => {
                Some(CallId::new(call.as_str()).map_err(|_| WriterError::InvalidMetadata)?)
            }
            RunFact::Approval { .. } => None,
        };
        let mut tagged = RUN_FACT_SCHEMA.as_bytes().to_vec();
        tagged.push(b'\n');
        tagged.extend_from_slice(payload.as_bytes());
        let sequence = self.peek_sequence()?;
        let event = EventEnvelope {
            session: self.session.clone(),
            branch: self.branch.clone(),
            sequence,
            parent: self.parent,
            kind: EventKind::Custom,
            call,
            plugin: Some(PluginId::new(LOOP_PLUGIN).expect("loop plugin id is valid")),
            schema: SchemaVersion::V0,
            payload: tagged,
        };
        let raw = encode_envelope(&event).into_bytes();
        self.writer.append(&raw)?;
        self.sync_parent();
        Ok(())
    }

    /// Journals one versioned session-phase fact and commits it before
    /// returning, so a separate `wisp events --follow` reader can observe
    /// the transition while the run is still in progress.
    pub fn append_session_phase(&mut self, phase: SessionPhase) -> Result<(), WriterError> {
        self.append_custom(SESSION_PHASE_SCHEMA, phase.encode_payload())?;
        self.writer.commit()?;
        Ok(())
    }

    /// Journals one sandbox lifecycle fact and commits it before
    /// returning, so the auditable lifecycle record survives crashes and
    /// stays in order.
    pub fn append_sandbox_lifecycle(&mut self, payload: &[u8]) -> Result<(), WriterError> {
        if payload.len() > MAX_SANDBOX_LIFECYCLE_BYTES {
            return Err(WriterError::InvalidMetadata);
        }
        self.append_custom(SANDBOX_LIFECYCLE_SCHEMA, payload.to_vec())?;
        self.writer.commit()?;
        Ok(())
    }

    /// Journals an in-place context clear and commits it before
    /// returning, so the next turn that opens this journal reads the
    /// marker. The payload is empty: the record is the boundary, and
    /// the journal keeps every frame before it.
    pub fn append_context_clear(&mut self) -> Result<Sequence, WriterError> {
        let sequence = self.append_custom(CLEAR_SCHEMA, Vec::new())?;
        self.writer.commit()?;
        Ok(sequence)
    }

    /// Commits spend admission before a request or settlement after usage.
    pub fn append_spend_attempt(&mut self, attempt: SpendAttempt) -> Result<(), WriterError> {
        self.append_custom(SPEND_ATTEMPT_SCHEMA, attempt.body().to_vec())?;
        self.writer.commit()?;
        Ok(())
    }

    /// Commits a strict spend reservation transition.
    pub fn append_spend_reservation(
        &mut self,
        reservation: SpendReservation,
    ) -> Result<(), WriterError> {
        self.append_custom(SPEND_RESERVATION_SCHEMA, reservation.body().into_bytes())?;
        self.writer.commit()?;
        Ok(())
    }

    /// Commits a strict paid-reservation transition: the recorded
    /// tariff snapshot and request ceiling before dispatch, or the
    /// snapshot-priced settlement after usage.
    pub fn append_paid_reservation(
        &mut self,
        record: PaidReservationRecord,
    ) -> Result<(), WriterError> {
        let payload = record.encode();
        if payload.len() > MAX_PAID_RESERVATION_BYTES {
            return Err(WriterError::InvalidMetadata);
        }
        self.append_custom(PAID_RESERVATION_SCHEMA, payload.into_bytes())?;
        self.writer.commit()?;
        Ok(())
    }

    /// Journals one provider failure and commits it before returning.
    ///
    /// The raw payload is kept here so the transcript never has to
    /// carry it: the human line is the chat reading, and this fact is
    /// the durable one an `wisp events --follow` reader or a replay
    /// reconstructs the expand-chord detail from.
    pub fn append_provider_failure(
        &mut self,
        failure: &ProviderFailure,
    ) -> Result<(), WriterError> {
        self.append_custom(PROVIDER_FAILURE_SCHEMA, failure.encode().into_bytes())?;
        self.writer.commit()?;
        Ok(())
    }

    /// Journals one image attachment and commits it before returning.
    ///
    /// The fact references the stored asset; the bytes live in the
    /// session's assets directory, which resume, replay and export
    /// read beside the journal. A replay reconstructs the image row
    /// from this fact, so a resumed session draws exactly what the
    /// live one drew.
    pub fn append_image_attached(&mut self, attached: &ImageAttached) -> Result<(), WriterError> {
        self.append_custom(IMAGE_ATTACHED_SCHEMA, attached.encode().into_bytes())?;
        self.writer.commit()?;
        Ok(())
    }

    /// Journals the usage of a round that produced no answer.
    ///
    /// A refused or blocked answer is still BILLED: the provider
    /// charges for the prompt it read and whatever it generated before
    /// the filter fired. The normal path journals usage as a
    /// `ProviderEvent::Usage` inside a running turn, and a refused turn
    /// never reaches it — the error aborts the round — so without this
    /// entry those tokens are invisible and cost reporting under-counts
    /// every refusal.
    ///
    /// This is usage, not a provider failure: it writes one
    /// `EventKind::Usage` frame and nothing else, so the run's health,
    /// its turn accounting, and its outcome are unchanged.
    pub fn append_refused_usage(&mut self, record: &CallUsage) -> Result<(), WriterError> {
        self.append_usage(record)
    }

    /// Journals one billed usage record outside any turn: a refusal's
    /// prompt, an incomplete round's unknown spend, a fork summary's
    /// call. One `EventKind::Usage` frame and nothing else, so the
    /// run's health, its turn accounting, and its outcome are unchanged
    /// — but the spend evidence is not lost. Committed immediately so
    /// the frame survives a process that exits before another turn.
    pub fn append_usage(&mut self, record: &CallUsage) -> Result<(), WriterError> {
        let payload = record.encode().into_bytes();
        self.append_frame(EventKind::Usage, None, payload)?;
        self.writer.commit()?;
        Ok(())
    }

    /// The marker of the turn this session is on: the leaf.
    ///
    /// `None` before the first turn is written, and after a fork until
    /// the fork's next turn lands.
    pub fn leaf(&self) -> Option<Sequence> {
        self.leaf
    }

    /// The marker the **next** turn descends from.
    ///
    /// That is the leaf, unless a fork is pending: a fork moves the
    /// session's tip to an earlier marker, and the next turn continues
    /// from there.
    pub fn current(&self) -> Option<Sequence> {
        self.pending_parent.or(self.leaf)
    }

    /// The turn markers of this journal, in journal order.
    ///
    /// A read-only walk: the journal is not touched, and a frame that
    /// is not a turn marker is not a marker.
    pub fn turn_markers(&mut self) -> Result<Vec<TurnMarker>, WriterError> {
        let mut markers = Vec::new();
        self.writer.replay(|item| {
            if let ReplayItem::Record(record) = item {
                let event = record.event();
                if event.kind == EventKind::Custom {
                    if let Some(marker) = TurnMarker::parse(&event.payload, event.sequence) {
                        markers.push(marker);
                    }
                }
            }
            true
        })?;
        Ok(markers)
    }

    /// Moves the leaf: the next turn descends from `marker` rather than
    /// from the turn the session is on.
    ///
    /// The journal is not rewritten. The path the session leaves stays
    /// in the journal with its own turns — a branch keeps the abandoned
    /// path rather than replacing it — and the caller is expected to
    /// write down what that path was doing before the fork's next turn
    /// (see [`append_abandoned_summary`]).
    ///
    /// A marker that is not a turn marker of this journal is refused: a
    /// fork from a frame that is not a turn would put the branch
    /// somewhere the tree cannot describe.
    pub fn fork_from(&mut self, marker: Sequence) -> Result<(), ForkError> {
        let mut found = false;
        self.writer.replay(|item| {
            if let ReplayItem::Record(record) = item {
                let event = record.event();
                if event.sequence == marker
                    && event.kind == EventKind::Custom
                    && is_turn_marker(&event.payload)
                {
                    found = true;
                    return false;
                }
            }
            true
        })?;
        if !found {
            return Err(ForkError::NotATurn(marker));
        }
        self.pending_parent = Some(marker);
        Ok(())
    }

    /// Selects the named agent for subsequent turns, or clears the
    /// selection: every turn marker from now on carries the name
    /// until it clears. Session memory — a reopened loop starts
    /// unselected, and the operator reselects.
    pub fn set_agent(&mut self, agent: Option<String>) {
        self.set_agent_profile(agent, None);
    }

    /// Applies an exact tool allowlist for the selected agent and records it
    /// with subsequent turn markers. Existing policy restrictions still apply.
    pub fn set_agent_profile(&mut self, agent: Option<String>, tools: Option<BTreeSet<String>>) {
        self.gate.set_tool_allowlist(agent.as_ref().and(tools));
        self.current_agent = agent;
    }

    /// Writes down what an abandoned branch was doing.
    ///
    /// The payload is a header line naming the turns the summary
    /// covers, then the summary itself. The summary is the branch's
    /// own record: the journal keeps the abandoned turns, and this is
    /// what says what they were for — without re-reading them.
    ///
    /// The header names the turns, so a reader knows what is being
    /// described and not only that something was.
    pub fn append_abandoned_summary(
        &mut self,
        turns: &str,
        summary: &[u8],
    ) -> Result<(), WriterError> {
        let mut payload = turns.as_bytes().to_vec();
        payload.push(b'\n');
        payload.extend_from_slice(summary);
        self.append_custom(ABANDONED_SCHEMA, payload)?;
        // The summary is committed on its own: a fork is a deliberate
        // act, and a summary that only reached the disk with the next
        // turn would be lost if the operator closed the session here.
        self.writer.commit()?;
        Ok(())
    }

    /// Appends and commits one parked `tool/sleep` timer fact. The
    /// commit is its own: the park must be durable before the wait
    /// begins, or a process death during the wait would lose it.
    pub fn append_sleep_park(&mut self, payload: &[u8]) -> Result<Sequence, WriterError> {
        let sequence = self.append_custom(SLEEP_PARK_SCHEMA, payload.to_vec())?;
        self.writer.commit()?;
        Ok(sequence)
    }

    /// Appends and commits one settled `tool/sleep` park fact.
    pub fn append_sleep_settle(&mut self, payload: &[u8]) -> Result<Sequence, WriterError> {
        let sequence = self.append_custom(SLEEP_SETTLE_SCHEMA, payload.to_vec())?;
        self.writer.commit()?;
        Ok(sequence)
    }

    /// Appends and commits one started `tool/code` script fact. The
    /// commit is its own: the start must be durable before the first
    /// step dispatches.
    pub fn append_code_start(&mut self, payload: &[u8]) -> Result<Sequence, WriterError> {
        let sequence = self.append_custom(CODE_START_SCHEMA, payload.to_vec())?;
        self.writer.commit()?;
        Ok(sequence)
    }

    /// Appends and commits one finished `tool/code` script fact.
    pub fn append_code_terminal(&mut self, payload: &[u8]) -> Result<Sequence, WriterError> {
        let sequence = self.append_custom(CODE_TERMINAL_SCHEMA, payload.to_vec())?;
        self.writer.commit()?;
        Ok(sequence)
    }

    /// Appends and commits one dynamic-capability resolution decision fact.
    pub fn append_dynamic_resolution(&mut self, payload: &[u8]) -> Result<Sequence, WriterError> {
        if payload.len() > 4096 {
            return Err(WriterError::InvalidMetadata);
        }
        let sequence = self.append_custom(DYNAMIC_RESOLUTION_SCHEMA, payload.to_vec())?;
        self.writer.commit()?;
        Ok(sequence)
    }

    /// Appends and commits one durable session-state slot fact. The
    /// commit is its own: the journal is the source of truth for the
    /// slot value, so the fact must land before the session treats the
    /// mutation as settled.
    pub fn append_state_set(&mut self, payload: &[u8]) -> Result<Sequence, WriterError> {
        if payload.len() > MAX_STATE_SET_BYTES {
            return Err(WriterError::InvalidMetadata);
        }
        let sequence = self.append_custom(STATE_SET_SCHEMA, payload.to_vec())?;
        self.writer.commit()?;
        Ok(sequence)
    }

    fn append_custom(&mut self, schema: &str, payload: Vec<u8>) -> Result<Sequence, WriterError> {
        let mut tagged = schema.as_bytes().to_vec();
        tagged.push(b'\n');
        tagged.extend_from_slice(&payload);
        let sequence = self.peek_sequence()?;
        let event = EventEnvelope {
            session: self.session.clone(),
            branch: self.branch.clone(),
            sequence,
            parent: self.parent,
            kind: EventKind::Custom,
            call: None,
            plugin: Some(PluginId::new(LOOP_PLUGIN).expect("loop plugin id is valid")),
            schema: SchemaVersion::V0,
            payload: tagged,
        };
        let raw = encode_envelope(&event).into_bytes();
        self.writer.append(&raw)?;
        self.sync_parent();
        Ok(sequence)
    }

    fn intent_frame(
        &self,
        call: &CallId,
        tool: &str,
        args: &[u8],
    ) -> Result<Vec<u8>, DispatchHalt> {
        let sequence = self.peek_sequence().map_err(DispatchHalt::Writer)?;
        // The admission carries the call's arguments after the tool
        // name, on the second line, bounded like a run fact: a replayed
        // row names what the call acted on from the moment it appears,
        // as the live row does, even for a call that never settles. Old
        // journals carry the name alone; the replay reads the second
        // line only when it is there.
        let payload = format!(
            "tool={tool}\n{}",
            bound_fact_text(&String::from_utf8_lossy(args), RUN_FACT_TEXT_BUDGET)
        );
        let event = EventEnvelope {
            session: self.session.clone(),
            branch: self.branch.clone(),
            sequence,
            parent: self.parent,
            kind: EventKind::CallAdmitted,
            call: Some(call.clone()),
            plugin: None,
            schema: SchemaVersion::V0,
            payload: payload.into_bytes(),
        };
        Ok(encode_envelope(&event).into_bytes())
    }

    fn output_frame(&self, call: &CallId, output: &[u8]) -> Result<Vec<u8>, DispatchHalt> {
        let sequence = self.peek_sequence().map_err(DispatchHalt::Writer)?;
        let event = EventEnvelope {
            session: self.session.clone(),
            branch: self.branch.clone(),
            sequence,
            parent: self.parent,
            kind: EventKind::Message,
            call: Some(call.clone()),
            plugin: None,
            schema: SchemaVersion::V0,
            payload: output.to_vec(),
        };
        Ok(encode_envelope(&event).into_bytes())
    }
}

/// Counts durable `eve/loop-turn-v0` markers via a read-only replay, and
/// finds the newest one. Crash tails contribute no marker, so numbering
/// resumes exactly, and the leaf resumes where the journal left it.
fn scan_turn_markers(
    writer: &mut LockedSegmentWriter,
) -> Result<(u32, Option<Sequence>), WriterError> {
    let mut count: u32 = 0;
    let mut last: Option<Sequence> = None;
    writer.replay(|item| {
        if let ReplayItem::Record(record) = item {
            let event = record.event();
            if event.kind == EventKind::Custom && is_turn_marker(&event.payload) {
                count = count.saturating_add(1);
                last = Some(event.sequence);
            }
        }
        true
    })?;
    Ok((count, last))
}

/// Highest covered sequence from a summary payload, or `None` when the
/// header does not parse: a malformed summary never fails the scan, it
/// just cannot suppress re-coverage (still honest — the journal is
/// intact either way).
fn parse_compact_last(payload: &[u8]) -> Option<Sequence> {
    let body = payload
        .strip_prefix(COMPACTION_SCHEMA.as_bytes())?
        .strip_prefix(b"\n")?;
    let header = body.split(|b| *b == b'\n').next()?;
    let text = core::str::from_utf8(header).ok()?;
    for field in text.split(' ') {
        if let Some(value) = field.strip_prefix("last=") {
            let last = value.parse::<u64>().ok()?;
            return Sequence::new(last).ok();
        }
    }
    None
}

/// The kind a summary payload carries.
///
/// A header with no kind is a ledger: the word did not exist before
/// accounts did, and a summary that predates the distinction covered
/// its history with a count and nothing else.
fn parse_compact_kind(payload: &[u8]) -> SummaryKind {
    let Some(body) = payload
        .strip_prefix(COMPACTION_SCHEMA.as_bytes())
        .and_then(|body| body.strip_prefix(b"\n"))
    else {
        return SummaryKind::Ledger;
    };
    let header = body.split(|byte| *byte == b'\n').next().unwrap_or_default();
    core::str::from_utf8(header)
        .ok()
        .and_then(|text| {
            text.split(' ')
                .find_map(|field| field.strip_prefix("kind="))
                .map(SummaryKind::from_word)
        })
        .unwrap_or(SummaryKind::Ledger)
}

/// The summary text of a summary payload — everything after the header
/// line. `None` when the payload has no summary body: a header with no
/// body is a coverage claim with nothing behind it, and a policy that
/// carries accounts forward must not mistake it for one.
fn parse_compact_summary(payload: &[u8]) -> Option<&[u8]> {
    let body = payload
        .strip_prefix(COMPACTION_SCHEMA.as_bytes())?
        .strip_prefix(b"\n")?;
    let at = body.iter().position(|byte| *byte == b'\n')?;
    Some(&body[at + 1..])
}

/// Turn-marker payloads are `"<schema>\nturn=<N> outcome=<word> parent=<p>"`.
fn is_turn_marker(payload: &[u8]) -> bool {
    TurnMarker::parse(payload, Sequence::FIRST).is_some()
}

/// The parent word a marker carries: a journal sequence, or `root` for a
/// turn that descends from nothing.
fn parent_word(parent: Option<Sequence>) -> String {
    match parent {
        Some(sequence) => sequence.get().to_string(),
        None => "root".to_string(),
    }
}

/// Whether a name may ride a turn marker: short, lowercase,
/// spaceless — so the field survives the marker's word-split
/// parse and the 128-byte cap with room to spare however long
/// the turn and sequence numbers grow.
fn is_agent_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-' || byte == b'_'
        })
}

/// Per-call settlement standing for the run report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettledAs {
    Settled,
    Failed,
    Denied,
    Unknown,
    /// Cancelled before admission: nothing journaled, no counter moves.
    Skipped,
}

/// Run-halting dispatch failures. Anything else is a per-call standing.
#[derive(Debug)]
enum DispatchHalt {
    Quota,
    Writer(WriterError),
}

/// Terminal reasons are bounded (EVE-12); tool reports are truncated
/// to fit rather than failing the failure record.
fn truncate_reason(report: &[u8]) -> Vec<u8> {
    const MAX_REASON: usize = 200;
    const ELLIPSIS: &[u8] = b"...";
    if report.len() <= MAX_REASON {
        return report.to_vec();
    }
    let mut out = report[..MAX_REASON - ELLIPSIS.len()].to_vec();
    out.extend_from_slice(ELLIPSIS);
    out
}

#[cfg(test)]
mod run_fact_bound_tests {
    use super::*;

    /// The escaped width must equal what [`esc`] actually emits. A
    /// hand-written table claimed two bytes for a backspace and a
    /// form feed while `esc` writes the six-byte `\u00xx` form, and
    /// then one byte for every multi-byte character while `esc`
    /// copies those through as their UTF-8 bytes; a fact bounded on
    /// the wrong width overflowed the cap and aborted the run.
    #[test]
    fn escaped_width_mirrors_esc_for_every_character() {
        // Every BMP character, and a stride through the astral planes:
        // the width has to count the multi-byte forms too.
        for code in 0u32..=0xffff {
            check_escaped_width(code);
        }
        for code in (0x1_0000u32..=0x10_ffff).step_by(37) {
            check_escaped_width(code);
        }
    }

    fn check_escaped_width(code: u32) {
        let Some(ch) = char::from_u32(code) else {
            return; // a surrogate is not a character
        };
        assert_eq!(
            escaped_width(ch),
            esc(&ch.to_string()).len(),
            "width mismatch for {code:#06x}"
        );
    }

    #[test]
    fn agent_tool_scope_fits_the_turn_marker_and_old_markers_still_parse() {
        let at = Sequence::new(u64::MAX).unwrap();
        let prior = Sequence::new(u64::MAX - 1).unwrap();
        let body = format!(
            "turn={} outcome=quota-halted parent={} agent={} scope={:x}",
            u32::MAX,
            prior.get(),
            "a".repeat(32),
            prior.get(),
        );
        assert!(body.len() <= MAX_TURN_MARKER_BYTES);
        let parse = |body: &str| {
            TurnMarker::parse(format!("{TURN_MARKER_SCHEMA}\n{body}").as_bytes(), at).unwrap()
        };
        assert_eq!(parse(&body).agent_tool_scope, Some(prior));
        for annotation in ["", " scope=+a", " scope=0", " scope=ffffffffffffffff"] {
            assert_eq!(
                parse(&format!(
                    "turn=1 outcome=completed agent=reviewer{annotation}"
                ))
                .agent_tool_scope,
                None,
            );
        }
        assert_eq!(
            parse("turn=1 outcome=completed scope=a").agent_tool_scope,
            None
        );
    }

    /// A turn marker carries its agent, and old markers still
    /// parse: the field is optional like the parent pointer, and a
    /// malformed annotation reads as unselected rather than voiding
    /// the turn — a bad annotation is not a bad marker.
    #[test]
    fn turn_markers_carry_an_optional_agent() {
        let at = Sequence::FIRST;
        let marked =
            format!("{TURN_MARKER_SCHEMA}\nturn=3 outcome=completed parent=root agent=reviewer");
        let parsed = TurnMarker::parse(marked.as_bytes(), at).expect("parses");
        assert_eq!(parsed.turn, 3);
        assert_eq!(parsed.agent.as_deref(), Some("reviewer"));
        let plain = format!("{TURN_MARKER_SCHEMA}\nturn=3 outcome=completed parent=root");
        let parsed = TurnMarker::parse(plain.as_bytes(), at).expect("parses");
        assert_eq!(parsed.agent, None, "journals before agents read unselected");
        let hostile =
            format!("{TURN_MARKER_SCHEMA}\nturn=3 outcome=completed parent=root agent=has\\ space");
        let parsed = TurnMarker::parse(hostile.as_bytes(), at).expect("still parses");
        assert_eq!(
            parsed.agent, None,
            "a malformed annotation voids the field, not the marker"
        );
        assert!(!is_agent_name(""), "empty names never ride");
        assert!(!is_agent_name("Has Caps"), "only the charset rides");
        assert!(is_agent_name("reviewer-2_x"), "the charset rides");
    }

    /// Whatever the provider sends, the malformed-call fact stays
    /// inside the cap: control bytes expand sixfold, so they are the
    /// worst case the bound has to survive.
    #[test]
    fn the_malformed_call_fact_always_fits_the_cap() {
        let hostile = "\u{8}\u{c}\u{1}\u{1f642}\u{e9}".repeat(4096);
        let fact = malformed_call_fact(&hostile, &hostile, hostile.as_bytes());
        assert!(
            fact.len() <= MAX_RUN_FACT_BYTES,
            "the fact is {} bytes, over the {MAX_RUN_FACT_BYTES}-byte cap",
            fact.len()
        );
        let parsed = RunFact::parse(&fact).expect("the fact parses back");
        assert!(matches!(parsed, RunFact::Call { .. }));
    }

    /// An image attachment round-trips through its fact: the
    /// encoded frame parses back to the same readings, and a frame
    /// with the wrong version or a missing field parses to nothing
    /// rather than a guess.
    #[test]
    fn image_attached_round_trips_and_refuses_foreign_frames() {
        let attached = ImageAttached {
            path: "pic.png".to_string(),
            stored: "assets/pic.png".to_string(),
            media: "image/png".to_string(),
            bytes_len: 1024,
            width: Some(800),
            height: Some(600),
        };
        let fact = attached.encode();
        assert_eq!(
            ImageAttached::parse(&fact),
            Some(attached.clone()),
            "the fact parses back"
        );
        let undimensioned = ImageAttached {
            width: None,
            height: None,
            ..attached.clone()
        };
        let fact = undimensioned.encode();
        assert_eq!(
            ImageAttached::parse(&fact),
            Some(undimensioned),
            "absent dimensions round-trip as null"
        );
        assert_eq!(
            ImageAttached::parse(&fact.replace("\"v\":1", "\"v\":2")),
            None,
            "a foreign version is not parsed"
        );
        assert_eq!(
            ImageAttached::parse("not a frame"),
            None,
            "a non-frame is not parsed"
        );
    }

    /// The fixed part of the fact — the template, the schema version,
    /// the status, the duration and the reason — fits the share of
    /// the cap the free-text fields leave it.
    #[test]
    fn the_fixed_part_of_the_fact_fits_its_share_of_the_cap() {
        let fact = RunFact::Call {
            call: String::new(),
            tool: String::new(),
            subject: String::new(),
            arguments: String::new(),
            status: "failed".to_string(),
            took_ms: 0,
            reason: "malformed call id".to_string(),
        };
        let line = fact.encode().expect("the empty fact encodes");
        assert!(
            line.len() <= RUN_FACT_FIXED_BYTES,
            "the fixed part is {} bytes, over its {RUN_FACT_FIXED_BYTES}-byte share",
            line.len()
        );
    }
}
