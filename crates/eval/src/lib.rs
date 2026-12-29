//! Recorded-fixture regression evals, per provider and model.
//!
//! A fixture records the provider event stream a model once produced
//! plus the normalized event sequence the loop must emit for it. The
//! gate replays each fixture through a real [`AgentLoop`](eve_loop)
//! and requires an exact sequence match: a model swap that regresses
//! behavior fails the eval. Deterministic throughout — replay never
//! retries, a mismatch is signal, and corrupt fixtures fail closed.
//!
//! Observed-sequence elements (journal order, call ids normalized by
//! first appearance so raw ids never leak into expectations):
//! assistant text hashes, tool admissions by name, tool output
//! hashes, settlement discriminants, turn markers, then the terminal
//! outcome plus settled/failed/denied/turn counts. Denials journal
//! nothing upstream, so they surface only in counts — by loop
//! contract, not eval choice.

use std::collections::HashMap;
use std::collections::VecDeque;
use std::path::Path;

use corelib::ids::PluginId;
use corelib::journal::ReplayItem;
use corelib::quota::QuotaConfig;
use corelib::segments::{replay_session_dir, AdmissionConfig, SegmentConfig};
use corelib::{BranchId, EventEnvelope, EventKind, SchemaVersion, SessionId};
use looplib::{
    AgentLoop, ExecutorCtx, LoopConfig, Provider, ProviderEvent, RunOutcome, RunReport, ToolError,
    ToolExecutor, TurnMarker, TurnOutcome,
};
use pluginapi::approval::{ApprovalPolicy, ParamSchema, PolicyRule, ToolCatalog, ToolDescriptor};
use pluginapi::registry::{Activator, Contribution, ContributionKind, Disposable, Registry};

/// Fixture envelope magic: 8 bytes.
pub const MAGIC: &[u8; 8] = b"EVEEVL01";
/// Fixture envelope version.
pub const VERSION: u16 = 1;
/// Max fixture file bytes.
pub const MAX_FIXTURE_BYTES: usize = 1 << 16;
/// Max fixtures per suite run: bounded fan-out, never implicit.
pub const MAX_FIXTURES: usize = 256;

/// FNV-1a-64: deterministic content hashing with no new deps, same
/// discipline as `session_state`. Collision resistance is not
/// required — fixtures compare within one suite, not across
/// adversaries.
fn fnv(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

/// One recorded provider input step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScriptEvent {
    Text(Vec<u8>),
    ToolCall {
        id: String,
        name: String,
        args: Vec<u8>,
    },
    TurnEnd,
    RunEnd,
}

/// One normalized observable the loop must emit, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExpectEvent {
    /// Assistant text chunk hash (`Message`, no call).
    TextHash(u64),
    /// Tool admission by name (`CallAdmitted` payload's first line is
    /// `tool={name}`; a second line, when present, carries the call's
    /// arguments).
    Admit(String),
    /// Tool output hash, call normalized by first appearance.
    Output { call: u32, hash: u64 },
    /// Settlement discriminant byte, call normalized likewise.
    Settled { call: u32, discriminant: u8 },
    /// Turn-boundary marker.
    Turn,
    /// Terminal outcome tag: 1=Completed, 2=Cancelled, 3=TurnLimit,
    /// 4=QuotaExhausted, 0=none (run errored before reporting).
    Outcome(u8),
    /// Terminal counts: turns, settled, failed, denied.
    /// `RunReport::calls_unknown` is deliberately excluded: on this
    /// harness unknown settlement also journals a `CallSettled`
    /// frame, so it is pinned by `Settled { discriminant: 2 }`,
    /// never silently dropped.
    Counts {
        turns: u32,
        settled: u32,
        failed: u32,
        denied: u32,
    },
}

impl core::fmt::Display for ExpectEvent {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::TextHash(hash) => write!(f, "text_hash:{hash:016x}"),
            Self::Admit(name) => write!(f, "admit:{name}"),
            Self::Output { call, hash } => {
                write!(f, "output:call={call}:hash={hash:016x}")
            }
            Self::Settled { call, discriminant } => {
                write!(f, "settled:call={call}:discriminant={discriminant}")
            }
            Self::Turn => write!(f, "turn"),
            Self::Outcome(tag) => write!(f, "outcome:{tag}"),
            Self::Counts {
                turns,
                settled,
                failed,
                denied,
            } => write!(
                f,
                "counts:turns={turns}:settled={settled}:failed={failed}:denied={denied}"
            ),
        }
    }
}

/// A recorded fixture: who produced it, what they sent, what the
/// loop must emit. `catalog_tools` are committed to the session
/// catalog; script calls naming other tools are gate-denied (denials
/// journal nothing, so they pin only `Counts.denied`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fixture {
    pub provider: String,
    pub model: String,
    pub catalog_tools: Vec<String>,
    pub script: Vec<ScriptEvent>,
    pub expect: Vec<ExpectEvent>,
}

/// Fixture failures: every variant fails the gate, never skips it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EvalError {
    BadMagic,
    UnsupportedVersion { got: u16 },
    Truncated,
    TrailingBytes { len: usize },
    Oversize { len: usize },
    EmptyProvider,
    EmptyModel,
    BadTag { section: &'static str, tag: u8 },
    TooManyFixtures { count: usize },
    Harness(String),
}

