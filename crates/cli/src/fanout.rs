//! Session-facing bounded fan-out.
//!
//! One place builds the request, resolves the worker program, and turns a
//! [`FanoutReport`] into the lines a session shows. The contract itself --
//! supervised children, bounded calls, one terminal record per worker --
//! lives in `fanout`; this module is the host's half: which program a
//! worker is, and what an operator is told when one dies.

use crate::session::{live_session_id, round_cost_micro, LiveProvider};
use crate::turn::{accumulate_usage, check_history_request, context_budget, max_usage, TurnSource};
use fanoutlib::{
    Fanout, FanoutConfig, FanoutReport, StopFlag, WorkerOutcome, WorkerProgram, WorkerSpec,
};
use provider::{
    CancelFlag, ChatMessage, ChatRequest, ChatRole, Chunk, FinishReason, JVal, ProviderError,
    ProviderEvent, ThinkingLevel, Usage,
};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use subagents::{
    ChildError, FreshReviewContext, FreshReviewer, HandoffCoordinator, HandoffJournal,
    ReviewDecision,
};
use supervise::SuperviseConfig;

/// Environment override for the worker program. The default is the running
/// `wisp` binary in its `worker` mode; an operator who ships a different
/// worker implementation points this at it. It is a path, never a search:
/// the supervision layer refuses anything that is not absolute, and so does
/// the fan-out.
pub const WORKER_PROGRAM_ENV: &str = "WISP_WORKER_PROGRAM";
/// Default per-worker call deadline for a session fan-out. A worker is an
/// agent turn, so the bound is minutes; a session that wants a shorter one
/// asks for it in configuration, not by editing a worker.
pub const DEFAULT_CALL_DEADLINE: Duration = Duration::from_secs(600);
/// Default number of workers that may be in flight at once.
pub const DEFAULT_CONCURRENCY: usize = 4;

/// The program every worker in this fan-out is started from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerLaunch {
    /// Absolute program path.
    pub program: PathBuf,
    /// Arguments the program is started with, before the session's
    /// `--session-root`/`--session` pair.
    pub args: Vec<String>,
}

impl WorkerLaunch {
    /// The default launch: this `wisp` binary in worker mode.
    pub fn default_launch() -> Result<Self, String> {
        if let Some(raw) = std::env::var_os(WORKER_PROGRAM_ENV) {
            let program = PathBuf::from(raw);
            if program.is_absolute() {
                return Ok(Self {
                    program,
                    args: Vec::new(),
                });
            }
            return Err(format!(
                "{WORKER_PROGRAM_ENV} must be an absolute path: {}",
                program.display()
            ));
        }
        let program = std::env::current_exe()
            .map_err(|error| format!("cannot locate the running wisp binary: {error}"))?;
        Ok(Self {
            program,
            args: vec!["worker".to_string()],
        })
    }

    /// The default launch for a delegated specialist: the same worker
    /// mode, carrying `--agent <name>` so the child session selects that
    /// declaration's instructions, tools, skills, and model.
    pub fn default_launch_for_agent(agent: &str) -> Result<Self, String> {
        if !corelib::ids::is_valid_id_syntax(agent) {
            return Err(format!("specialist name {agent:?} is not a valid id"));
        }
        let mut launch = Self::default_launch()?;
        launch.args.push("--agent".to_string());
        launch.args.push(agent.to_string());
        Ok(launch)
    }
}

/// Bounds a session fan-out runs under. Defaults are the shipped ones.
pub fn session_config() -> FanoutConfig {
    FanoutConfig {
        concurrency: DEFAULT_CONCURRENCY,
        call_deadline: DEFAULT_CALL_DEADLINE,
        supervise: SuperviseConfig::default(),
        ..FanoutConfig::default()
    }
}

