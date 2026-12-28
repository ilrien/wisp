//! Journaled subagent handoffs (EVE-63).
//!
//! A parent owns [`HandoffCoordinator`].  Spawning a child writes the
//! request before execution, opens a different child session, and gives the
//! runner only a bounded [`FreshContext`].  The runner is an event stream, so
//! the coordinator can enforce output, turn, tool-call, and event limits
//! before accepting a result.  Review receives a separate
//! [`FreshReviewContext`]; parent history and the child's private journal are
//! deliberately not part of that type.
//!
//! The coordinator is an orchestration contract, not a process sandbox.  A
//! host chooses the [`ChildSpawner`] implementation and should put the
//! runner in the same sandbox/trust class as any other tool execution.

use corelib::quota::QuotaConfig;
use corelib::segments::{LockedSegmentWriter, SegmentConfig};
use corelib::writer::{WriteMode, WriterError};
use corelib::{
    encode_envelope, BranchId, EventEnvelope, EventKind, PluginId, SchemaVersion, Sequence,
    SessionId,
};
use pluginapi::approval::{ParamField, ParamKind, ParamSchema, ToolDescriptor};
use pluginapi::registry::{Contribution, ContributionKind, PluginManifest};
use std::collections::BTreeMap;
use std::path::Path;

/// Custom-envelope schema for all durable handoff facts.
pub const HANDOFF_SCHEMA: &str = "eve/subagent-handoff-v0";
/// Provenance stamped on handoff envelopes.
pub const PLUGIN_ID: &str = "eve-subagents";
/// Host-visible methods represented by this orchestration capability.
pub const METHODS: [&str; 2] = ["subagent/spawn", "subagent/review"];
/// Maximum task/context input accepted by one handoff.
pub const MAX_INPUT_BYTES: usize = 64 * 1024;
/// Maximum review prompt accepted by one handoff.
pub const MAX_REVIEW_PROMPT_BYTES: usize = 16 * 1024;
/// Maximum combined child output and terminal summary retained in a
/// completion record. Hex encoding leaves room under [`MAX_RECORD_BYTES`].
pub const MAX_OUTPUT_BYTES: usize = 96 * 1024;
/// Maximum review decision bytes retained by one handoff.
pub const MAX_REVIEW_BYTES: usize = 96 * 1024;
/// Maximum reason stored for a failed child or review.
pub const MAX_REASON_BYTES: usize = 512;
/// Maximum encoded custom record. The default budgets are substantially
/// smaller; this cap prevents a caller-selected budget from making one
/// journal fact unbounded.
pub const MAX_RECORD_BYTES: usize = 256 * 1024;
/// Maximum child turns one handoff may allow. The settle loop counts
/// turns until the budget is exceeded, so an uncapped bound lets a
/// caller-selected `u32::MAX` stand in for "unbounded"; the cap sits
/// two orders of magnitude above the default of 8.
pub const MAX_TURNS: u32 = 1024;
/// Maximum child tool calls one handoff may allow, for the same
/// reason: counted, not byte-bounded, so the cap must exist. Well
/// above the default of 16.
pub const MAX_TOOL_CALLS: u32 = 8192;
/// Maximum child stream events one handoff may allow. Each loop
/// iteration pulls one runtime event, so this cap is the direct bound
/// on the settle loop; far above the default of 128, far below
/// `u32::MAX`.
pub const MAX_EVENTS: u32 = 1_048_576;
/// Maximum fan-out nesting depth stamped on a spawn record. A
/// session-run fan-out stamps depth 1; a fan-out run by a depth-4
/// session is refused, so worker-spawning can never recurse
/// without bound even once workers gain session commands. The cap
/// is parent-enforced via the `ChildStarted` record the parent writes
/// into the child session's handoff journal before the child starts:
/// the child reads its depth from that record, not from a variable in
/// its own environment, so a worker that can start any process can
/// clear its own env but cannot rewrite the stamp its parent wrote.
pub const MAX_HANDOFF_DEPTH: u32 = 4;

/// Default segment/quota settings for a handoff journal. Hosts may provide a
/// stricter quota when the parent session has a finite storage budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JournalConfig {
    /// Maximum bytes in one journal segment.
    pub max_segment_bytes: u64,
    /// All-files quota for the journal root.
    pub quota_bytes: u64,
}

impl Default for JournalConfig {
    fn default() -> Self {
        Self {
            max_segment_bytes: 1 << 20,
            quota_bytes: u64::MAX,
        }
    }
}

impl JournalConfig {
    fn segment(self) -> SegmentConfig {
        SegmentConfig {
            max_segment_bytes: self.max_segment_bytes,
        }
    }

    fn quota(self) -> QuotaConfig {
        QuotaConfig {
            budget_bytes: self.quota_bytes,
        }
    }
}

/// Bounds applied independently to one child handoff.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HandoffBudget {
    /// Combined task and supplied context bytes.
    pub max_input_bytes: u32,
    /// Bytes emitted by `Output` events plus the completion summary.
    pub max_output_bytes: u32,
    /// Number of completed child turns.
    pub max_turns: u32,
    /// Number of child tool-call events.
    pub max_tool_calls: u32,
    /// Number of child stream events, including the terminal event.
    pub max_events: u32,
    /// Maximum review summary bytes.
    pub max_review_bytes: u32,
}

impl Default for HandoffBudget {
    fn default() -> Self {
        Self {
            max_input_bytes: 64 * 1024,
            max_output_bytes: 16 * 1024,
            max_turns: 8,
            max_tool_calls: 16,
            max_events: 128,
            max_review_bytes: 8 * 1024,
        }
    }
}

impl HandoffBudget {
    fn validate(self) -> Result<Self, HandoffError> {
        if self.max_input_bytes == 0 || self.max_events == 0 {
            return Err(HandoffError::Invalid(
                "input and event bounds must be non-zero",
            ));
        }
        if usize::try_from(self.max_input_bytes).unwrap_or(usize::MAX) > MAX_INPUT_BYTES {
            return Err(HandoffError::Invalid("input bound exceeds handoff cap"));
        }
        if usize::try_from(self.max_output_bytes).unwrap_or(usize::MAX) > MAX_OUTPUT_BYTES {
            return Err(HandoffError::Invalid("output bound exceeds handoff cap"));
        }
        if usize::try_from(self.max_review_bytes).unwrap_or(usize::MAX) > MAX_REVIEW_BYTES {
            return Err(HandoffError::Invalid("review bound exceeds handoff cap"));
        }
        if self.max_turns > MAX_TURNS {
            return Err(HandoffError::Invalid("turn bound exceeds handoff cap"));
        }
        if self.max_tool_calls > MAX_TOOL_CALLS {
            return Err(HandoffError::Invalid("tool-call bound exceeds handoff cap"));
        }
        if self.max_events > MAX_EVENTS {
            return Err(HandoffError::Invalid("event bound exceeds handoff cap"));
        }
        Ok(self)
    }
}

/// Request written to the parent before a child is opened.
///
/// The request carries no depth: the coordinator stamps
/// `parent_depth + 1` itself, because the caller's arithmetic is
/// exactly what would restart nesting if it forgot the `+ 1`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffRequest {
    /// New durable identity for the child session.
    pub child_session: SessionId,
    /// Branch used by the child journal.
    pub child_branch: BranchId,
    /// The child task. It is the only task instruction in the fresh context.
    pub task: Vec<u8>,
    /// Optional bounded facts supplied explicitly by the parent.
    pub context: Vec<u8>,
    /// Prompt used later by the independent reviewer.
    pub review_prompt: Vec<u8>,
    /// Child/reviewer bounds.
    pub budget: HandoffBudget,
}

impl HandoffRequest {
    /// Validates identity separation and all byte budgets without touching a
    /// journal or invoking a runner.
    pub fn validate(&self, parent: &SessionId) -> Result<(), HandoffError> {
        if &self.child_session == parent {
            return Err(HandoffError::Invalid(
                "child must have a fresh session identity",
            ));
        }
        self.budget.validate()?;
        let input = self
            .task
            .len()
            .checked_add(self.context.len())
            .ok_or(HandoffError::Invalid("input length overflow"))?;
        if input > usize::try_from(self.budget.max_input_bytes).unwrap_or(usize::MAX) {
            return Err(HandoffError::BudgetExceeded {
                what: "input",
                used: input as u64,
                limit: u64::from(self.budget.max_input_bytes),
            });
        }
        if input > MAX_INPUT_BYTES {
            return Err(HandoffError::Invalid("input exceeds handoff cap"));
        }
        if self.review_prompt.len() > MAX_REVIEW_PROMPT_BYTES {
            return Err(HandoffError::Invalid("review prompt exceeds handoff cap"));
        }
        Ok(())
    }
}

/// Context passed to a newly spawned child. There is no parent journal,
/// parent transcript, or ambient context field in this type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FreshContext {
    /// Explicit task bytes from [`HandoffRequest`].
    pub task: Vec<u8>,
    /// Explicit bounded context bytes from [`HandoffRequest`].
    pub context: Vec<u8>,
}

/// Context passed to a fresh reviewer. The reviewer sees the child result and
/// the explicit review prompt, but never receives a coordinator or journal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FreshReviewContext {
    /// Child being reviewed.
    pub child_session: SessionId,
    /// Original child task, for criteria alignment.
    pub task: Vec<u8>,
    /// Child output collected under its output bound.
    pub output: Vec<u8>,
    /// Child's bounded terminal summary.
    pub summary: Vec<u8>,
    /// Explicit review instruction.
    pub prompt: Vec<u8>,
}

/// Events emitted by a child runtime. The coordinator owns all counters;
/// runners cannot extend a bound by reporting a fabricated final count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChildEvent {
    /// Append bytes to the bounded child output.
    Output(Vec<u8>),
    /// Mark one completed child turn.
    TurnComplete,
    /// Mark one tool call requested by the child.
    ToolCall,
    /// Finish successfully with a bounded summary.
    Complete { summary: Vec<u8> },
}