impl core::fmt::Display for EvalError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::BadMagic => write!(f, "eval fixture: bad magic"),
            Self::UnsupportedVersion { got } => {
                write!(f, "eval fixture: unsupported version {got}")
            }
            Self::Truncated => write!(f, "eval fixture: truncated"),
            Self::TrailingBytes { len } => {
                write!(f, "eval fixture: {len} trailing bytes")
            }
            Self::Oversize { len } => write!(f, "eval fixture: {len} bytes over cap"),
            Self::EmptyProvider => write!(f, "eval fixture: empty provider"),
            Self::EmptyModel => write!(f, "eval fixture: empty model"),
            Self::BadTag { section, tag } => {
                write!(f, "eval fixture: bad {section} tag {tag}")
            }
            Self::TooManyFixtures { count } => {
                write!(f, "eval suite: {count} fixtures over cap {MAX_FIXTURES}")
            }
            Self::Harness(detail) => write!(f, "eval harness: {detail}"),
        }
    }
}

impl std::error::Error for EvalError {}

fn put_str(out: &mut Vec<u8>, text: &str) -> Result<(), EvalError> {
    if text.len() > u16::MAX as usize {
        return Err(EvalError::Oversize { len: text.len() });
    }
    out.extend_from_slice(&(text.len() as u16).to_le_bytes());
    out.extend_from_slice(text.as_bytes());
    Ok(())
}

fn put_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(bytes);
}

struct Reader<'a> {
    bytes: &'a [u8],
}

impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8], EvalError> {
        if self.bytes.len() < len {
            return Err(EvalError::Truncated);
        }
        let (head, tail) = self.bytes.split_at(len);
        self.bytes = tail;
        Ok(head)
    }

    fn u8(&mut self) -> Result<u8, EvalError> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, EvalError> {
        Ok(u16::from_le_bytes(
            self.take(2)?.try_into().expect("2 bytes"),
        ))
    }

    fn u32(&mut self) -> Result<u32, EvalError> {
        Ok(u32::from_le_bytes(
            self.take(4)?.try_into().expect("4 bytes"),
        ))
    }

    fn u64(&mut self) -> Result<u64, EvalError> {
        Ok(u64::from_le_bytes(
            self.take(8)?.try_into().expect("8 bytes"),
        ))
    }

    fn text(&mut self) -> Result<String, EvalError> {
        let len = self.u16()? as usize;
        let bytes = self.take(len)?;
        String::from_utf8(bytes.to_vec()).map_err(|_| EvalError::Truncated)
    }

    fn raw(&mut self) -> Result<Vec<u8>, EvalError> {
        let len = self.u32()? as usize;
        Ok(self.take(len)?.to_vec())
    }

    /// Bounds a decoded element count: every element consumes at
    /// least one byte, so a count above the remaining length is
    /// corruption, refused before any allocation. Without this a
    /// 4-byte `u32::MAX` count would attempt a multi-GB
    /// `with_capacity` before the first `Truncated` check fires.
    fn bounded_count(&self, count: usize) -> Result<usize, EvalError> {
        if count > self.bytes.len() {
            return Err(EvalError::Truncated);
        }
        Ok(count)
    }
}

fn encode_script(out: &mut Vec<u8>, script: &[ScriptEvent]) -> Result<(), EvalError> {
    out.extend_from_slice(&(script.len() as u32).to_le_bytes());
    for event in script {
        match event {
            ScriptEvent::Text(bytes) => {
                out.push(1);
                put_bytes(out, bytes);
            }
            ScriptEvent::ToolCall { id, name, args } => {
                out.push(2);
                put_str(out, id)?;
                put_str(out, name)?;
                put_bytes(out, args);
            }
            ScriptEvent::TurnEnd => out.push(3),
            ScriptEvent::RunEnd => out.push(4),
        }
    }
    Ok(())
}

fn decode_script(reader: &mut Reader<'_>) -> Result<Vec<ScriptEvent>, EvalError> {
    let raw = reader.u32()? as usize;
    let count = reader.bounded_count(raw)?;
    let mut script = Vec::new();
    for _ in 0..count {
        match reader.u8()? {
            1 => script.push(ScriptEvent::Text(reader.raw()?)),
            2 => script.push(ScriptEvent::ToolCall {
                id: reader.text()?,
                name: reader.text()?,
                args: reader.raw()?,
            }),
            3 => script.push(ScriptEvent::TurnEnd),
            4 => script.push(ScriptEvent::RunEnd),
            tag => {
                return Err(EvalError::BadTag {
                    section: "script",
                    tag,
                })
            }
        }
    }
    Ok(script)
}

fn encode_expect(out: &mut Vec<u8>, expect: &[ExpectEvent]) -> Result<(), EvalError> {
    out.extend_from_slice(&(expect.len() as u32).to_le_bytes());
    for event in expect {
        match event {
            ExpectEvent::TextHash(hash) => {
                out.push(1);
                out.extend_from_slice(&hash.to_le_bytes());
            }
            ExpectEvent::Admit(name) => {
                out.push(2);
                put_str(out, name)?;
            }
            ExpectEvent::Output { call, hash } => {
                out.push(3);
                out.extend_from_slice(&call.to_le_bytes());
                out.extend_from_slice(&hash.to_le_bytes());
            }
            ExpectEvent::Settled { call, discriminant } => {
                out.push(4);
                out.extend_from_slice(&call.to_le_bytes());
                out.push(*discriminant);
            }
            ExpectEvent::Turn => out.push(5),
            ExpectEvent::Outcome(tag) => {
                out.push(6);
                out.push(*tag);
            }
            ExpectEvent::Counts {
                turns,
                settled,
                failed,
                denied,
            } => {
                out.push(7);
                out.extend_from_slice(&turns.to_le_bytes());
                out.extend_from_slice(&settled.to_le_bytes());
                out.extend_from_slice(&failed.to_le_bytes());
                out.extend_from_slice(&denied.to_le_bytes());
            }
        }
    }
    Ok(())
}