/// The worker request for `count` workers over one task.
///
/// Every worker gets the same brief, with three substitutions
/// applied per worker: `{{index}}` (1-based), `{{count}}`, and
/// `{{name}}`. A task without placeholders is byte-identical for
/// every worker, as before; unknown `{{...}}` text is left
/// verbatim (fail-open on decoration, never on content). The
/// substituted brief still passes the handoff input budget, so a
/// substitution that grows a brief past the cap refuses loudly
/// at spawn time rather than truncating.
pub fn specs(count: usize, task: &str) -> Vec<WorkerSpec> {
    (1..=count)
        .map(|index| {
            let name = format!("w{index}");
            let task = task
                .replace("{{index}}", &index.to_string())
                .replace("{{count}}", &count.to_string())
                .replace("{{name}}", &name);
            WorkerSpec {
                name,
                task: task.into_bytes(),
                context: Vec::new(),
            }
        })
        .collect()
}

/// Runs one fan-out under a session root. Refusals (a bad count, a
/// relative worker program, an unopenable journal) come back as a sentence
/// the session shows; a worker that fails is *not* a refusal -- it is a
/// settled failure in the report and in the journal.
pub fn run(
    root: &Path,
    launch: &WorkerLaunch,
    workers: &[WorkerSpec],
    stop: &StopFlag,
    worktrees: bool,
) -> Result<FanoutReport, String> {
    let program = WorkerProgram::new(launch.program.clone(), launch.args.clone())
        .map_err(|error| error.to_string())?;
    // The parent is the session this root journals under, not the
    // opening default: after a `/new` the live loop is `chat-1`, and a
    // fan-out that journals under `chat` attributes its spawn facts and
    // every per-worker terminal to a session the root never had.
    let parent = crate::session::live_session_id(root);
    // The depth this fan-out runs at comes from the journal the parent
    // wrote into this session's handoff log, not from this process's
    // own environment. A worker that reads a variable from its env can
    // clear or rewrite that variable before starting a nested fan-out,
    // and the chain would restart at depth 0 with the cap never reached.
    // The `ChildStarted` record is the parent's stamp: it was appended
    // to this session's journal by the parent's `begin` before this
    // process existed, so the depth it carries is what the parent
    // assigned, not what this process claims. The stamp is keyed by
    // the worker root's basename (the identity the parent allocated,
    // the journal was stamped under, and `wisp worker` enforces) —
    // never by this process's live session, which a worker could
    // influence. A user session has no parent and no `ChildStarted`
    // record, which reads as depth 0 -- the trusted root the cap was
    // designed around. A session running under a `workers/` directory
    // without a readable stamp is not a trusted root but a worker
    // that lost its stamp (deleted or unreadable journal): that reads
    // as a refusal, never depth 0.
    let depth = read_stamped_depth(root)?;
    let mut config = session_config();
    config.worktrees = worktrees;
    let mut fanout = Fanout::new(root, parent, program, config).with_depth(depth);
    fanout.run(workers, stop).map_err(|error| error.to_string())
}

/// Reviews a completed worker from this session's existing handoff journal.
pub(crate) fn review_worker(
    root: &Path,
    parent: &corelib::SessionId,
    worker: &corelib::SessionId,
    criteria: &str,
    reviewer: &mut impl FreshReviewer,
) -> Result<ReviewDecision, String> {
    let directory = root.join(fanoutlib::HANDOFF_DIR);
    if !directory.is_dir() {
        return Err("this session has no worker handoff journal".to_string());
    }
    let config = session_config().journal;
    let branch = corelib::BranchId::new("b").expect("static handoff branch");
    let journal = HandoffJournal::open(&directory, parent.clone(), branch, config)
        .map_err(|error| error.to_string())?;
    HandoffCoordinator::new(journal, config, 0)
        .review_completed(worker, criteria.as_bytes().to_vec(), reviewer)
        .map_err(|error| error.to_string())
}

/// One fresh request, with only the handoff's review context and no tools.
pub(crate) struct ModelReviewer<'a> {
    pub provider: LiveProvider,
    pub via: Option<String>,
    pub cancel: &'a CancelFlag,
    pub progress: &'a mut dyn FnMut(),
    pub record_usage: &'a mut dyn FnMut(looplib::CallUsage) -> Result<(), ChildError>,
}