/// Error returned by a child runtime before it produces a completion event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChildError {
    /// Bounded human-readable reason; it is also journaled on failure.
    pub reason: String,
}

impl ChildError {
    /// Creates a runtime error. Journal serialization truncates it to the
    /// documented reason cap.
    pub fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }
}

/// Produces one fresh child stream for a handoff.
pub trait ChildSpawner {
    /// The caller receives only the explicit fresh context and budget.
    fn spawn(
        &mut self,
        context: FreshContext,
        budget: HandoffBudget,
    ) -> Result<Box<dyn ChildRuntime>, ChildError>;
}

/// Pull-based child runtime. Pulling is deliberate: the coordinator checks
/// every event before retaining bytes or accepting counters.
pub trait ChildRuntime {
    /// Returns the next bounded event; a runtime error is terminal.
    fn next_event(&mut self) -> Result<ChildEvent, ChildError>;
}

/// A successful, bounded child result retained for review.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChildResult {
    /// Child identity.
    pub child_session: SessionId,
    /// Original task, copied for a fresh reviewer.
    pub task: Vec<u8>,
    /// Collected output.
    pub output: Vec<u8>,
    /// Terminal summary.
    pub summary: Vec<u8>,
    /// Counted completed turns.
    pub turns: u32,
    /// Counted tool calls.
    pub tool_calls: u32,
    /// Counted stream events.
    pub events: u32,
    /// Prompt reserved for review.
    pub review_prompt: Vec<u8>,
    /// Same bounds used by spawn; review uses `max_review_bytes`.
    pub budget: HandoffBudget,
}

/// Reviewer decision returned from a fresh review context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewDecision {
    /// Whether the reviewer accepts the child result.
    pub approved: bool,
    /// Bounded review rationale.
    pub summary: Vec<u8>,
}

/// Independent review implementation. Hosts should construct a fresh
/// reviewer instance per call; the context itself contains no prior state.
pub trait FreshReviewer {
    /// Reviews only the supplied fresh context.
    fn review(&mut self, context: FreshReviewContext) -> Result<ReviewDecision, ChildError>;
}

/// Durable lifecycle record written to a parent or child journal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandoffRecord {
    /// Parent accepted and durably recorded a child request.
    Spawned {
        child_session: SessionId,
        task: Vec<u8>,
        context: Vec<u8>,
        budget: HandoffBudget,
        /// Nesting depth of the child (1 = spawned by a session).
        /// Records written before depth stamping decode as 0.
        depth: u32,
    },
    /// Child journal opened with the parent's identity as provenance.
    ChildStarted {
        child_session: SessionId,
        parent_session: SessionId,
        /// Nesting depth the parent stamped on this child
        /// (matches the `Spawned` `depth` for the same child;
        /// the child reads this back to learn its own depth
        /// without trusting its own environment).
        depth: u32,
    },
    /// Child produced a bounded terminal result.
    ChildCompleted {
        child_session: SessionId,
        output: Vec<u8>,
        summary: Vec<u8>,
        turns: u32,
        tool_calls: u32,
        events: u32,
    },
    /// Spawn/child/review failed after its preceding lifecycle fact.
    Failed {
        child_session: SessionId,
        stage: FailureStage,
        reason: String,
    },
    /// Parent began a review with the explicit prompt.
    ReviewStarted {
        child_session: SessionId,
        prompt: Vec<u8>,
    },
    /// Parent durably recorded the review decision.
    ReviewCompleted {
        child_session: SessionId,
        approved: bool,
        summary: Vec<u8>,
    },
}

/// Lifecycle stage attached to a failed handoff record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureStage {
    Spawn,
    Child,
    Review,
}

impl FailureStage {
    fn word(self) -> &'static str {
        match self {
            Self::Spawn => "spawn",
            Self::Child => "child",
            Self::Review => "review",
        }
    }

    fn parse(word: &str) -> Option<Self> {
        match word {
            "spawn" => Some(Self::Spawn),
            "child" => Some(Self::Child),
            "review" => Some(Self::Review),
            _ => None,
        }
    }
}

/// Journal adapter that writes committed custom envelopes for one session.
#[derive(Debug)]
pub struct HandoffJournal {
    writer: LockedSegmentWriter,
    session: SessionId,
    branch: BranchId,
    parent: Option<Sequence>,
}

impl HandoffJournal {
    /// Opens or recovers a journal. Every record is committed individually,
    /// so a crash cannot make a reported handoff appear durable prematurely.
    pub fn open(
        dir: &Path,
        session: SessionId,
        branch: BranchId,
        config: JournalConfig,
    ) -> Result<Self, HandoffError> {
        let (writer, _) = LockedSegmentWriter::create_or_recover_with_quota(
            dir,
            session.clone(),
            WriteMode::Strict,
            config.segment(),
            config.quota(),
        )
        .map_err(HandoffError::Journal)?;
        let parent = writer.high_water();
        Ok(Self {
            writer,
            session,
            branch,
            parent,
        })
    }

    /// Session identity owned by this journal.
    pub fn session(&self) -> &SessionId {
        &self.session
    }

    /// Appends and commits one typed handoff lifecycle fact.
    pub fn append(&mut self, record: &HandoffRecord) -> Result<Sequence, HandoffError> {
        let payload = encode_record(record)?;
        if payload.len() > MAX_RECORD_BYTES {
            return Err(HandoffError::Invalid("handoff record exceeds cap"));
        }
        // The writer's high-water is the truth about what the journal
        // already holds: `SegmentSet::append` advances it before the quota
        // settle, so a settle or fsync failure after a durable append left
        // `self.parent` behind and the next append recomputed the same
        // sequence, which the writer then refused with SequenceOrder — one
        // failed append wedged every later spawn/settle/abandon/review for
        // the life of the coordinator, with only an opaque banner.
        let sequence = match self.writer.high_water().or(self.parent) {
            Some(previous) => previous
                .next()
                .map_err(|_| HandoffError::Invalid("journal sequence exhausted"))?,
            None => Sequence::FIRST,
        };
        let mut tagged = HANDOFF_SCHEMA.as_bytes().to_vec();
        tagged.push(b'\n');
        tagged.extend_from_slice(&payload);
        let event = EventEnvelope {
            session: self.session.clone(),
            branch: self.branch.clone(),
            sequence,
            parent: self.parent,
            kind: EventKind::Custom,
            call: None,
            plugin: Some(PluginId::new(PLUGIN_ID).expect("static plugin id")),
            schema: SchemaVersion::V0,
            payload: tagged,
        };
        self.writer
            .append(encode_envelope(&event).as_bytes())
            .map_err(HandoffError::Journal)?;
        self.writer.commit().map_err(HandoffError::Journal)?;
        self.parent = Some(sequence);
        Ok(sequence)
    }

    /// Replays all recognized handoff records in durable order.
    pub fn records(&mut self) -> Result<Vec<HandoffRecord>, HandoffError> {
        let mut records = Vec::new();
        self.visit_records(|record| {
            records.push(record);
            Ok(())
        })?;
        Ok(records)
    }

    fn visit_records(
        &mut self,
        mut visit: impl FnMut(HandoffRecord) -> Result<(), HandoffError>,
    ) -> Result<(), HandoffError> {
        let mut failure = None;
        self.writer
            .replay(|item| {
                if let corelib::journal::ReplayItem::Record(record) = item {
                    if is_handoff(record.event()) {
                        if let Err(error) = decode_envelope(record.event()).and_then(&mut visit) {
                            failure = Some(error);
                            return false;
                        }
                    }
                }
                true
            })
            .map_err(HandoffError::Journal)?;
        failure.map_or(Ok(()), Err)
    }
}

/// Whether a durable envelope is one of this plugin's handoff facts.
fn is_handoff(event: &EventEnvelope) -> bool {
    event.kind == EventKind::Custom
        && event
            .plugin
            .as_ref()
            .is_some_and(|id| id.as_str() == PLUGIN_ID)
}

/// Decodes one handoff envelope. A body this plugin stamped but cannot
/// parse is corruption, never a silently skipped fact.
fn decode_envelope(event: &EventEnvelope) -> Result<HandoffRecord, HandoffError> {
    let Some(body) = event.payload.strip_prefix(HANDOFF_SCHEMA.as_bytes()) else {
        return Err(HandoffError::Corrupt("unknown handoff schema"));
    };
    let Some(body) = body.strip_prefix(b"\n") else {
        return Err(HandoffError::Corrupt("missing handoff body"));
    };
    decode_record(body).ok_or(HandoffError::Corrupt("invalid handoff body"))
}

/// The durable handoff facts of a journal directory, read **without** the
/// writer's session lock.
///
/// A reader that had to take the writer's lock could not read a journal
/// that was being written -- a workbench asking "how did the last fan-out
/// end?" would be told the journal was busy, which is the one moment the
/// answer matters most. This is the same lock-free replay the frontend
/// reader uses: it observes terminals exactly as journaled, creates
/// nothing, and reports a torn head as recovery pending rather than
/// inventing one.
pub fn read_records(dir: &Path, session: &SessionId) -> Result<Vec<HandoffRecord>, HandoffError> {
    let mut records = Vec::new();
    visit_records(dir, session, |record| records.push(record))?;
    Ok(records)
}