fn decode_expect(reader: &mut Reader<'_>) -> Result<Vec<ExpectEvent>, EvalError> {
    let raw = reader.u32()? as usize;
    let count = reader.bounded_count(raw)?;
    let mut expect = Vec::new();
    for _ in 0..count {
        match reader.u8()? {
            1 => expect.push(ExpectEvent::TextHash(reader.u64()?)),
            2 => expect.push(ExpectEvent::Admit(reader.text()?)),
            3 => expect.push(ExpectEvent::Output {
                call: reader.u32()?,
                hash: reader.u64()?,
            }),
            4 => expect.push(ExpectEvent::Settled {
                call: reader.u32()?,
                discriminant: reader.u8()?,
            }),
            5 => expect.push(ExpectEvent::Turn),
            6 => expect.push(ExpectEvent::Outcome(reader.u8()?)),
            7 => expect.push(ExpectEvent::Counts {
                turns: reader.u32()?,
                settled: reader.u32()?,
                failed: reader.u32()?,
                denied: reader.u32()?,
            }),
            tag => {
                return Err(EvalError::BadTag {
                    section: "expect",
                    tag,
                })
            }
        }
    }
    Ok(expect)
}

impl Fixture {
    /// Serializes to a fixture file image.
    pub fn encode(&self) -> Result<Vec<u8>, EvalError> {
        if self.provider.is_empty() {
            return Err(EvalError::EmptyProvider);
        }
        if self.model.is_empty() {
            return Err(EvalError::EmptyModel);
        }
        let mut out = Vec::new();
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&VERSION.to_le_bytes());
        put_str(&mut out, &self.provider)?;
        put_str(&mut out, &self.model)?;
        out.extend_from_slice(&(self.catalog_tools.len() as u32).to_le_bytes());
        for tool in &self.catalog_tools {
            put_str(&mut out, tool)?;
        }
        encode_script(&mut out, &self.script)?;
        encode_expect(&mut out, &self.expect)?;
        if out.len() > MAX_FIXTURE_BYTES {
            return Err(EvalError::Oversize { len: out.len() });
        }
        Ok(out)
    }

    /// Parses a fixture file image; corrupt files fail, never skip.
    pub fn decode(bytes: &[u8]) -> Result<Self, EvalError> {
        if bytes.len() > MAX_FIXTURE_BYTES {
            return Err(EvalError::Oversize { len: bytes.len() });
        }
        let mut reader = Reader { bytes };
        if reader.take(MAGIC.len())? != MAGIC {
            return Err(EvalError::BadMagic);
        }
        let version = reader.u16()?;
        if version != VERSION {
            return Err(EvalError::UnsupportedVersion { got: version });
        }
        let provider = reader.text()?;
        let model = reader.text()?;
        if provider.is_empty() {
            return Err(EvalError::EmptyProvider);
        }
        if model.is_empty() {
            return Err(EvalError::EmptyModel);
        }
        let raw_tools = reader.u32()? as usize;
        let tools = reader.bounded_count(raw_tools)?;
        let mut catalog_tools = Vec::new();
        for _ in 0..tools {
            catalog_tools.push(reader.text()?);
        }
        let script = decode_script(&mut reader)?;
        let expect = decode_expect(&mut reader)?;
        if !reader.bytes.is_empty() {
            return Err(EvalError::TrailingBytes {
                len: reader.bytes.len(),
            });
        }
        Ok(Self {
            provider,
            model,
            catalog_tools,
            script,
            expect,
        })
    }

    /// Saves to `path` for file-round-trip coverage.
    pub fn save(&self, path: &Path) -> Result<(), EvalError> {
        let bytes = self.encode()?;
        std::fs::write(path, bytes).map_err(|e| EvalError::Harness(format!("save: {e}")))?;
        Ok(())
    }

    /// Loads from `path`; I/O failure fails the gate like corruption.
    pub fn load(path: &Path) -> Result<Self, EvalError> {
        let bytes = std::fs::read(path).map_err(|e| EvalError::Harness(format!("load: {e}")))?;
        Self::decode(&bytes)
    }
}

#[derive(Debug)]
struct EchoExecutor;

impl ToolExecutor for EchoExecutor {
    fn execute(
        &mut self,
        _ctx: &ExecutorCtx,
        _name: &str,
        args: &[u8],
    ) -> Result<Vec<u8>, ToolError> {
        Ok(args.to_vec())
    }
}

#[derive(Debug)]
struct ScriptedProvider {
    events: VecDeque<ProviderEvent>,
}

impl Provider for ScriptedProvider {
    fn poll(&mut self, _now_ms: u64) -> ProviderEvent {
        self.events.pop_front().unwrap_or(ProviderEvent::TurnEnd)
    }

    fn cancel(&mut self) {}
}

#[derive(Debug)]
struct NullHandle;

impl Disposable for NullHandle {
    fn describe(&self) -> String {
        "eval-fixture".to_string()
    }

    fn dispose(self: Box<Self>) -> Result<(), String> {
        Ok(())
    }
}

fn outcome_tag(outcome: Option<RunOutcome>) -> u8 {
    match outcome {
        None => 0,
        Some(RunOutcome::Completed) => 1,
        Some(RunOutcome::Cancelled) => 2,
        Some(RunOutcome::TurnLimit) => 3,
        Some(RunOutcome::QuotaExhausted) => 4,
        Some(RunOutcome::Failed) => 5,
    }
}