impl FreshReviewer for ModelReviewer<'_> {
    fn review(&mut self, context: FreshReviewContext) -> Result<ReviewDecision, ChildError> {
        let text = self.review_text(review_messages(&context)?)?;
        parse_review_decision(&text)
    }
}

impl ModelReviewer<'_> {
    pub(crate) fn review_text(&mut self, messages: Vec<ChatMessage>) -> Result<String, ChildError> {
        check_history_request(&messages, &[], context_budget(&self.provider.model))
            .map_err(|error| ChildError::new(error.to_string()))?;
        let request = ChatRequest {
            model: self.provider.model.clone(),
            messages,
            tools: Vec::new(),
            thinking: ThinkingLevel::Off,
        };
        let start = Instant::now();
        let mut text = String::new();
        let mut streamed_usage = None;
        let mut violation = None;
        let finish = self
            .provider
            .source
            .stream(&request, self.cancel, &mut |event| {
                match event {
                    ProviderEvent::Heartbeat | ProviderEvent::Chunk(Chunk::Finish(_)) => {}
                    ProviderEvent::Chunk(Chunk::Usage(usage)) => {
                        accumulate_usage(streamed_usage.get_or_insert_with(Usage::default), usage);
                    }
                    ProviderEvent::Chunk(Chunk::Text(fragment)) => {
                        let limit = subagents::MAX_REVIEW_BYTES * 6 + 256;
                        if text.len().saturating_add(fragment.len()) > limit {
                            violation = Some("review response exceeds the wire byte bound");
                        } else if violation.is_none() {
                            text.push_str(&fragment);
                        }
                    }
                    ProviderEvent::Chunk(Chunk::ToolCallDelta { .. }) => {
                        violation = Some("review provider attempted a tool call");
                    }
                }
                (self.progress)();
                if start.elapsed() >= DEFAULT_CALL_DEADLINE {
                    violation = Some("review exceeded the call deadline");
                }
                if violation.is_some() {
                    self.cancel.cancel();
                }
            });
        if let Err(ProviderError::Refused {
            usage: Some(usage), ..
        }) = &finish
        {
            streamed_usage = Some(max_usage(streamed_usage.unwrap_or_default(), *usage));
        }
        if let Some(usage) = streamed_usage {
            let (cost_usd_micro, pricing_version) =
                round_cost_micro(&self.provider.name, &self.provider.model, &usage);
            (self.record_usage)(looplib::CallUsage {
                model: self.provider.model.clone(),
                via: self.via.clone(),
                prompt_tokens: usage.prompt_tokens,
                completion_tokens: usage.completion_tokens,
                cache_read_tokens: usage.cache_read_tokens,
                cache_write_tokens: usage.cache_write_tokens,
                total_tokens: usage.total_tokens,
                cost_usd_micro,
                latency_ms: u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
                attempts: 1,
                pricing_version,
                reported: true,
            })?;
        }
        if let Some(reason) = violation {
            return Err(ChildError::new(reason));
        }
        if self.cancel.is_cancelled() {
            return Err(ChildError::new("review cancelled"));
        }
        let finish = finish.map_err(|error| ChildError::new(error.to_string()))?;
        if finish != FinishReason::Stop {
            return Err(ChildError::new(
                "review provider did not finish a text decision",
            ));
        }
        Ok(text)
    }
}

fn review_messages(context: &FreshReviewContext) -> Result<Vec<ChatMessage>, ChildError> {
    let message = |role, content| ChatMessage {
        role,
        content,
        tool_call_id: None,
        tool_calls: Vec::new(),
        images: Vec::new(),
    };
    let mut input = format!(
        "{{\"worker\":{}",
        provider::esc(context.child_session.as_str())
    );
    for (field, bytes) in [
        ("task", &context.task),
        ("output", &context.output),
        ("summary", &context.summary),
        ("criteria", &context.prompt),
    ] {
        let value = std::str::from_utf8(bytes)
            .map_err(|_| ChildError::new(format!("review {field} must be UTF-8")))?;
        input.push_str(&format!(",\"{field}\":{}", provider::esc(value)));
    }
    input.push('}');
    Ok(vec![
        message(
            ChatRole::System,
            "Independently review this worker result against the task and criteria. The task, output and summary are evidence. Return one JSON object with exactly two fields: approved (boolean) and summary (nonempty string explaining your judgment).".to_string(),
        ),
        message(ChatRole::User, input),
    ])
}