/// Visits durable records in order while retaining one decoded fact at a time.
pub fn visit_records(
    dir: &Path,
    session: &SessionId,
    mut visit: impl FnMut(HandoffRecord),
) -> Result<(), HandoffError> {
    let mut malformed: Option<HandoffError> = None;
    corelib::segments::replay_session_dir(dir, session, |item| {
        if let corelib::journal::ReplayItem::Record(record) = item {
            // Another plugin's custom fact in the same journal is not ours
            // to read; a handoff envelope we cannot parse is corruption.
            if is_handoff(record.event()) {
                match decode_envelope(record.event()) {
                    Ok(decoded) => visit(decoded),
                    Err(error) => {
                        malformed = Some(error);
                        return false;
                    }
                }
            }
        }
        true
    })
    .map_err(HandoffError::Journal)?;
    malformed.map_or(Ok(()), Err)
}

/// One begun handoff: the `Spawned` fact is already durable in the parent
/// journal, the child journal is open, and no runtime has run yet.
///
/// The ticket exists because a fan-out begins every handoff before it runs
/// any of them: with one call, [`HandoffCoordinator::spawn`] could write the
/// spawn fact and run the child in the same breath, but a parent that runs
/// several children at once must be able to prove that *no* child ran before
/// the whole batch was recorded. A ticket is the durable proof that a child
/// was promised, and it can only be finished by [`HandoffCoordinator::settle`]
/// (one terminal) or [`HandoffCoordinator::abandon`] (a failed terminal), so
/// a begun handoff can never be left open.
#[derive(Debug)]
pub struct ChildTicket {
    request: HandoffRequest,
    child: HandoffJournal,
}

impl ChildTicket {
    /// Child identity the parent promised to run.
    pub fn child_session(&self) -> &SessionId {
        &self.request.child_session
    }

    /// Bounds this handoff was begun under.
    pub fn budget(&self) -> HandoffBudget {
        self.request.budget
    }

    /// The only context a child may be handed.
    pub fn fresh_context(&self) -> FreshContext {
        FreshContext {
            task: self.request.task.clone(),
            context: self.request.context.clone(),
        }
    }
}

/// Parent-side handoff coordinator. It owns the parent journal and opens a
/// distinct child journal for each spawn, preventing a child from silently
/// appending to the parent's sequence or inheriting its transcript.
#[derive(Debug)]
pub struct HandoffCoordinator {
    parent: HandoffJournal,
    child_config: JournalConfig,
    /// This session's own nesting depth (0 for a user session). The
    /// coordinator stamps `parent_depth + 1` on every spawn itself:
    /// the caller's arithmetic on this value is exactly what would
    /// restart nesting if it forgot the `+ 1`.
    parent_depth: u32,
}

impl HandoffCoordinator {
    /// Creates a coordinator around an already-open parent session.
    ///
    /// `parent_depth` is the parent session's own nesting depth —
    /// 0 for a user session, or the stamp its own parent wrote into
    /// its `ChildStarted` record. Every child this coordinator
    /// begins is stamped `parent_depth + 1`.
    pub fn new(parent: HandoffJournal, child_config: JournalConfig, parent_depth: u32) -> Self {
        Self {
            parent,
            child_config,
            parent_depth,
        }
    }

    /// Parent journal identity.
    pub fn parent_session(&self) -> &SessionId {
        self.parent.session()
    }

    /// Durable parent records, useful for audit/replay views.
    pub fn parent_records(&mut self) -> Result<Vec<HandoffRecord>, HandoffError> {
        self.parent.records()
    }

    /// Records the spawn and opens the child journal without running
    /// anything. The returned ticket is unfinished until it is settled or
    /// abandoned.
    pub fn begin(
        &mut self,
        child_dir: &Path,
        request: HandoffRequest,
    ) -> Result<ChildTicket, HandoffError> {
        request.validate(self.parent.session())?;
        let depth = self.parent_depth.saturating_add(1);
        if depth > MAX_HANDOFF_DEPTH {
            return Err(HandoffError::Invalid(
                "handoff depth exceeds the nesting cap",
            ));
        }
        self.parent.append(&HandoffRecord::Spawned {
            child_session: request.child_session.clone(),
            task: request.task.clone(),
            context: request.context.clone(),
            budget: request.budget,
            depth,
        })?;

        let mut child = match HandoffJournal::open(
            child_dir,
            request.child_session.clone(),
            request.child_branch.clone(),
            self.child_config,
        ) {
            Ok(child) => child,
            Err(error) => {
                self.record_parent_failure(&request.child_session, FailureStage::Spawn, &error)?;
                return Err(error);
            }
        };
        if let Err(error) = child.append(&HandoffRecord::ChildStarted {
            child_session: request.child_session.clone(),
            parent_session: self.parent.session().clone(),
            depth,
        }) {
            self.record_parent_failure(&request.child_session, FailureStage::Spawn, &error)?;
            return Err(error);
        }
        Ok(ChildTicket { request, child })
    }

    /// Settles a begun handoff that never produced a runtime (a child whose
    /// process could not start, a refusal before one existed). The failure
    /// terminal lands in both journals: a promised child is always settled.
    pub fn abandon(
        &mut self,
        mut ticket: ChildTicket,
        error: &HandoffError,
    ) -> Result<(), HandoffError> {
        self.record_child_failure(
            &mut ticket.child,
            &ticket.request.child_session,
            FailureStage::Child,
            error,
        )
    }

    /// Runs one begun handoff to its terminal and records it. The counters
    /// and bounds are the coordinator's, exactly as in [`Self::spawn`]: a
    /// runtime that crosses one is failed here, never accepted.
    pub fn settle(
        &mut self,
        ticket: ChildTicket,
        mut runtime: Box<dyn ChildRuntime>,
    ) -> Result<ChildResult, HandoffError> {
        let request = ticket.request;
        let mut child = ticket.child;
        let mut output = Vec::new();
        let mut turns = 0u32;
        let mut tool_calls = 0u32;
        let mut events = 0u32;
        loop {
            events = events.saturating_add(1);
            if events > request.budget.max_events {
                let error = HandoffError::BudgetExceeded {
                    what: "events",
                    used: u64::from(events),
                    limit: u64::from(request.budget.max_events),
                };
                self.record_child_failure(
                    &mut child,
                    &request.child_session,
                    FailureStage::Child,
                    &error,
                )?;
                return Err(error);
            }
            let event = match runtime.next_event() {
                Ok(event) => event,
                Err(error) => {
                    let error =
                        HandoffError::Child(bounded_string(&error.reason, MAX_REASON_BYTES));
                    self.record_child_failure(
                        &mut child,
                        &request.child_session,
                        FailureStage::Child,
                        &error,
                    )?;
                    return Err(error);
                }
            };
            match event {
                ChildEvent::Output(bytes) => {
                    let next = output.len().checked_add(bytes.len()).ok_or_else(|| {
                        HandoffError::BudgetExceeded {
                            what: "output",
                            used: u64::MAX,
                            limit: u64::from(request.budget.max_output_bytes),
                        }
                    })?;
                    if next > usize::try_from(request.budget.max_output_bytes).unwrap_or(usize::MAX)
                    {
                        let error = HandoffError::BudgetExceeded {
                            what: "output",
                            used: next as u64,
                            limit: u64::from(request.budget.max_output_bytes),
                        };
                        self.record_child_failure(
                            &mut child,
                            &request.child_session,
                            FailureStage::Child,
                            &error,
                        )?;
                        return Err(error);
                    }
                    output.extend_from_slice(&bytes);
                }
                ChildEvent::TurnComplete => {
                    turns = turns.saturating_add(1);
                    if turns > request.budget.max_turns {
                        let error = HandoffError::BudgetExceeded {
                            what: "turns",
                            used: u64::from(turns),
                            limit: u64::from(request.budget.max_turns),
                        };
                        self.record_child_failure(
                            &mut child,
                            &request.child_session,
                            FailureStage::Child,
                            &error,
                        )?;
                        return Err(error);
                    }
                }
                ChildEvent::ToolCall => {
                    tool_calls = tool_calls.saturating_add(1);
                    if tool_calls > request.budget.max_tool_calls {
                        let error = HandoffError::BudgetExceeded {
                            what: "tool calls",
                            used: u64::from(tool_calls),
                            limit: u64::from(request.budget.max_tool_calls),
                        };
                        self.record_child_failure(
                            &mut child,
                            &request.child_session,
                            FailureStage::Child,
                            &error,
                        )?;
                        return Err(error);
                    }
                }
                ChildEvent::Complete { summary: bytes } => {
                    let next = output.len().checked_add(bytes.len()).ok_or_else(|| {
                        HandoffError::BudgetExceeded {
                            what: "output",
                            used: u64::MAX,
                            limit: u64::from(request.budget.max_output_bytes),
                        }
                    })?;
                    if next > usize::try_from(request.budget.max_output_bytes).unwrap_or(usize::MAX)
                    {
                        let error = HandoffError::BudgetExceeded {
                            what: "output",
                            used: next as u64,
                            limit: u64::from(request.budget.max_output_bytes),
                        };
                        self.record_child_failure(
                            &mut child,
                            &request.child_session,
                            FailureStage::Child,
                            &error,
                        )?;
                        return Err(error);
                    }
                    let summary = bytes;
                    let result = ChildResult {
                        child_session: request.child_session.clone(),
                        task: request.task.clone(),
                        output,
                        summary,
                        turns,
                        tool_calls,
                        events,
                        review_prompt: request.review_prompt.clone(),
                        budget: request.budget,
                    };
                    let completed = HandoffRecord::ChildCompleted {
                        child_session: result.child_session.clone(),
                        output: result.output.clone(),
                        summary: result.summary.clone(),
                        turns: result.turns,
                        tool_calls: result.tool_calls,
                        events: result.events,
                    };
                    child.append(&completed)?;
                    self.parent.append(&completed)?;
                    return Ok(result);
                }
            }
        }
    }