/// One normalized observable plus where it came from: the journal
/// sequence of the source frame (`None` for the derived tail) and the
/// frame tag (`message`, `call_admitted`, `call_settled`, `turn`, or
/// the derived `outcome`/`counts`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TracedEvent {
    pub event: ExpectEvent,
    pub sequence: Option<u64>,
    pub frame: &'static str,
}

/// Builds the traced projection of a journal's frames in journal order,
/// with call ids normalized by first appearance. Both the fixture
/// observation and the replay-diff recorded side call this one
/// normalization — there is no second one.
fn project_session(dir: &Path, session: &SessionId) -> Result<Vec<TracedEvent>, EvalError> {
    let mut out = Vec::new();
    let mut calls: HashMap<String, u32> = HashMap::new();
    let visit_result = replay_session_dir(dir, session, |item| {
        let ReplayItem::Record(record) = item else {
            return true;
        };
        project_record(record.event(), &mut calls, &mut out);
        true
    });
    if let Err(e) = visit_result {
        return Err(EvalError::Harness(format!("replay: {e}")));
    }
    Ok(out)
}

fn project_record(
    event: &corelib::EventEnvelope,
    calls: &mut HashMap<String, u32>,
    out: &mut Vec<TracedEvent>,
) {
    let intern = |raw: &str, calls: &mut HashMap<String, u32>| -> u32 {
        let next = calls.len() as u32;
        *calls.entry(raw.to_string()).or_insert(next)
    };
    let sequence = Some(event.sequence.get());
    match event.kind {
        EventKind::Message if event.call.is_none() => out.push(TracedEvent {
            event: ExpectEvent::TextHash(fnv(&event.payload)),
            sequence,
            frame: "message",
        }),
        EventKind::CallAdmitted => {
            let payload = String::from_utf8_lossy(&event.payload);
            // The first line is the tool name; the arguments ride
            // after it, and the verdict is about the name.
            let name = payload.lines().next().unwrap_or("");
            let name = name.strip_prefix("tool=").unwrap_or(name).to_string();
            out.push(TracedEvent {
                event: ExpectEvent::Admit(name),
                sequence,
                frame: "call_admitted",
            });
        }
        EventKind::Message => {
            if let Some(call) = &event.call {
                let index = intern(call.as_str(), calls);
                out.push(TracedEvent {
                    event: ExpectEvent::Output {
                        call: index,
                        hash: fnv(&event.payload),
                    },
                    sequence,
                    frame: "message(call)",
                });
            }
        }
        EventKind::CallSettled => {
            if let Some(call) = &event.call {
                let index = intern(call.as_str(), calls);
                let discriminant = event.payload.get(1).copied().unwrap_or(0xff);
                out.push(TracedEvent {
                    event: ExpectEvent::Settled {
                        call: index,
                        discriminant,
                    },
                    sequence,
                    frame: "call_settled",
                });
            }
        }
        EventKind::Custom => {
            if event
                .payload
                .starts_with(looplib::TURN_MARKER_SCHEMA.as_bytes())
            {
                out.push(TracedEvent {
                    event: ExpectEvent::Turn,
                    sequence,
                    frame: "turn",
                });
            }
        }
        EventKind::Usage => {}
    }
}

/// Builds the observed traced sequence: journal frames in order, then
/// the terminal outcome + counts tail.
fn observe_traced(
    dir: &Path,
    session: &SessionId,
    report: &RunReport,
) -> Result<Vec<TracedEvent>, EvalError> {
    let mut observed = project_session(dir, session)?;
    observed.push(TracedEvent {
        event: ExpectEvent::Outcome(outcome_tag(report.outcome)),
        sequence: None,
        frame: "outcome",
    });
    observed.push(TracedEvent {
        event: ExpectEvent::Counts {
            turns: report.turns_completed,
            settled: report.calls_settled,
            failed: report.calls_failed,
            denied: report.calls_denied,
        },
        sequence: None,
        frame: "counts",
    });
    Ok(observed)
}

/// Builds the observed sequence: journal frames in order (call ids
/// normalized by first appearance), then terminal outcome + counts.
fn observe(
    dir: &Path,
    session: &SessionId,
    report: &RunReport,
) -> Result<Vec<ExpectEvent>, EvalError> {
    Ok(observe_traced(dir, session, report)?
        .into_iter()
        .map(|traced| traced.event)
        .collect())
}

/// Per-fixture verdict: match, first divergence, or harness failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EvalVerdict {
    Match,
    Mismatch {
        at: usize,
        expected: String,
        observed: String,
    },
    Harness(String),
}

impl EvalVerdict {
    pub fn passed(&self) -> bool {
        matches!(self, Self::Match)
    }
}

fn session_catalog(tools: &[String]) -> Result<ToolCatalog, String> {
    let mut registry = Registry::new();
    let contributions: Vec<Contribution> = tools
        .iter()
        .map(|name| Contribution {
            models: Vec::new(),
            kind: ContributionKind::Tool,
            name: name.clone(),
        })
        .collect();
    let staged = registry
        .stage(
            PluginId::new("eval-fixture").map_err(|e| format!("plugin id: {e:?}"))?,
            contributions,
        )
        .map_err(|e| format!("stage: {e}"))?;
    let activators: Vec<Activator> = tools
        .iter()
        .map(|_| {
            let maker: Activator =
                Box::new(move || Ok(Box::new(NullHandle) as Box<dyn Disposable>));
            maker
        })
        .collect();
    registry
        .activate(staged, activators)
        .map_err(|e| format!("activate: {e}"))?;
    let descriptors: Vec<ToolDescriptor> = tools
        .iter()
        .map(|name| ToolDescriptor {
            name: name.clone(),
            description: "eval fixture tool".to_string(),
            params: ParamSchema::default(),
            shaping: Default::default(),
        })
        .collect();
    ToolCatalog::build(&registry, descriptors).map_err(|e| format!("catalog: {e}"))
}