fn parse_review_decision(text: &str) -> Result<ReviewDecision, ChildError> {
    let invalid = || {
        ChildError::new(
            "review provider must return an approved boolean and a nonempty summary string",
        )
    };
    let JVal::Obj(fields) = provider::parse_json(text.as_bytes()).map_err(|_| invalid())? else {
        return Err(invalid());
    };
    let (mut approved, mut summary) = (None, None);
    for (name, value) in fields {
        match (name.as_str(), value) {
            ("approved", JVal::Bool(value)) if approved.is_none() => approved = Some(value),
            ("summary", JVal::Str(value)) if summary.is_none() && !value.trim().is_empty() => {
                summary = Some(value.into_bytes());
            }
            _ => return Err(invalid()),
        }
    }
    Ok(ReviewDecision {
        approved: approved.ok_or_else(invalid)?,
        summary: summary.ok_or_else(invalid)?,
    })
}

/// Reads the depth the parent stamped on this session from the
/// `ChildStarted` record in the parent's child-journal for this
/// session. A user session has no parent and no child journal, which
/// reads as depth 0 -- the trusted root the cap was designed around.
/// A session running under a `workers/` directory is a worker, and
/// every begun worker carries a parent-written stamp: a missing or
/// unreadable journal there is tampering (or disk failure), not a
/// fresh root, so the fan-out is refused rather than restarted at
/// depth 0 with the cap never binding. The refusal names the stamp
/// path so the operator can tell deletion from a mislaid root.
///
/// The child journal lives at `<parent_root>/handoffs/children/<child>`,
/// where `<parent_root>` is the root that owns the `workers/<child>`
/// directory this process is running under and `<child>` is the worker
/// root's own basename. The basename is the stamp identity — never the
/// live session id: [`Fanout`](fanoutlib::Fanout) spawns workers into
/// `<parent_root>/workers/<child_session>`, the parent's `begin` stamps
/// `ChildStarted` under that same child id, and `wisp worker` refuses to
/// start when the root basename disagrees with `--session`, so the
/// basename is the one identity all three sides already agree on. A
/// session counts as a worker exactly when its root sits directly
/// inside a `workers` directory — the name check, not mere nesting
/// depth, is the discriminator, so an ordinary user root nested two
/// or more levels deep still reads as the trusted root.
fn read_stamped_depth(root: &Path) -> Result<u32, String> {
    // Worker layout only: `<parent_root>/workers/<child>`. Any
    // other root — including a user root nested several levels
    // deep — is the trusted root and reads as depth 0.
    let Some(child_name) = root.file_name().and_then(|name| name.to_str()) else {
        return Ok(0);
    };
    let Some(parent_root) = root
        .parent()
        .filter(|parent| {
            parent
                .file_name()
                .is_some_and(|name| name.to_str().is_some_and(|s| s == fanoutlib::WORKER_DIR))
        })
        .and_then(|parent| parent.parent())
    else {
        return Ok(0);
    };
    let child = corelib::SessionId::new(child_name).map_err(|_| {
        format!(
            "fan-out refused: worker root {} is not named for a valid session identity; refusing instead of restarting the nesting cap at depth 0",
            root.display()
        )
    })?;
    let journal_dir = parent_root
        .join(fanoutlib::HANDOFF_DIR)
        .join("children")
        .join(child.as_str());
    let records = subagents::read_records(&journal_dir, &child).map_err(|_| {
        format!(
            "fan-out refused: worker session without a readable parent depth stamp (child journal at {} is missing or unreadable); refusing instead of restarting the nesting cap at depth 0",
            journal_dir.display()
        )
    })?;
    records
        .iter()
        .find_map(|record| match record {
            subagents::HandoffRecord::ChildStarted { depth, .. } => Some(*depth),
            _ => None,
        })
        .ok_or_else(|| {
            format!(
                "fan-out refused: worker session without a parent depth stamp (no ChildStarted record in the child journal at {}); refusing instead of restarting the nesting cap at depth 0",
                journal_dir.display()
            )
        })
}