    /// [`Self::spawn`]: begin, run one fresh child stream, settle. The
    /// ticket split above is an extension seam, not a behavior change: a
    /// single handoff is still exactly one spawn fact and one terminal.
    pub fn spawn<S: ChildSpawner>(
        &mut self,
        child_dir: &Path,
        request: HandoffRequest,
        spawner: &mut S,
    ) -> Result<ChildResult, HandoffError> {
        let ticket = self.begin(child_dir, request)?;
        let runtime = match spawner.spawn(ticket.fresh_context(), ticket.budget()) {
            Ok(runtime) => runtime,
            Err(error) => {
                let error = HandoffError::Child(bounded_string(&error.reason, MAX_REASON_BYTES));
                self.abandon(ticket, &error)?;
                return Err(error);
            }
        };
        self.settle(ticket, runtime)
    }

    /// Reviews a worker's durable completion using only its recorded task,
    /// output and summary plus the new review prompt.
    pub fn review_completed<R: FreshReviewer>(
        &mut self,
        child: &SessionId,
        prompt: Vec<u8>,
        reviewer: &mut R,
    ) -> Result<ReviewDecision, HandoffError> {
        if prompt.len() > MAX_REVIEW_PROMPT_BYTES {
            return Err(HandoffError::Invalid("review prompt exceeds handoff cap"));
        }

        let mut spawn = None;
        let mut result = None;
        let mut pending_review = false;
        self.parent.visit_records(|record| {
            match record {
                HandoffRecord::Spawned {
                    child_session,
                    task,
                    context,
                    budget,
                    ..
                } if child_session == *child => {
                    if spawn.is_some() || result.is_some() {
                        return Err(HandoffError::Invalid("worker has multiple spawn records"));
                    }
                    budget.validate()?;
                    if task.len().saturating_add(context.len()) > budget.max_input_bytes as usize {
                        return Err(HandoffError::Invalid(
                            "recorded worker input exceeds its handoff bound",
                        ));
                    }
                    spawn = Some((task, budget));
                }
                HandoffRecord::ChildCompleted {
                    child_session,
                    output,
                    summary,
                    turns,
                    tool_calls,
                    events,
                } if child_session == *child => {
                    let (task, budget) = spawn.take().ok_or(HandoffError::Invalid(
                        "worker completion lacks a unique preceding spawn",
                    ))?;
                    if output.len().saturating_add(summary.len()) > budget.max_output_bytes as usize
                        || turns > budget.max_turns
                        || tool_calls > budget.max_tool_calls
                        || events > budget.max_events
                    {
                        return Err(HandoffError::Invalid(
                            "recorded worker completion exceeds its handoff bounds",
                        ));
                    }
                    result = Some(ChildResult {
                        child_session,
                        task,
                        output,
                        summary,
                        turns,
                        tool_calls,
                        events,
                        review_prompt: Vec::new(),
                        budget,
                    });
                }
                HandoffRecord::Failed {
                    child_session,
                    stage,
                    ..
                } if child_session == *child => {
                    if stage != FailureStage::Review {
                        return Err(HandoffError::Invalid("worker failed before completing"));
                    }
                    pending_review = false;
                }
                HandoffRecord::ReviewStarted { child_session, .. } if child_session == *child => {
                    pending_review = true;
                }
                HandoffRecord::ReviewCompleted { child_session, .. } if child_session == *child => {
                    pending_review = false;
                }
                _ => {}
            }
            Ok(())
        })?;
        let mut result = result.ok_or(HandoffError::Invalid("worker has no completed handoff"))?;
        if pending_review {
            let interrupted = HandoffError::Review("previous review was interrupted".to_string());
            self.record_parent_failure(child, FailureStage::Review, &interrupted)?;
        }
        result.review_prompt = prompt;
        self.review(&result, reviewer)
    }

    /// Reviews a completed result through a fresh-context reviewer and
    /// journals both the prompt and the terminal decision.
    pub fn review<R: FreshReviewer>(
        &mut self,
        result: &ChildResult,
        reviewer: &mut R,
    ) -> Result<ReviewDecision, HandoffError> {
        if result.review_prompt.len() > MAX_REVIEW_PROMPT_BYTES {
            return Err(HandoffError::Invalid("review prompt exceeds handoff cap"));
        }
        self.parent.append(&HandoffRecord::ReviewStarted {
            child_session: result.child_session.clone(),
            prompt: result.review_prompt.clone(),
        })?;
        let context = FreshReviewContext {
            child_session: result.child_session.clone(),
            task: result.task.clone(),
            output: result.output.clone(),
            summary: result.summary.clone(),
            prompt: result.review_prompt.clone(),
        };
        let decision = match reviewer.review(context) {
            Ok(decision) => decision,
            Err(error) => {
                let error = HandoffError::Review(bounded_string(&error.reason, MAX_REASON_BYTES));
                self.record_parent_failure(&result.child_session, FailureStage::Review, &error)?;
                return Err(error);
            }
        };
        if decision.summary.len()
            > usize::try_from(result.budget.max_review_bytes).unwrap_or(usize::MAX)
        {
            let error = HandoffError::BudgetExceeded {
                what: "review",
                used: decision.summary.len() as u64,
                limit: u64::from(result.budget.max_review_bytes),
            };
            self.record_parent_failure(&result.child_session, FailureStage::Review, &error)?;
            return Err(error);
        }
        self.parent.append(&HandoffRecord::ReviewCompleted {
            child_session: result.child_session.clone(),
            approved: decision.approved,
            summary: decision.summary.clone(),
        })?;
        Ok(decision)
    }

    fn record_parent_failure(
        &mut self,
        child: &SessionId,
        stage: FailureStage,
        error: &HandoffError,
    ) -> Result<(), HandoffError> {
        self.parent.append(&HandoffRecord::Failed {
            child_session: child.clone(),
            stage,
            reason: bounded_string(&error.to_string(), MAX_REASON_BYTES),
        })?;
        Ok(())
    }

    fn record_child_failure(
        &mut self,
        child: &mut HandoffJournal,
        child_id: &SessionId,
        stage: FailureStage,
        error: &HandoffError,
    ) -> Result<(), HandoffError> {
        let child_result = child.append(&HandoffRecord::Failed {
            child_session: child_id.clone(),
            stage,
            reason: bounded_string(&error.to_string(), MAX_REASON_BYTES),
        });
        let parent_result = self.record_parent_failure(child_id, stage, error);
        parent_result?;
        child_result.map(|_| ())
    }
}

/// Errors from validation, bounded execution, and journal persistence.
#[derive(Debug)]
pub enum HandoffError {
    /// Invalid request or configuration.
    Invalid(&'static str),
    /// A measured value crossed a declared bound.
    BudgetExceeded {
        what: &'static str,
        used: u64,
        limit: u64,
    },
    /// Child runtime failed before completion.
    Child(String),
    /// Reviewer failed before recording a decision.
    Review(String),
    /// The durable journal refused an append/open/replay.
    Journal(WriterError),
    /// A recognized handoff envelope was malformed.
    Corrupt(&'static str),
}

impl core::fmt::Display for HandoffError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Invalid(message) => write!(f, "invalid handoff: {message}"),
            Self::BudgetExceeded { what, used, limit } => {
                write!(f, "handoff {what} bound exceeded: {used} > {limit}")
            }
            Self::Child(reason) => write!(f, "child failed: {reason}"),
            Self::Review(reason) => write!(f, "review failed: {reason}"),
            Self::Journal(error) => write!(f, "handoff journal: {error}"),
            Self::Corrupt(message) => write!(f, "corrupt handoff record: {message}"),
        }
    }
}

impl std::error::Error for HandoffError {}

fn bounded_string(text: &str, max: usize) -> String {
    // Byte cap at a char boundary: `max` names bytes (see the
    // MAX_*_BYTES constants), so counting chars would let a non-ASCII
    // string carry up to 4x the declared bound.
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0xf) as usize] as char);
    }
    out
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() / 2);
    let bytes = text.as_bytes();
    for pair in bytes.chunks_exact(2) {
        let high = (pair[0] as char).to_digit(16)? as u8;
        let low = (pair[1] as char).to_digit(16)? as u8;
        out.push((high << 4) | low);
    }
    Some(out)
}

fn fields(record: &HandoffRecord) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    match record {
        HandoffRecord::Spawned {
            child_session,
            task,
            context,
            budget,
            depth,
        } => {
            out.push(("kind", "spawned".to_string()));
            out.push(("child", hex(child_session.as_str().as_bytes())));
            out.push(("task", hex(task)));
            out.push(("context", hex(context)));
            budget_fields(&mut out, *budget);
            out.push(("depth", depth.to_string()));
        }
        HandoffRecord::ChildStarted {
            child_session,
            parent_session,
            depth,
        } => {
            out.push(("kind", "child-started".to_string()));
            out.push(("child", hex(child_session.as_str().as_bytes())));
            out.push(("parent", hex(parent_session.as_str().as_bytes())));
            out.push(("depth", depth.to_string()));
        }
        HandoffRecord::ChildCompleted {
            child_session,
            output,
            summary,
            turns,
            tool_calls,
            events,
        } => {
            out.push(("kind", "child-completed".to_string()));
            out.push(("child", hex(child_session.as_str().as_bytes())));
            out.push(("output", hex(output)));
            out.push(("summary", hex(summary)));
            out.push(("turns", turns.to_string()));
            out.push(("tools", tool_calls.to_string()));
            out.push(("events", events.to_string()));
        }
        HandoffRecord::Failed {
            child_session,
            stage,
            reason,
        } => {
            out.push(("kind", "failed".to_string()));
            out.push(("child", hex(child_session.as_str().as_bytes())));
            out.push(("stage", stage.word().to_string()));
            out.push(("reason", hex(reason.as_bytes())));
        }
        HandoffRecord::ReviewStarted {
            child_session,
            prompt,
        } => {
            out.push(("kind", "review-started".to_string()));
            out.push(("child", hex(child_session.as_str().as_bytes())));
            out.push(("prompt", hex(prompt)));
        }
        HandoffRecord::ReviewCompleted {
            child_session,
            approved,
            summary,
        } => {
            out.push(("kind", "review-completed".to_string()));
            out.push(("child", hex(child_session.as_str().as_bytes())));
            out.push(("approved", if *approved { "1" } else { "0" }.to_string()));
            out.push(("summary", hex(summary)));
        }
    }
    out
}