/// Loop bounds the fixture layer has always used.
const FIXTURE_MAX_TURNS: u32 = 16;
const FIXTURE_MAX_TURN_BYTES: u32 = 1 << 20;
const FIXTURE_MAX_OUTPUT_BYTES: u64 = 1 << 16;
const FIXTURE_BUDGET_BYTES: u64 = 1 << 20;

/// Loop bounds the replay-diff layer uses: the session-host admission
/// bound and a budget that fits a recorded session's journal.
const DIFF_MAX_TURN_BYTES: u32 = 16 << 20;
const DIFF_MAX_OUTPUT_BYTES: u64 = 256 * 1024;
const DIFF_BUDGET_BYTES: u64 = 1 << 26;

fn script_to_events(script: &[ScriptEvent]) -> VecDeque<ProviderEvent> {
    script
        .iter()
        .map(|event| match event {
            ScriptEvent::Text(bytes) => ProviderEvent::TextChunk(bytes.clone()),
            ScriptEvent::ToolCall { id, name, args } => ProviderEvent::ToolCall {
                id: id.clone(),
                name: name.clone(),
                args: args.clone(),
            },
            ScriptEvent::TurnEnd => ProviderEvent::TurnEnd,
            ScriptEvent::RunEnd => ProviderEvent::RunEnd,
        })
        .collect()
}

/// Runs one provider stream through a real loop in `dir` and returns
/// the traced observed sequence plus the run report. Shared core of
/// fixture record/replay and replay-diff; failures are harness
/// errors, never verdicts.
fn execute_events<E: ToolExecutor>(
    dir: &Path,
    catalog_tools: &[String],
    events: VecDeque<ProviderEvent>,
    executor: E,
    max_turns: u32,
    max_turn_bytes: u32,
    max_output_bytes: u64,
    budget_bytes: u64,
) -> Result<(Vec<TracedEvent>, RunReport), String> {
    let catalog = session_catalog(catalog_tools)?;
    let root = dir.join("session");
    std::fs::create_dir_all(&root).map_err(|e| format!("root: {e}"))?;
    let session = SessionId::new("eval").map_err(|e| format!("session id: {e:?}"))?;
    let branch = BranchId::new("b").map_err(|e| format!("branch: {e:?}"))?;
    let mut agent_loop = AgentLoop::open(
        &root.join("segments"),
        session.clone(),
        branch,
        SegmentConfig {
            max_segment_bytes: 1 << 20,
        },
        QuotaConfig { budget_bytes },
        catalog,
        ApprovalPolicy::new(PolicyRule::Allow),
        LoopConfig {
            max_turns,
            max_turn_bytes,
            admission: AdmissionConfig { max_output_bytes },
        },
        executor,
        ScriptedProvider { events },
    )
    .map_err(|e| format!("open: {e}"))?;
    let report = agent_loop.run(0).map_err(|e| format!("run: {e}"))?;
    let observed = observe_traced(&root.join("segments"), &session, &report)
        .map_err(|e| format!("observe: {e}"))?;
    Ok((observed, report))
}

/// Runs one script through a real loop in `dir` and returns the
/// observed sequence plus the run report. Shared core of record
/// and replay; failures are harness errors, never verdicts.
fn execute(
    dir: &Path,
    catalog_tools: &[String],
    script: &[ScriptEvent],
) -> Result<(Vec<ExpectEvent>, RunReport), String> {
    let (traced, report) = execute_events(
        dir,
        catalog_tools,
        script_to_events(script),
        EchoExecutor,
        FIXTURE_MAX_TURNS,
        FIXTURE_MAX_TURN_BYTES,
        FIXTURE_MAX_OUTPUT_BYTES,
        FIXTURE_BUDGET_BYTES,
    )?;
    Ok((
        traced.into_iter().map(|traced| traced.event).collect(),
        report,
    ))
}

/// Records a fixture: runs `script` once and captures the observed
/// sequence as `expect`. The returned fixture is what a healthy
/// model must reproduce; a regressed model replaying the same
/// script against this expectation mismatches.
pub fn record(
    dir: &Path,
    provider: &str,
    model: &str,
    catalog_tools: &[String],
    script: &[ScriptEvent],
) -> Result<Fixture, EvalError> {
    if provider.is_empty() {
        return Err(EvalError::EmptyProvider);
    }
    if model.is_empty() {
        return Err(EvalError::EmptyModel);
    }
    let (expect, _) = execute(dir, catalog_tools, script).map_err(EvalError::Harness)?;
    Ok(Fixture {
        provider: provider.to_string(),
        model: model.to_string(),
        catalog_tools: catalog_tools.to_vec(),
        script: script.to_vec(),
        expect,
    })
}
/// Replays one fixture through a real loop in `dir` and compares the
/// observed sequence to `expect`. `dir` must exist; the session runs
/// in `dir/session`.
pub fn run_fixture(dir: &Path, fixture: &Fixture) -> EvalVerdict {
    let observed = match execute(dir, &fixture.catalog_tools, &fixture.script) {
        Ok((observed, _)) => observed,
        Err(error) => return EvalVerdict::Harness(error),
    };
    let width = fixture.expect.len().max(observed.len());
    for at in 0..width {
        match (fixture.expect.get(at), observed.get(at)) {
            (Some(expected), Some(actual)) if expected == actual => {}
            (expected, actual) => {
                return EvalVerdict::Mismatch {
                    at,
                    expected: format!("{expected:?}"),
                    observed: format!("{actual:?}"),
                };
            }
        }
    }
    EvalVerdict::Match
}