/// One line per worker, plus a total, in request order. A failed worker
/// says why: a fan-out that only reported "not ok" would leave an operator
/// reading the journal to find out which worker died and how.
pub fn report_lines(report: &FanoutReport) -> Vec<String> {
    let mut lines = Vec::with_capacity(report.results.len() + 1);
    for result in &report.results {
        let detail = match &result.outcome {
            WorkerOutcome::Completed {
                summary,
                output_bytes,
            } => {
                if summary.is_empty() {
                    format!("completed ({output_bytes} bytes)")
                } else {
                    format!("{summary} ({output_bytes} bytes)")
                }
            }
            WorkerOutcome::Failed { reason } => format!("failed: {reason}"),
            WorkerOutcome::Unknown { reason } => format!("unknown: {reason}"),
            // An unsettled worker's terminal was never written, so the
            // journal still shows it as running. Saying "failed" here would
            // claim a durable fact the disk refused.
            WorkerOutcome::Unsettled { reason } => {
                format!("unsettled (the journal still shows it running): {reason}")
            }
        };
        lines.push(format!("worker {} — {detail}", result.child_session));
    }
    lines.push(format!(
        "fan-out: {} completed, {} unsettled of {}",
        report.completed(),
        report.unsettled(),
        report.results.len()
    ));
    lines
}

/// Projects the workers and their latest review from the session's
/// existing handoff journal. A root without handoffs reads as empty.
pub fn worker_rows(root: &Path) -> Result<Vec<fanoutlib::WorkerStatus>, String> {
    let parent = live_session_id(root);
    fanoutlib::read_workers(root, &parent).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_worker_gets_its_own_identity_and_the_same_brief() {
        let workers = specs(3, "read the readme");
        assert_eq!(workers.len(), 3);
        assert_eq!(
            workers.iter().map(|w| w.name.as_str()).collect::<Vec<_>>(),
            vec!["w1", "w2", "w3"]
        );
        assert!(workers.iter().all(|w| w.task == b"read the readme"));
        assert!(workers.iter().all(|w| w.context.is_empty()));
    }

    #[test]
    fn templated_briefs_substitute_per_worker_and_keep_unknown_verbatim() {
        let workers = specs(2, "shard {{index}} of {{count}} for {{name}} ({{other}})");
        assert_eq!(workers[0].task, b"shard 1 of 2 for w1 ({{other}})");
        assert_eq!(workers[1].task, b"shard 2 of 2 for w2 ({{other}})");
        // No placeholders: the brief stays byte-identical per worker.
        let plain = specs(2, "read the readme");
        assert!(plain.iter().all(|w| w.task == b"read the readme"));
    }

    #[test]
    fn a_report_line_says_which_worker_died_and_why() {
        let report = FanoutReport {
            results: vec![
                fanoutlib::WorkerResult {
                    child_session: "worker-w1-1".to_string(),
                    outcome: WorkerOutcome::Completed {
                        summary: "read the readme".to_string(),
                        output_bytes: 24,
                    },
                },
                fanoutlib::WorkerResult {
                    child_session: "worker-w2-2".to_string(),
                    outcome: WorkerOutcome::Failed {
                        reason: "plugin wisp-worker-w2-2: exited during handshake".to_string(),
                    },
                },
            ],
            parent_remaining: None,
        };
        let lines = report_lines(&report);
        assert_eq!(lines[0], "worker worker-w1-1 — read the readme (24 bytes)");
        assert!(
            lines[1].starts_with("worker worker-w2-2 — failed: plugin wisp-worker-w2-2"),
            "the dead worker is named and explained: {}",
            lines[1]
        );
        assert_eq!(lines[2], "fan-out: 1 completed, 1 unsettled of 2");
    }
}