fn budget_fields(out: &mut Vec<(&'static str, String)>, budget: HandoffBudget) {
    out.push(("input_max", budget.max_input_bytes.to_string()));
    out.push(("output_max", budget.max_output_bytes.to_string()));
    out.push(("turns_max", budget.max_turns.to_string()));
    out.push(("tools_max", budget.max_tool_calls.to_string()));
    out.push(("events_max", budget.max_events.to_string()));
    out.push(("review_max", budget.max_review_bytes.to_string()));
}

fn encode_record(record: &HandoffRecord) -> Result<Vec<u8>, HandoffError> {
    let mut text = String::from("v=1");
    for (key, value) in fields(record) {
        text.push(' ');
        text.push_str(key);
        text.push('=');
        text.push_str(&value);
    }
    let bytes = text.into_bytes();
    if bytes.len() > MAX_RECORD_BYTES {
        Err(HandoffError::Invalid("handoff record exceeds cap"))
    } else {
        Ok(bytes)
    }
}

fn parse_map(body: &[u8]) -> Option<BTreeMap<&str, &str>> {
    let text = core::str::from_utf8(body).ok()?;
    let mut map = BTreeMap::new();
    for field in text.split_whitespace() {
        let (key, value) = field.split_once('=')?;
        if map.insert(key, value).is_some() {
            return None;
        }
    }
    Some(map)
}

fn id(map: &BTreeMap<&str, &str>, key: &str) -> Option<SessionId> {
    SessionId::new(String::from_utf8(unhex(map.get(key).copied()?)?).ok()?).ok()
}

fn bytes(map: &BTreeMap<&str, &str>, key: &str) -> Option<Vec<u8>> {
    unhex(map.get(key).copied()?)
}

fn number<T: core::str::FromStr>(map: &BTreeMap<&str, &str>, key: &str) -> Option<T> {
    map.get(key)?.parse().ok()
}

fn decode_record(body: &[u8]) -> Option<HandoffRecord> {
    let map = parse_map(body)?;
    if map.get("v")? != &"1" {
        return None;
    }
    match *map.get("kind")? {
        "spawned" => Some(HandoffRecord::Spawned {
            child_session: id(&map, "child")?,
            task: bytes(&map, "task")?,
            context: bytes(&map, "context")?,
            // Records written before depth stamping have no field.
            depth: number(&map, "depth").unwrap_or(0),
            budget: HandoffBudget {
                max_input_bytes: number(&map, "input_max")?,
                max_output_bytes: number(&map, "output_max")?,
                max_turns: number(&map, "turns_max")?,
                max_tool_calls: number(&map, "tools_max")?,
                max_events: number(&map, "events_max")?,
                max_review_bytes: number(&map, "review_max")?,
            },
        }),
        "child-started" => Some(HandoffRecord::ChildStarted {
            child_session: id(&map, "child")?,
            parent_session: id(&map, "parent")?,
            // Records written before depth stamping have no field;
            // a missing depth reads as 0, which is the user-session
            // reading the cap was designed around.
            depth: number(&map, "depth").unwrap_or(0),
        }),
        "child-completed" => Some(HandoffRecord::ChildCompleted {
            child_session: id(&map, "child")?,
            output: bytes(&map, "output")?,
            summary: bytes(&map, "summary")?,
            turns: number(&map, "turns")?,
            tool_calls: number(&map, "tools")?,
            events: number(&map, "events")?,
        }),
        "failed" => Some(HandoffRecord::Failed {
            child_session: id(&map, "child")?,
            stage: FailureStage::parse(map.get("stage")?)?,
            reason: String::from_utf8(bytes(&map, "reason")?).ok()?,
        }),
        "review-started" => Some(HandoffRecord::ReviewStarted {
            child_session: id(&map, "child")?,
            prompt: bytes(&map, "prompt")?,
        }),
        "review-completed" => Some(HandoffRecord::ReviewCompleted {
            child_session: id(&map, "child")?,
            approved: match *map.get("approved")? {
                "0" => false,
                "1" => true,
                _ => return None,
            },
            summary: bytes(&map, "summary")?,
        }),
        _ => None,
    }
}

/// Registry metadata used by hosts that expose orchestration as a plugin
/// capability. Execution remains host-owned because the runner and reviewer
/// must be supplied by the parent session.
pub fn manifest() -> PluginManifest {
    PluginManifest {
        id: PluginId::new(PLUGIN_ID).expect("static plugin id"),
        contributions: METHODS
            .iter()
            .map(|name| Contribution {
                models: Vec::new(),
                kind: ContributionKind::Tool,
                name: name.to_string(),
            })
            .collect(),
    }
}

/// Approval descriptors for the two host-side orchestration operations.
pub fn descriptors() -> Vec<ToolDescriptor> {
    fn field(name: &str, kind: ParamKind) -> ParamField {
        ParamField {
            name: name.to_string(),
            kind,
        }
    }
    vec![
        ToolDescriptor {
            name: METHODS[0].to_string(),
            description: "spawn a bounded child session with an explicit handoff".to_string(),
            params: ParamSchema {
                required: vec![field("task", ParamKind::String)],
                optional: vec![
                    field("context", ParamKind::String),
                    field("review", ParamKind::String),
                ],
            },
            shaping: Default::default(),
        },
        ToolDescriptor {
            name: METHODS[1].to_string(),
            description: "review one child result in a fresh context".to_string(),
            params: ParamSchema {
                required: vec![field("child", ParamKind::String)],
                optional: vec![field("prompt", ParamKind::String)],
            },
            shaping: Default::default(),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(1);

    fn temp(name: &str) -> PathBuf {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("wisp-subagents-{name}-{id}"));
        fs::remove_dir_all(&path).ok();
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn id(raw: &str) -> SessionId {
        SessionId::new(raw).unwrap()
    }

    fn branch(raw: &str) -> BranchId {
        BranchId::new(raw).unwrap()
    }

    fn request() -> HandoffRequest {
        HandoffRequest {
            child_session: id("child-1"),
            child_branch: branch("main"),
            task: b"inspect the patch".to_vec(),
            context: b"only these facts".to_vec(),
            review_prompt: b"reject missing evidence".to_vec(),
            budget: HandoffBudget::default(),
        }
    }

    #[derive(Debug)]
    struct Runtime {
        events: VecDeque<Result<ChildEvent, ChildError>>,
    }

    impl ChildRuntime for Runtime {
        fn next_event(&mut self) -> Result<ChildEvent, ChildError> {
            self.events
                .pop_front()
                .unwrap_or_else(|| Err(ChildError::new("stream ended without completion")))
        }
    }

    #[derive(Debug)]
    struct Spawner {
        seen: Option<FreshContext>,
        events: VecDeque<Result<ChildEvent, ChildError>>,
    }

    impl ChildSpawner for Spawner {
        fn spawn(
            &mut self,
            context: FreshContext,
            _budget: HandoffBudget,
        ) -> Result<Box<dyn ChildRuntime>, ChildError> {
            self.seen = Some(context);
            Ok(Box::new(Runtime {
                events: self.events.clone(),
            }))
        }
    }

    #[derive(Debug)]
    struct Reviewer {
        seen: Option<FreshReviewContext>,
    }

    impl FreshReviewer for Reviewer {
        fn review(&mut self, context: FreshReviewContext) -> Result<ReviewDecision, ChildError> {
            self.seen = Some(context);
            Ok(ReviewDecision {
                approved: true,
                summary: b"evidence present".to_vec(),
            })
        }
    }

    fn coordinator(root: &Path) -> HandoffCoordinator {
        let parent = HandoffJournal::open(
            &root.join("parent"),
            id("parent-1"),
            branch("main"),
            JournalConfig::default(),
        )
        .unwrap();
        HandoffCoordinator::new(parent, JournalConfig::default(), 0)
    }

    #[test]
    fn spawn_bounds_stream_and_journals_both_sides() {
        let root = temp("spawn");
        let mut coordinator = coordinator(&root);
        let mut spawner = Spawner {
            seen: None,
            events: VecDeque::from([
                Ok(ChildEvent::Output(b"answer".to_vec())),
                Ok(ChildEvent::ToolCall),
                Ok(ChildEvent::TurnComplete),
                Ok(ChildEvent::Complete {
                    summary: b"summary".to_vec(),
                }),
            ]),
        };
        let result = coordinator
            .spawn(&root.join("child"), request(), &mut spawner)
            .unwrap();
        assert_eq!(result.output, b"answer");
        assert_eq!(result.events, 4);
        assert_eq!(spawner.seen.as_ref().unwrap().task, b"inspect the patch");
        assert_eq!(spawner.seen.as_ref().unwrap().context, b"only these facts");

        let parent = coordinator.parent_records().unwrap();
        assert!(matches!(parent[0], HandoffRecord::Spawned { .. }));
        assert!(matches!(parent[1], HandoffRecord::ChildCompleted { .. }));
        let mut child = HandoffJournal::open(
            &root.join("child"),
            id("child-1"),
            branch("main"),
            JournalConfig::default(),
        )
        .unwrap();
        let child_records = child.records().unwrap();
        assert!(matches!(
            child_records[0],
            HandoffRecord::ChildStarted { .. }
        ));
        assert!(matches!(
            child_records[1],
            HandoffRecord::ChildCompleted { .. }
        ));
        drop(child);
        drop(coordinator);
        let mut reopened_parent = HandoffJournal::open(
            &root.join("parent"),
            id("parent-1"),
            branch("main"),
            JournalConfig::default(),
        )
        .unwrap();
        assert_eq!(reopened_parent.records().unwrap().len(), 2);
        drop(reopened_parent);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_fan_out_begins_every_child_before_it_settles_any() {
        // The property a parallel parent needs and `spawn` alone cannot
        // give: both spawn facts are durable before the first child runs,
        // and each ticket still ends with exactly one terminal. A parent
        // that promised two children and then died must leave two open
        // spawns a reader can see -- never one silent hole.
        let root = temp("tickets");
        let mut coordinator = coordinator(&root);
        let first = coordinator
            .begin(
                &root.join("child-a"),
                HandoffRequest {
                    child_session: id("child-a"),
                    ..request()
                },
            )
            .unwrap();
        let second = coordinator
            .begin(
                &root.join("child-b"),
                HandoffRequest {
                    child_session: id("child-b"),
                    ..request()
                },
            )
            .unwrap();
        let before = coordinator.parent_records().unwrap();
        assert_eq!(before.len(), 2, "both spawns are durable before any run");
        assert!(matches!(before[0], HandoffRecord::Spawned { .. }));
        assert!(matches!(before[1], HandoffRecord::Spawned { .. }));
        // A begun ticket is only ever handed the bounded fresh context.
        assert_eq!(first.fresh_context().task, b"inspect the patch");
        assert_eq!(second.child_session().as_str(), "child-b");

        let done = |summary: &'static [u8]| -> Box<dyn ChildRuntime> {
            Box::new(Runtime {
                events: VecDeque::from([Ok(ChildEvent::Complete {
                    summary: summary.to_vec(),
                })]),
            })
        };
        coordinator.settle(first, done(b"first done")).unwrap();
        coordinator.settle(second, done(b"second done")).unwrap();

        let after = coordinator.parent_records().unwrap();
        assert_eq!(after.len(), 4, "two spawns, two terminals, nothing else");
        for record in &after[2..] {
            match record {
                HandoffRecord::ChildCompleted { child_session, .. } => {
                    assert!(child_session.as_str().starts_with("child-"));
                }
                other => panic!("expected a completion terminal, got {other:?}"),
            }
        }
        drop(coordinator);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn abandoning_a_begun_child_settles_it_failed_in_both_journals() {
        // A worker whose runtime never started is still a worker the parent
        // promised. The terminal lands in the parent *and* the child
        // journal, so neither side can read the handoff as still open.
        let root = temp("abandon");
        let mut coordinator = coordinator(&root);
        let ticket = coordinator
            .begin(
                &root.join("child-a"),
                HandoffRequest {
                    child_session: id("child-a"),
                    ..request()
                },
            )
            .unwrap();
        let error = HandoffError::Child("worker process could not start".to_string());
        coordinator.abandon(ticket, &error).unwrap();

        let parent = coordinator.parent_records().unwrap();
        assert_eq!(parent.len(), 2);
        assert!(matches!(
            parent[1],
            HandoffRecord::Failed { stage, .. } if stage == FailureStage::Child
        ));
        let mut child = HandoffJournal::open(
            &root.join("child-a"),
            id("child-a"),
            branch("main"),
            JournalConfig::default(),
        )
        .unwrap();
        let child_records = child.records().unwrap();
        assert_eq!(child_records.len(), 2);
        assert!(matches!(child_records[1], HandoffRecord::Failed { .. }));
        drop(child);
        drop(coordinator);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn review_is_fresh_and_journaled() {
        let root = temp("review");
        let mut coordinator = coordinator(&root);
        let mut spawner = Spawner {
            seen: None,
            events: VecDeque::from([Ok(ChildEvent::Complete {
                summary: b"child proof".to_vec(),
            })]),
        };
        let result = coordinator
            .spawn(&root.join("child"), request(), &mut spawner)
            .unwrap();
        let mut reviewer = Reviewer { seen: None };
        let decision = coordinator.review(&result, &mut reviewer).unwrap();
        assert!(decision.approved);
        let context = reviewer.seen.unwrap();
        assert_eq!(context.prompt, b"reject missing evidence");
        assert_eq!(context.output, b"");
        assert_eq!(context.summary, b"child proof");
        let records = coordinator.parent_records().unwrap();
        assert!(matches!(records[2], HandoffRecord::ReviewStarted { .. }));
        assert!(matches!(records[3], HandoffRecord::ReviewCompleted { .. }));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn review_completed_replays_the_worker_and_settles_an_interrupted_review_before_retry() {
        let root = temp("review-completed");
        let child = id("child-1");
        let mut first = coordinator(&root);
        let mut spawner = Spawner {
            seen: None,
            events: VecDeque::from([
                Ok(ChildEvent::Output(b"observed output".to_vec())),
                Ok(ChildEvent::Complete {
                    summary: b"child proof".to_vec(),
                }),
            ]),
        };
        first
            .spawn(&root.join("child"), request(), &mut spawner)
            .unwrap();
        first
            .parent
            .append(&HandoffRecord::ReviewStarted {
                child_session: child.clone(),
                prompt: b"abandoned criteria".to_vec(),
            })
            .unwrap();
        drop(first);

        let mut reopened = coordinator(&root);
        let mut reviewer = Reviewer { seen: None };
        let error = reopened
            .review_completed(&id("unknown"), b"criteria".to_vec(), &mut reviewer)
            .unwrap_err();
        assert!(error.to_string().contains("no completed handoff"));
        assert!(reviewer.seen.is_none());
        assert_eq!(reopened.parent_records().unwrap().len(), 3);

        let decision = reopened
            .review_completed(&child, b"explicit new criteria".to_vec(), &mut reviewer)
            .unwrap();
        assert!(decision.approved);
        assert_eq!(
            reviewer.seen.unwrap(),
            FreshReviewContext {
                child_session: child.clone(),
                task: b"inspect the patch".to_vec(),
                output: b"observed output".to_vec(),
                summary: b"child proof".to_vec(),
                prompt: b"explicit new criteria".to_vec(),
            }
        );
        let records = reopened.parent_records().unwrap();
        assert!(
            matches!(&records[3], HandoffRecord::Failed { child_session, stage: FailureStage::Review, reason }
            if *child_session == child && reason.contains("interrupted"))
        );
        assert!(
            matches!(&records[4], HandoffRecord::ReviewStarted { child_session, .. } if *child_session == child)
        );
        assert!(
            matches!(&records[5], HandoffRecord::ReviewCompleted { child_session, approved: true, .. } if *child_session == child)
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn output_bound_fails_closed_and_records_failure() {
        let root = temp("bound");
        let mut coordinator = coordinator(&root);
        let mut req = request();
        req.budget.max_output_bytes = 3;
        let mut spawner = Spawner {
            seen: None,
            events: VecDeque::from([Ok(ChildEvent::Output(b"four".to_vec()))]),
        };
        let error = coordinator
            .spawn(&root.join("child"), req, &mut spawner)
            .unwrap_err();
        assert!(matches!(
            error,
            HandoffError::BudgetExceeded { what: "output", .. }
        ));
        let records = coordinator.parent_records().unwrap();
        assert!(matches!(
            records[1],
            HandoffRecord::Failed {
                stage: FailureStage::Child,
                ..
            }
        ));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn every_child_counter_is_enforced_before_completion() {
        type BoundCase = (
            &'static str,
            fn(&mut HandoffBudget),
            Vec<Result<ChildEvent, ChildError>>,
        );
        let cases: [BoundCase; 3] = [
            (
                "turns",
                |budget: &mut HandoffBudget| budget.max_turns = 0,
                vec![Ok(ChildEvent::TurnComplete)],
            ),
            (
                "tool calls",
                |budget: &mut HandoffBudget| budget.max_tool_calls = 0,
                vec![Ok(ChildEvent::ToolCall)],
            ),
            (
                "events",
                |budget: &mut HandoffBudget| budget.max_events = 1,
                vec![
                    Ok(ChildEvent::Output(Vec::new())),
                    Ok(ChildEvent::Complete {
                        summary: Vec::new(),
                    }),
                ],
            ),
        ];
        for (what, tune, events) in cases {
            let root = temp(what.replace(' ', "-").as_str());
            let mut coordinator = coordinator(&root);
            let mut req = request();
            tune(&mut req.budget);
            let mut spawner = Spawner {
                seen: None,
                events: events.into(),
            };
            let error = coordinator
                .spawn(&root.join("child"), req, &mut spawner)
                .unwrap_err();
            assert!(matches!(
                error,
                HandoffError::BudgetExceeded { what: actual, .. } if actual == what
            ));
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[derive(Debug)]
    struct LongReviewer;

    impl FreshReviewer for LongReviewer {
        fn review(&mut self, _context: FreshReviewContext) -> Result<ReviewDecision, ChildError> {
            Ok(ReviewDecision {
                approved: true,
                summary: b"too long".to_vec(),
            })
        }
    }

    /// A caller-selected budget cannot raise a bound past its hard cap,
    /// and a zero bound is a refusal rather than "unbounded".
    ///
    /// The bounds list calls the input and output caps "hard" and the
    /// review bound "explicit per handoff ... with a 96 KiB hard cap".
    /// The word *hard* lives in `HandoffBudget::validate`, which refuses
    /// a configured bound above `MAX_INPUT_BYTES`, `MAX_OUTPUT_BYTES` or
    /// `MAX_REVIEW_BYTES` — and **no test reached that function at all**.
    /// Every bound fixture tunes a *usage* instead: output 4 bytes against
    /// a 3-byte cap, three events against a cap of one, a review summary of
    /// eight bytes against a cap of two. A host that asked for a 1 GiB
    /// review bound would have been granted it.
    ///
    /// The zero arm is the more dangerous half and it is the one a
    /// "configurable lower" reading invites: `max_input_bytes == 0` must
    /// refuse, not mean unlimited. If it meant unlimited, a zero budget
    /// would admit an unbounded task — the same hazard as a zero deadline
    /// meaning "no deadline" in the shell runner.
    #[test]
    fn a_configured_bound_cannot_exceed_its_hard_cap_or_mean_unlimited() {
        // The numbers the bounds list states.
        assert_eq!(MAX_INPUT_BYTES, 64 * 1024, "input: 64 KiB hard cap");
        assert_eq!(MAX_OUTPUT_BYTES, 96 * 1024, "output: 96 KiB hard cap");
        assert_eq!(MAX_REVIEW_BYTES, 96 * 1024, "review: 96 KiB hard cap");
        assert_eq!(MAX_TURNS, 1024, "turns: hard cap");
        assert_eq!(MAX_TOOL_CALLS, 8192, "tool calls: hard cap");
        assert_eq!(MAX_EVENTS, 1_048_576, "events: hard cap");

        fn fresh_spawner() -> Spawner {
            Spawner {
                seen: None,
                events: VecDeque::from([Ok(ChildEvent::Complete {
                    summary: b"ok".to_vec(),
                })]),
            }
        }

        // (label, the field it sets, the cap it may not exceed, the
        // refusal text). The over-cap value is *one over*, not an absurd
        // number: a guard written `> cap + 1` would refuse every absurd
        // budget and let a real off-by-one through.
        let caps: [(&str, fn(&mut HandoffBudget, u32), usize, &str); 6] = [
            (
                "input",
                |budget, value| budget.max_input_bytes = value,
                MAX_INPUT_BYTES,
                "input bound exceeds handoff cap",
            ),
            (
                "output",
                |budget, value| budget.max_output_bytes = value,
                MAX_OUTPUT_BYTES,
                "output bound exceeds handoff cap",
            ),
            (
                "review",
                |budget, value| budget.max_review_bytes = value,
                MAX_REVIEW_BYTES,
                "review bound exceeds handoff cap",
            ),
            (
                "turns",
                |budget, value| budget.max_turns = value,
                MAX_TURNS as usize,
                "turn bound exceeds handoff cap",
            ),
            (
                "tool calls",
                |budget, value| budget.max_tool_calls = value,
                MAX_TOOL_CALLS as usize,
                "tool-call bound exceeds handoff cap",
            ),
            (
                "events",
                |budget, value| budget.max_events = value,
                MAX_EVENTS as usize,
                "event bound exceeds handoff cap",
            ),
        ];
        for (label, tune, cap, refusal) in caps {
            // The accepted side: exactly the cap is a legal budget.
            let root = temp("budget-at-cap");
            let mut led = coordinator(&root);
            let mut req = request();
            tune(&mut req.budget, cap as u32);
            assert!(
                led.spawn(&root.join("child"), req, &mut fresh_spawner())
                    .is_ok(),
                "{label}: a budget of exactly its cap is legal"
            );
            fs::remove_dir_all(&root).unwrap();

            // The refused side: one over, refused before anything is
            // written, with the reason naming which bound.
            let root = temp("budget-over-cap");
            let mut led = coordinator(&root);
            let mut req = request();
            tune(&mut req.budget, cap as u32 + 1);
            let mut spawner = fresh_spawner();
            let error = led
                .spawn(&root.join("child"), req, &mut spawner)
                .expect_err("a budget past its hard cap is refused");
            assert!(
                matches!(&error, HandoffError::Invalid(reason) if reason == &refusal),
                "{label}: the refusal names the bound it hit: {error:?}"
            );
            assert!(
                led.parent_records().unwrap().is_empty(),
                "{label}: and refused before any record exists"
            );
            fs::remove_dir_all(&root).unwrap();
        }

        // --- the zero arm: a refusal, not "unbounded" ----------------
        let zeros: [(&str, fn(&mut HandoffBudget), &str); 2] = [
            (
                "zero input",
                |budget: &mut HandoffBudget| budget.max_input_bytes = 0,
                "input and event bounds must be non-zero",
            ),
            (
                "zero events",
                |budget: &mut HandoffBudget| budget.max_events = 0,
                "input and event bounds must be non-zero",
            ),
        ];
        for (label, tune, refusal) in zeros {
            let root = temp("budget-zero");
            let mut led = coordinator(&root);
            let mut req = request();
            tune(&mut req.budget);
            let error = led
                .spawn(&root.join("child"), req, &mut fresh_spawner())
                .expect_err("a zero bound is refused rather than read as unlimited");
            assert!(
                matches!(&error, HandoffError::Invalid(reason) if reason == &refusal),
                "{label}: the refusal says the bound must be non-zero: {error:?}"
            );
            assert!(
                led.parent_records().unwrap().is_empty(),
                "{label}: and refused before any record exists"
            );
            fs::remove_dir_all(&root).unwrap();
        }
    }

    #[test]
    fn review_bound_records_a_failed_review() {
        let root = temp("review-bound");
        let mut coordinator = coordinator(&root);
        let mut req = request();
        req.budget.max_review_bytes = 2;
        let mut spawner = Spawner {
            seen: None,
            events: VecDeque::from([Ok(ChildEvent::Complete {
                summary: b"ok".to_vec(),
            })]),
        };
        let result = coordinator
            .spawn(&root.join("child"), req, &mut spawner)
            .unwrap();
        let error = coordinator.review(&result, &mut LongReviewer).unwrap_err();
        assert!(matches!(
            error,
            HandoffError::BudgetExceeded { what: "review", .. }
        ));
        let records = coordinator.parent_records().unwrap();
        assert!(matches!(
            records.last(),
            Some(HandoffRecord::Failed {
                stage: FailureStage::Review,
                ..
            })
        ));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn request_rejects_parent_identity_and_oversized_input_before_journal() {
        let root = temp("invalid");
        let mut coordinator = coordinator(&root);
        let mut req = request();
        req.child_session = id("parent-1");
        let mut spawner = Spawner {
            seen: None,
            events: VecDeque::new(),
        };
        assert!(matches!(
            coordinator.spawn(&root.join("child"), req, &mut spawner),
            Err(HandoffError::Invalid(
                "child must have a fresh session identity"
            ))
        ));
        assert!(coordinator.parent_records().unwrap().is_empty());

        let mut req = request();
        req.task = vec![b'x'; 65 * 1024];
        assert!(matches!(
            coordinator.spawn(&root.join("child"), req, &mut spawner),
            Err(HandoffError::BudgetExceeded { what: "input", .. })
        ));
        assert!(coordinator.parent_records().unwrap().is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    /// The review prompt is bounded at **both** ends and at both of the
    /// two places it is checked, and neither had a fixture.
    ///
    /// `MAX_REVIEW_PROMPT_BYTES` is 16 KiB and the only `review_prompt`
    /// in this file's tests is `b"reject missing evidence"` — 26 bytes.
    /// Deleting the check in `HandoffRequest::validate` or the one in
    /// `review` leaves every test green, and the consequence is that an
    /// unbounded prompt is journaled: `ReviewStarted` carries it
    /// verbatim, so it is written to the parent journal and then handed
    /// to a fresh reviewer as context. A prompt is host-supplied text on
    /// the path that decides whether a child's work is accepted, so the
    /// bound belongs there rather than in the child's own budget — the
    /// child's `HandoffBudget` never sees it.
    ///
    /// The two sites are asserted separately because they guard
    /// different directions: `spawn` refuses a request whose prompt is
    /// already too big *before touching a journal*, while `review`
    /// refuses a result whose prompt grew too big, also before writing
    /// `ReviewStarted`.
    #[test]
    fn an_oversized_review_prompt_is_refused_before_any_journal_write() {
        /// A child stream that completes, so a legal request really does
        /// succeed rather than failing on an empty stream.
        fn fresh_spawner() -> Spawner {
            Spawner {
                seen: None,
                events: VecDeque::from([
                    Ok(ChildEvent::Output(b"answer".to_vec())),
                    Ok(ChildEvent::TurnComplete),
                    Ok(ChildEvent::Complete {
                        summary: b"summary".to_vec(),
                    }),
                ]),
            }
        }

        // --- site one: the request, before any spawn record ---------
        let root = temp("review-prompt-cap");
        let mut first = coordinator(&root);
        let mut spawner = fresh_spawner();
        let mut req = request();
        req.review_prompt = vec![b'p'; MAX_REVIEW_PROMPT_BYTES + 1];
        assert!(matches!(
            first.spawn(&root.join("child"), req, &mut spawner),
            Err(HandoffError::Invalid("review prompt exceeds handoff cap"))
        ));
        assert!(
            first.parent_records().unwrap().is_empty(),
            "an oversize prompt must leave no record behind: the bound is \
             about what is durable, not just what is returned"
        );

        // The accepted side: exactly the cap is legal, and it is the cap
        // and not some smaller number.
        let mut req = request();
        req.review_prompt = vec![b'p'; MAX_REVIEW_PROMPT_BYTES];
        assert!(
            first.spawn(&root.join("child"), req, &mut spawner).is_ok(),
            "a prompt of exactly MAX_REVIEW_PROMPT_BYTES is legal"
        );
        assert!(
            first
                .parent_records()
                .unwrap()
                .iter()
                .any(|record| matches!(record, HandoffRecord::Spawned { .. })),
            "and the spawn is journaled, so the accepted side is real"
        );
        fs::remove_dir_all(&root).unwrap();

        // --- site two: a result whose prompt grew past the cap ------
        // `spawn` runs one child stream and settles, so this is the
        // ordinary path to a completed result.
        let root = temp("review-prompt-cap-result");
        let mut coordinator = coordinator(&root);
        let mut spawner = fresh_spawner();
        let mut result = coordinator
            .spawn(&root.join("child"), request(), &mut spawner)
            .expect("a legal request spawns and settles");
        result.review_prompt = vec![b'p'; MAX_REVIEW_PROMPT_BYTES + 1];
        let mut reviewer = Reviewer { seen: None };
        assert!(
            matches!(
                coordinator.review(&result, &mut reviewer),
                Err(HandoffError::Invalid("review prompt exceeds handoff cap"))
            ),
            "a result whose prompt grew past the cap is refused"
        );
        assert!(
            reviewer.seen.is_none(),
            "and the reviewer is never handed an oversize prompt"
        );
        assert!(
            !coordinator
                .parent_records()
                .unwrap()
                .iter()
                .any(|record| matches!(record, HandoffRecord::ReviewStarted { .. })),
            "and no ReviewStarted is journaled for it"
        );

        // The accepted side on this path too: the cap, not a smaller
        // number, is what a result may carry.
        let mut result = coordinator
            .spawn(&root.join("child"), request(), &mut spawner)
            .expect("a legal request spawns and settles again");
        result.review_prompt = vec![b'p'; MAX_REVIEW_PROMPT_BYTES];
        let mut reviewer = Reviewer { seen: None };
        coordinator
            .review(&result, &mut reviewer)
            .expect("a prompt of exactly MAX_REVIEW_PROMPT_BYTES is legal");
        assert!(
            reviewer.seen.is_some(),
            "and the reviewer really received it"
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn wire_records_round_trip_without_free_text_delimiter_risk() {
        let record = HandoffRecord::Spawned {
            child_session: id("child with spaces"),
            task: b"a=b\nbytes".to_vec(),
            context: vec![0, 1, 255],
            budget: HandoffBudget::default(),
            depth: 2,
        };
        let encoded = encode_record(&record).unwrap();
        assert_eq!(decode_record(&encoded), Some(record.clone()));
        // A record written before depth stamping has no depth field
        // and decodes as depth 0, never as corrupt.
        let legacy = encoded
            .strip_suffix(b" depth=2")
            .expect("the stamp is the last field");
        match decode_record(legacy) {
            Some(HandoffRecord::Spawned { depth, .. }) => {
                assert_eq!(depth, 0, "pre-stamp records read as depth 0")
            }
            other => panic!("legacy record must decode, got {other:?}"),
        }
        // A coordinator whose own depth is at the cap stamps past it
        // and is refused at begin, before any journal write.
        let over_root = temp("wire-depth-cap");
        let mut over = coordinator(&over_root);
        over.parent_depth = MAX_HANDOFF_DEPTH;
        assert!(matches!(
            over.begin(&over_root.join("over"), request()),
            Err(HandoffError::Invalid(_))
        ));
        fs::remove_dir_all(over_root).unwrap();
    }

    /// A handoff fact this plugin wrote that cannot be read is
    /// corruption, not a fact to skip: a reader told "everything fine"
    /// about a journal that dropped a terminal is the one answer the
    /// workbench's worker view must never give. The other plugin's
    /// custom facts in the same journal are still ignored -- only ours
    /// are ours to read.
    #[test]
    fn a_malformed_handoff_record_fails_the_replay_instead_of_being_skipped() {
        use corelib::segments::{LockedSegmentWriter, SegmentConfig};
        use corelib::writer::WriteMode;

        let root = temp("malformed");
        let parent_dir = root.join("parent");
        {
            let mut coordinator = coordinator(&root);
            let mut spawner = Spawner {
                seen: None,
                events: VecDeque::from([Ok(ChildEvent::Complete {
                    summary: b"summary".to_vec(),
                })]),
            };
            coordinator
                .spawn(&root.join("child"), request(), &mut spawner)
                .expect("the handoff settles");
        }
        // The reader is honest about a journal it can read in full.
        let whole = read_records(&parent_dir, &id("parent-1")).expect("the handoff journal reads");
        assert!(!whole.is_empty(), "the settled handoff is there to lose");

        // One more fact, attributed to this plugin, carrying a body the
        // decoder cannot read.
        let (mut writer, _) = LockedSegmentWriter::create_or_recover_with_quota(
            &parent_dir,
            id("parent-1"),
            WriteMode::Strict,
            SegmentConfig {
                max_segment_bytes: 1 << 20,
            },
            corelib::quota::QuotaConfig {
                budget_bytes: u64::MAX,
            },
        )
        .expect("the raw writer reopens the same journal");
        let high_water = writer.high_water().expect("the journal has a high-water");
        let sequence = high_water.next().expect("the next sequence allocates");
        let mut payload = HANDOFF_SCHEMA.as_bytes().to_vec();
        payload.push(b'\n');
        payload.extend_from_slice(b"v=1 kind=spawned child=not-hex");
        writer
            .append(
                encode_envelope(&EventEnvelope {
                    session: id("parent-1"),
                    branch: branch("main"),
                    sequence,
                    parent: Some(high_water),
                    kind: EventKind::Custom,
                    call: None,
                    plugin: Some(PluginId::new(PLUGIN_ID).expect("static plugin id")),
                    schema: SchemaVersion::V0,
                    payload,
                })
                .as_bytes(),
            )
            .expect("the unreadable fact is durable");
        writer.commit().expect("the unreadable fact commits");
        drop(writer);

        // A reader must not answer with the records it could parse.
        let error = read_records(&parent_dir, &id("parent-1"))
            .expect_err("a malformed handoff fact fails the replay");
        assert!(
            matches!(error, HandoffError::Corrupt(_)),
            "the failure names corruption, not a partial answer: {error:?}"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn manifest_exposes_both_host_operations() {
        let manifest = manifest();
        assert_eq!(manifest.id.as_str(), PLUGIN_ID);
        assert_eq!(manifest.contributions.len(), 2);
        assert_eq!(descriptors().len(), 2);
    }

    /// Advertised metadata is not a callable tool: each descriptor is
    /// refused by name until a host stages this crate's manifest. The
    /// shipped fan-out parent does not stage it, so neither `subagent/spawn`
    /// nor `subagent/review` can reach a model in a session by accident.
    #[test]
    fn the_descriptors_are_refused_until_a_host_stages_the_manifest() {
        use pluginapi::approval::{CatalogError, ToolCatalog};
        use pluginapi::registry::{Activator, Disposable, Registry};

        for descriptor in descriptors() {
            let error = ToolCatalog::build(&Registry::new(), vec![descriptor.clone()])
                .expect_err("nothing committed this tool");
            assert!(
                matches!(&error, CatalogError::UnknownTool { name } if *name == descriptor.name),
                "{} must be refused as uncommitted: {error:?}",
                descriptor.name
            );
        }

        #[derive(Debug)]
        struct Nothing;
        impl Disposable for Nothing {
            fn describe(&self) -> String {
                "subagent metadata".to_string()
            }
            fn dispose(self: Box<Self>) -> Result<(), String> {
                Ok(())
            }
        }
        let manifest = manifest();
        let activators: Vec<Activator> = manifest
            .contributions
            .iter()
            .map(|_| -> Activator { Box::new(|| Ok(Box::new(Nothing) as Box<dyn Disposable>)) })
            .collect();
        let mut registry = Registry::new();
        let staged = registry
            .stage(manifest.id.clone(), manifest.contributions.clone())
            .expect("the manifest stages");
        registry
            .activate(staged, activators)
            .expect("the manifest activates");
        let catalog = ToolCatalog::build(&registry, descriptors())
            .expect("a host that stages the manifest may advertise the tools");
        for descriptor in descriptors() {
            assert!(
                catalog.get(&descriptor.name).is_some(),
                "{} is callable once a host stages the manifest",
                descriptor.name
            );
        }
    }

    /// The wedge `GoalLedger` and `QueueRun` both fixed: the writer's
    /// high-water advances before the quota settle commits, so a settle
    /// failure after a durable append must not leave the cursor behind
    /// and refuse every later sequence as a duplicate.
    #[test]
    fn a_settle_failure_after_a_durable_append_does_not_wedge_the_journal() {
        let root = temp("settle-wedge");
        let mut journal = HandoffJournal::open(
            &root.join("parent"),
            id("parent-1"),
            branch("main"),
            JournalConfig::default(),
        )
        .expect("parent journal opens");
        let record = HandoffRecord::ChildStarted {
            child_session: id("child-1"),
            parent_session: id("parent-1"),
            depth: 1,
        };
        journal.append(&record).expect("the first append commits");
        // A symlink beside the journal makes the settle rescan fail
        // deterministically after the next frame is already durable.
        std::os::unix::fs::symlink(root.join("parent"), root.join("foreign"))
            .expect("the fault lands under the quota root");
        let error = journal
            .append(&record)
            .expect_err("the settle must fail after the durable append");
        assert!(
            matches!(error, HandoffError::Journal(_)),
            "the failure is the writer's, not the caller's: {error:?}"
        );
        std::fs::remove_file(root.join("foreign")).expect("the fault clears");
        // The cursor must remember the committed frame: deriving the
        // next sequence from a stale field refuses it as a duplicate
        // for the rest of the run.
        journal
            .append(&record)
            .expect("the journal advances past the settle failure");
        journal.append(&record).expect("and keeps advancing");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Byte caps bind bytes: 200 two-byte chars must shrink to the
    /// 512-byte cap, and the cut lands on a char boundary.
    #[test]
    fn bounded_string_caps_bytes_not_chars() {
        let text: String = "\u{00e9}".repeat(200);
        assert_eq!(text.len(), 400);
        let cut = bounded_string(&text, 512);
        assert!(cut.len() <= 512, "byte cap holds: {}", cut.len());
        assert_eq!(cut.len(), 400, "400 bytes already fit, untouched");
        let big: String = "\u{00e9}".repeat(300);
        let cut = bounded_string(&big, 512);
        assert_eq!(cut.len(), 512, "512-byte cap at the boundary");
        assert!(cut.is_char_boundary(cut.len()));
        // The old chars().take(512) kept all 600 bytes here.
        assert!(big.len() > cut.len());
    }
}