/// Suite verdicts keyed by `provider/model`.
#[derive(Debug, Clone)]
pub struct EvalReport {
    pub results: Vec<(String, EvalVerdict)>,
}

impl EvalReport {
    pub fn passed(&self) -> bool {
        self.results.iter().all(|(_, verdict)| verdict.passed())
    }
}

/// Runs every fixture in its own scratch subdir; more than
/// [`MAX_FIXTURES`] refuses the whole suite, never truncates it.
pub fn run_suite(dir: &Path, fixtures: &[Fixture]) -> Result<EvalReport, EvalError> {
    if fixtures.len() > MAX_FIXTURES {
        return Err(EvalError::TooManyFixtures {
            count: fixtures.len(),
        });
    }
    std::fs::create_dir_all(dir).map_err(|e| EvalError::Harness(format!("suite dir: {e}")))?;
    let mut results = Vec::with_capacity(fixtures.len());
    for (i, fixture) in fixtures.iter().enumerate() {
        let name = format!("{}/{}", fixture.provider, fixture.model);
        let verdict = run_fixture(&dir.join(format!("f-{i}")), fixture);
        results.push((name, verdict));
    }
    Ok(EvalReport { results })
}

/// Replay-diff normalization version: bumped whenever the meaning of a
/// normalized element changes (`docs/design/replay-diff-evals-v0.md`).
pub const REPLAY_DIFF_NORMALIZATION: u16 = 1;
/// Schema tag of the replay-diff JSON report.
pub const REPLAY_DIFF_SCHEMA: &str = "eve/replay-diff-v0";
/// Most divergences listed in one report; all are counted.
pub const MAX_LISTED_DIVERGENCES: usize = 16;

/// Why a replay-diff could not complete. Every variant exits 2 at the
/// CLI, never a divergence verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffError {
    BadSession(String),
    Journal(String),
    IncompatibleNormalization { got: String },
    NoTurns,
    MissingTurn { turn: u32 },
    Harness(String),
}

impl core::fmt::Display for DiffError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::BadSession(detail) => write!(f, "invalid session id: {detail}"),
            Self::Journal(detail) => write!(f, "journal unreadable: {detail}"),
            Self::IncompatibleNormalization { got } => write!(
                f,
                "recorded schema {got} is not comparable under normalization v{REPLAY_DIFF_NORMALIZATION}"
            ),
            Self::NoTurns => write!(f, "session has no turn markers to diff"),
            Self::MissingTurn { turn } => write!(f, "session has no turn {turn}"),
            Self::Harness(detail) => write!(f, "replay harness: {detail}"),
        }
    }
}

impl std::error::Error for DiffError {}

/// One positional divergence between the recorded and replayed
/// projections; a `None` side means that sequence ended early.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Divergence {
    pub at: usize,
    pub expected: Option<TracedEvent>,
    pub observed: Option<TracedEvent>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffVerdict {
    Identical,
    Diverged,
}

/// Outcome of one replay-diff eval.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffReport {
    pub session: String,
    pub turn: Option<u32>,
    pub normalization: u16,
    pub recorded_schema: String,
    pub expected_events: usize,
    pub observed_events: usize,
    pub divergence_count: usize,
    pub divergences: Vec<Divergence>,
    pub verdict: DiffVerdict,
}

impl DiffReport {
    pub fn identical(&self) -> bool {
        self.verdict == DiffVerdict::Identical
    }
}

#[derive(Debug, Clone, Default)]
struct RecordedOutcome {
    output: Option<Vec<u8>>,
    discriminant: Option<u8>,
}

/// Answers a replayed call from the recorded session's own journal: the
/// recorded output bytes and settlement outcome, never re-executing the
/// tool.
#[derive(Debug)]
struct ReplayExecutor {
    outcomes: HashMap<String, RecordedOutcome>,
}

impl ToolExecutor for ReplayExecutor {
    fn execute(
        &mut self,
        ctx: &ExecutorCtx,
        _name: &str,
        _args: &[u8],
    ) -> Result<Vec<u8>, ToolError> {
        let Some(call) = ctx.call() else {
            return Err(ToolError::Failed(b"replay: no call id".to_vec()));
        };
        let Some(outcome) = self.outcomes.get(call.as_str()).cloned() else {
            return Err(ToolError::Failed(b"replay: no recorded outcome".to_vec()));
        };
        match outcome.discriminant {
            Some(1) => match outcome.output {
                Some(output) => Err(ToolError::FailedWithOutput {
                    reason: b"recorded failure".to_vec(),
                    output,
                }),
                None => Err(ToolError::Failed(b"recorded failure".to_vec())),
            },
            _ => Ok(outcome.output.unwrap_or_default()),
        }
    }
}

fn read_journal(dir: &Path, session: &SessionId) -> Result<Vec<EventEnvelope>, DiffError> {
    let mut frames = Vec::new();
    replay_session_dir(dir, session, |item| {
        if let ReplayItem::Record(record) = item {
            frames.push(record.event().clone());
        }
        true
    })
    .map_err(|error| DiffError::Journal(error.to_string()))?;
    Ok(frames)
}

fn marker_of(frame: &EventEnvelope) -> Option<TurnMarker> {
    if frame.kind != EventKind::Custom {
        return None;
    }
    TurnMarker::parse(&frame.payload, frame.sequence)
}

fn recorded_outcome_tag(outcome: TurnOutcome) -> u8 {
    match outcome {
        TurnOutcome::Completed => 1,
        TurnOutcome::Cancelled => 2,
        TurnOutcome::OutputBound => 3,
        TurnOutcome::QuotaHalted => 4,
        TurnOutcome::Failed => 5,
    }
}

/// Replays one recorded session (or one of its turns) through the
/// current loop and diffs the normalized projection against the one the
/// journal recorded. The loop runs in `scratch` (which must be fresh).
pub fn replay_diff(
    scratch: &Path,
    segments_dir: &Path,
    session: &str,
    turn: Option<u32>,
) -> Result<DiffReport, DiffError> {
    let session_id =
        SessionId::new(session).map_err(|error| DiffError::BadSession(format!("{error:?}")))?;
    let frames = read_journal(segments_dir, &session_id)?;
    let Some(first) = frames.first() else {
        return Err(DiffError::NoTurns);
    };
    if let Some(bad) = frames
        .iter()
        .find(|frame| !SchemaVersion::V1.accepts(frame.schema))
    {
        return Err(DiffError::IncompatibleNormalization {
            got: bad.schema.to_string(),
        });
    }
    let recorded_schema = first.schema.to_string();
    let markers: Vec<(usize, TurnMarker)> = frames
        .iter()
        .enumerate()
        .filter_map(|(index, frame)| marker_of(frame).map(|marker| (index, marker)))
        .collect();
    let (start, end) = match turn {
        None => {
            if markers.is_empty() {
                return Err(DiffError::NoTurns);
            }
            (0, frames.len())
        }
        Some(n) => {
            let position = markers
                .iter()
                .position(|(_, marker)| marker.turn == n)
                .ok_or(DiffError::MissingTurn { turn: n })?;
            let start = if position == 0 {
                0
            } else {
                markers[position - 1].0 + 1
            };
            (start, markers[position].0 + 1)
        }
    };
    let slice = &frames[start..end];
    let slice_markers: Vec<(usize, TurnMarker)> = slice
        .iter()
        .enumerate()
        .filter_map(|(index, frame)| marker_of(frame).map(|marker| (index, marker)))
        .collect();
    let Some((last_marker_index, final_marker)) = slice_markers.last().cloned() else {
        return Err(DiffError::NoTurns);
    };

    // Recorded projection: the shared record normalization plus the tail
    // the live RunReport would have carried.
    let mut expected = Vec::new();
    let mut calls: HashMap<String, u32> = HashMap::new();
    for frame in slice {
        project_record(frame, &mut calls, &mut expected);
    }
    let mut settled_count = 0u32;
    let mut failed_count = 0u32;
    for frame in slice {
        if frame.kind == EventKind::CallSettled {
            match frame.payload.get(1).copied().unwrap_or(0xff) {
                0 => settled_count += 1,
                1 => failed_count += 1,
                _ => {}
            }
        }
    }
    expected.push(TracedEvent {
        event: ExpectEvent::Outcome(recorded_outcome_tag(final_marker.outcome)),
        sequence: None,
        frame: "outcome",
    });
    expected.push(TracedEvent {
        event: ExpectEvent::Counts {
            turns: slice_markers.len() as u32,
            settled: settled_count,
            failed: failed_count,
            denied: 0,
        },
        sequence: None,
        frame: "counts",
    });

    // Reconstructed provider stream, catalog, and recorded tool results.
    let mut events: VecDeque<ProviderEvent> = VecDeque::new();
    let mut catalog: Vec<String> = Vec::new();
    let mut outcomes: HashMap<String, RecordedOutcome> = HashMap::new();
    for (index, frame) in slice.iter().enumerate() {
        match frame.kind {
            EventKind::Message if frame.call.is_none() => {
                events.push_back(ProviderEvent::TextChunk(frame.payload.clone()));
            }
            EventKind::CallAdmitted => {
                let payload = String::from_utf8_lossy(&frame.payload);
                let mut lines = payload.splitn(2, '\n');
                let first_line = lines.next().unwrap_or("");
                let name = first_line
                    .strip_prefix("tool=")
                    .unwrap_or(first_line)
                    .to_string();
                let args = lines.next().unwrap_or("").as_bytes().to_vec();
                if !catalog.contains(&name) {
                    catalog.push(name.clone());
                }
                if let Some(call) = &frame.call {
                    outcomes.entry(call.as_str().to_string()).or_default();
                }
                let id = frame
                    .call
                    .as_ref()
                    .map(|call| call.as_str().to_string())
                    .unwrap_or_default();
                events.push_back(ProviderEvent::ToolCall { id, name, args });
            }
            EventKind::Message => {
                if let Some(call) = &frame.call {
                    outcomes
                        .entry(call.as_str().to_string())
                        .or_default()
                        .output = Some(frame.payload.clone());
                }
            }
            EventKind::CallSettled => {
                if let Some(call) = &frame.call {
                    outcomes
                        .entry(call.as_str().to_string())
                        .or_default()
                        .discriminant = Some(frame.payload.get(1).copied().unwrap_or(0xff));
                }
            }
            EventKind::Custom => {
                if let Some(marker) = marker_of(frame) {
                    if index == last_marker_index && marker.outcome == TurnOutcome::Failed {
                        events.push_back(ProviderEvent::TurnFailed(String::new()));
                    } else {
                        events.push_back(ProviderEvent::TurnEnd);
                    }
                }
            }
            EventKind::Usage => {}
        }
    }
    if !matches!(events.back(), Some(ProviderEvent::TurnFailed(_))) {
        events.push_back(ProviderEvent::RunEnd);
    }

    let max_turns = u32::try_from(slice_markers.len())
        .unwrap_or(u32::MAX)
        .saturating_add(1)
        .max(1);
    let (observed, _report) = execute_events(
        scratch,
        &catalog,
        events,
        ReplayExecutor { outcomes },
        max_turns,
        DIFF_MAX_TURN_BYTES,
        DIFF_MAX_OUTPUT_BYTES,
        DIFF_BUDGET_BYTES,
    )
    .map_err(DiffError::Harness)?;

    let width = expected.len().max(observed.len());
    let mut divergence_count = 0usize;
    let mut divergences = Vec::new();
    for at in 0..width {
        let left = expected.get(at);
        let right = observed.get(at);
        let same = matches!((left, right), (Some(a), Some(b)) if a.event == b.event);
        if !same {
            divergence_count += 1;
            if divergences.len() < MAX_LISTED_DIVERGENCES {
                divergences.push(Divergence {
                    at,
                    expected: left.cloned(),
                    observed: right.cloned(),
                });
            }
        }
    }
    Ok(DiffReport {
        session: session.to_string(),
        turn,
        normalization: REPLAY_DIFF_NORMALIZATION,
        recorded_schema,
        expected_events: expected.len(),
        observed_events: observed.len(),
        divergence_count,
        divergences,
        verdict: if divergence_count == 0 {
            DiffVerdict::Identical
        } else {
            DiffVerdict::Diverged
        },
    })
}

fn describe_side(side: Option<&TracedEvent>) -> String {
    match side {
        None => "none".to_string(),
        Some(traced) => match traced.sequence {
            Some(sequence) => format!("{} ({} @ sequence {sequence})", traced.event, traced.frame),
            None => format!("{} ({}, derived tail)", traced.event, traced.frame),
        },
    }
}

/// Text rendering for `wisp eval diff`.
pub fn render_diff_text(report: &DiffReport) -> String {
    let turn = report
        .turn
        .map_or_else(|| "-".to_string(), |n| n.to_string());
    if report.identical() {
        return format!(
            "MATCH session={} turn={turn} normalization={} recorded_schema={} events={}",
            report.session, report.normalization, report.recorded_schema, report.expected_events
        );
    }
    let mut out = format!(
        "MISMATCH session={} turn={turn} normalization={} recorded_schema={} \
         expected_events={} observed_events={} divergences={}",
        report.session,
        report.normalization,
        report.recorded_schema,
        report.expected_events,
        report.observed_events,
        report.divergence_count
    );
    for divergence in &report.divergences {
        out.push_str(&format!(
            "\nat {}: expected {} observed {}",
            divergence.at,
            describe_side(divergence.expected.as_ref()),
            describe_side(divergence.observed.as_ref())
        ));
    }
    if report.divergence_count > report.divergences.len() {
        out.push_str(&format!(
            "\n…{} more divergences not listed",
            report.divergence_count - report.divergences.len()
        ));
    }
    out
}

fn json_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn traced_json(traced: &TracedEvent) -> String {
    let fields = match &traced.event {
        ExpectEvent::TextHash(hash) => format!("\"kind\":\"text_hash\",\"hash\":\"{hash}\""),
        ExpectEvent::Admit(name) => {
            format!("\"kind\":\"admit\",\"tool\":\"{}\"", json_escape(name))
        }
        ExpectEvent::Output { call, hash } => {
            format!("\"kind\":\"output\",\"call\":{call},\"hash\":\"{hash}\"")
        }
        ExpectEvent::Settled { call, discriminant } => format!(
            "\"kind\":\"settled\",\"call\":{call},\"discriminant\":{discriminant}"
        ),
        ExpectEvent::Turn => "\"kind\":\"turn\"".to_string(),
        ExpectEvent::Outcome(tag) => format!("\"kind\":\"outcome\",\"tag\":{tag}"),
        ExpectEvent::Counts {
            turns,
            settled,
            failed,
            denied,
        } => format!(
            "\"kind\":\"counts\",\"turns\":{turns},\"settled\":{settled},\"failed\":{failed},\"denied\":{denied}"
        ),
    };
    let sequence = match traced.sequence {
        Some(sequence) => sequence.to_string(),
        None => "null".to_string(),
    };
    format!(
        "{{{fields},\"frame\":\"{}\",\"sequence\":{sequence}}}",
        traced.frame
    )
}

/// JSON rendering for `wisp eval diff --json`.
pub fn render_diff_json(report: &DiffReport) -> String {
    let turn = match report.turn {
        Some(n) => n.to_string(),
        None => "null".to_string(),
    };
    let verdict = match report.verdict {
        DiffVerdict::Identical => "identical",
        DiffVerdict::Diverged => "diverged",
    };
    let divergences: Vec<String> = report
        .divergences
        .iter()
        .map(|divergence| {
            let expected = divergence
                .expected
                .as_ref()
                .map_or_else(|| "null".to_string(), traced_json);
            let observed = divergence
                .observed
                .as_ref()
                .map_or_else(|| "null".to_string(), traced_json);
            format!(
                "{{\"at\":{},\"expected\":{expected},\"observed\":{observed}}}",
                divergence.at
            )
        })
        .collect();
    format!(
        "{{\"schema\":\"{REPLAY_DIFF_SCHEMA}\",\"session\":\"{}\",\"turn\":{turn},\
         \"normalization\":{},\"recorded_schema\":\"{}\",\"verdict\":\"{verdict}\",\
         \"expected_events\":{},\"observed_events\":{},\"divergence_count\":{},\
         \"divergences\":[{}]}}",
        json_escape(&report.session),
        report.normalization,
        json_escape(&report.recorded_schema),
        report.expected_events,
        report.observed_events,
        report.divergence_count,
        divergences.join(",")
    )
}
