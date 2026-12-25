//! A durable queue of headless work items (v0).
//!
//! A [`Queue`] is an ordered file of items. [`QueueRun::run`] drives one
//! run of that file from the binary with no human in the loop: it journals
//! [`QueueRecord::RunOpened`], turns every outstanding item into exactly
//! one started attempt, journals exactly one
//! [`QueueRecord::ItemSettled`] terminal per attempt, and closes with
//! [`QueueRecord::RunClosed`]. A run that is killed and started again
//! reads its own journal, keeps the items that already have a terminal,
//! and continues at the first item that does not — resuming is the same
//! code path as running, so "continues rather than restarts" is one
//! assertion, not a second mode.
//!
//! What this crate is:
//!
//! * a *durable* contract. The journal is `eve/queue-run-v0` custom
//!   envelopes on a locked segment writer, the same shape the goal ledger
//!   uses; every state change commits its record before it is visible.
//! * a *sequential* contract. A queue is ordered work and holds the
//!   session for its whole run; parallel independent work is the
//!   fan-out's job, not this one's.
//! * a *host-driven* contract. The per-item turn is the host's
//!   [`ItemRunner`]: this crate never opens a session, never dials a
//!   provider, and never invents an agent runtime. The shipped host runs
//!   each item through the existing headless turn it already offers.
//!
//! What it is not: a sandbox. A queue turn is a session turn, with the
//! operator's authority. The bounds here cover items, bytes, attempts,
//! and the journal — never child allocation or privilege.
//!
//! Semantics are normative in `docs/design/headless-queue-run-v0.md`.
//!
//! # The event stream
//!
//! A run's records are durable facts, but a durable fact nobody can
//! read while it happens is a fact an operator only learns about at
//! the end. [`QueueRun::with_sink`] installs a live observer: it is
//! called once per record, *after* that record is committed, so a
//! consumer can never see a transition the journal does not hold.
//!
//! [`record_to_json`] projects a record onto one line of JSON — the
//! shape an orchestrator consumes without speaking the journal's
//! encoding. The durable record stays the truth; the projection is a
//! view of it, never a second one.

use corelib::quota::QuotaConfig;
use corelib::segments::{LockedSegmentWriter, SegmentConfig};
use corelib::writer::{WriteMode, WriterError};
use corelib::{
    encode_envelope, write_json_string, BranchId, EventEnvelope, EventKind, PluginId,
    SchemaVersion, Sequence, SessionId,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Custom-envelope schema for all durable queue facts.
pub const QUEUE_SCHEMA: &str = "eve/queue-run-v0";
/// Provenance stamped on queue envelopes.
pub const PLUGIN_ID: &str = "queue";
/// Directory under a session root that holds one journal per queue name.
pub const QUEUE_DIR: &str = "queues";
/// Prefix minted on every run identity.
pub const RUN_ID_PREFIX: &str = "run-";
/// Longest queue-file byte run accepted whole.
pub const MAX_QUEUE_BYTES: usize = 256 * 1024;
/// Most items one queue file may hold.
pub const MAX_ITEMS: usize = 64;
/// Longest item identity, in bytes.
pub const MAX_ITEM_ID_LEN: usize = 32;
/// Longest task text, in bytes.
pub const MAX_TASK_BYTES: usize = 8 * 1024;
/// Longest terminal summary kept in the journal. The reply itself may be
/// far larger; the journal keeps the first line of it, bounded here, plus
/// the reply's full byte length.
pub const MAX_SUMMARY_BYTES: usize = 512;
/// Longest failure/unknown reason kept in the journal.
pub const MAX_REASON_BYTES: usize = 512;
/// Maximum encoded queue record.
pub const MAX_RECORD_BYTES: usize = 64 * 1024;

/// Queue-journal budget: 8 MiB, a small slice of the session's 64 MiB —
/// the same slice the goal ledger keeps, for the same reason: planning
/// state with its own budget, refused loudly long before it can crowd
/// out the turn journal.
pub const DEFAULT_QUOTA_BYTES: u64 = 8 << 20;

/// Default segment/quota settings for a queue journal. Hosts may provide
/// a stricter quota when the session has a finite storage budget.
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
            quota_bytes: DEFAULT_QUOTA_BYTES,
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

/// Typed queue failure. A refused queue writes nothing; a corrupt journal
/// is unreadable, never read as empty.
#[derive(Debug)]
pub enum QueueError {
    /// The queue name, the file, or an argument is out of bounds.
    Invalid(&'static str),
    /// The queue file refused at a line. The line number is 1-based; the
    /// reason is one of a closed set, never the offending text.
    Parse { line: usize, reason: &'static str },
    /// A resumed file is not the file the journal settled against.
    DigestChanged { journal: String, queue: String },
    /// The durable journal refused an append/open/replay.
    Journal(WriterError),
    /// A recognized queue envelope was malformed or out of order.
    Corrupt(&'static str),
}

impl core::fmt::Display for QueueError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Invalid(message) => write!(f, "invalid queue: {message}"),
            Self::Parse { line, reason } => write!(f, "queue line {line}: {reason}"),
            Self::DigestChanged { journal, queue } => write!(
                f,
                "queue file changed since the journal settled (journal {journal}, file {queue}); refusing to resume a different list"
            ),
            Self::Journal(error) => write!(f, "queue journal: {error}"),
            Self::Corrupt(message) => write!(f, "corrupt queue record: {message}"),
        }
    }
}

impl std::error::Error for QueueError {}

/// A stop signal a host can raise while a run is going. Checked between
/// items and when an in-flight item reports an error: a raised flag
/// closes the run with the rest of the queue `pending`, settles an
/// interrupted attempt as `Unknown`, and lets a later run pick it up.
/// Raising is idempotent.
#[derive(Debug, Clone, Default)]
pub struct StopFlag(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl StopFlag {
    /// A new unset flag.
    pub fn new() -> Self {
        Self::default()
    }

    /// Shares a host-owned latch with the queue runner, so the same
    /// signal handler can stop a session turn and close its queue.
    pub fn from_shared(flag: std::sync::Arc<std::sync::atomic::AtomicBool>) -> Self {
        Self(flag)
    }

    /// The same latch for worker loops that need to observe the signal.
    pub fn shared(&self) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
        std::sync::Arc::clone(&self.0)
    }

    /// Raise the flag (idempotent).
    pub fn raise(&self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// True once raised.
    pub fn stopped(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// Filesystem-safe name bytes for queue names, item ids, and run ids:
/// `[A-Za-z0-9._+-]`. This is the one store-name rule the session
/// already uses for goal suffixes and checkpoint references; the queue
/// journal shares it so a queue can always be named from a shell.
fn is_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b'+')
}

/// An item's durable identity: 1..=[`MAX_ITEM_ID_LEN`] bytes of
/// `[A-Za-z0-9._-]`. The id — not the file ordinal — is what survives
/// across runs, so a resumed run counts what is settled rather than
/// what it re-reads.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ItemId(String);

impl ItemId {
    /// Validates an item identity.
    pub fn new(raw: impl Into<String>) -> Result<Self, QueueError> {
        let raw = raw.into();
        if raw.is_empty() || raw.len() > MAX_ITEM_ID_LEN {
            return Err(QueueError::Invalid("item id out of bounds"));
        }
        if !raw
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        {
            return Err(QueueError::Invalid("item id has a bad char"));
        }
        Ok(Self(raw))
    }

    /// Stable display form.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for ItemId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// A run identity: `run-<n>`, with `n` continuing across runs in the
/// same journal, so a resumed run's records never overwrite the run
/// that was killed.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RunId(String);

impl RunId {
    /// Validates a run identity.
    pub fn new(raw: impl Into<String>) -> Result<Self, QueueError> {
        let raw = raw.into();
        let Some(suffix) = raw.strip_prefix(RUN_ID_PREFIX) else {
            return Err(QueueError::Invalid("run id needs the run- prefix"));
        };
        if suffix.is_empty() || !suffix.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(QueueError::Invalid("run id suffix is not a number"));
        }
        Ok(Self(raw))
    }

    /// Mints the nth run identity.
    pub fn mint(number: u64) -> Self {
        Self(format!("{RUN_ID_PREFIX}{number}"))
    }

    /// Stable display form.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for RunId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// One validated work item: an identity plus the task bytes. The task is
/// opaque to the queue — the host decides what a turn is — but it is
/// bounded and tab-free so the queue file grammar stays one item per
/// line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkItem {
    /// The item's durable identity.
    pub id: ItemId,
    /// The task, 1..=[`MAX_TASK_BYTES`] bytes of UTF-8.
    pub task: Vec<u8>,
}

/// A parsed queue file: the name it journals under, the items in file
/// order, and the digest of the file bytes the journal binds every run
/// to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Queue {
    /// Journal name, validated as a store name.
    pub name: String,
    /// Items in file order.
    pub items: Vec<WorkItem>,
    /// FNV-1a 64 of the file bytes, as 16 hex digits: a change
    /// detector, not a security digest.
    pub digest: String,
}

impl Queue {
    /// Reads and parses a queue file. Refuses the whole file on the
    /// first violation, with the 1-based line number, before any caller
    /// can run a prefix of it.
    pub fn read_file(name: &str, path: &Path) -> Result<Self, QueueError> {
        validate_name(name)?;
        let bytes = bounded_read(path)?;
        Self::parse(name, &bytes)
    }

    /// Parses queue-file bytes under a name. The digest binds the
    /// journal to these exact bytes.
    pub fn parse(name: &str, bytes: &[u8]) -> Result<Self, QueueError> {
        validate_name(name)?;
        if bytes.len() > MAX_QUEUE_BYTES {
            return Err(QueueError::Invalid("queue file out of bounds"));
        }
        let mut items = Vec::new();
        for (index, raw) in bytes.split(|byte| *byte == b'\n').enumerate() {
            let line = index + 1;
            // One trailing CR is a Windows edit, not task text.
            let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
            if raw.is_empty() || raw.first() == Some(&b'#') {
                continue;
            }
            let text = core::str::from_utf8(raw).map_err(|_| QueueError::Parse {
                line,
                reason: "line is not valid UTF-8",
            })?;
            let Some(tab) = text.find('\t') else {
                return Err(QueueError::Parse {
                    line,
                    reason: "missing tab separator",
                });
            };
            let (id, rest) = text.split_at(tab);
            let task = &rest[1..];
            if task.contains('\t') {
                return Err(QueueError::Parse {
                    line,
                    reason: "task holds a tab",
                });
            }
            let id = ItemId::new(id).map_err(|_| QueueError::Parse {
                line,
                reason: "bad item id",
            })?;
            if items.iter().any(|item: &WorkItem| item.id == id) {
                return Err(QueueError::Parse {
                    line,
                    reason: "duplicate item id",
                });
            }
            if task.is_empty() {
                return Err(QueueError::Parse {
                    line,
                    reason: "empty task",
                });
            }
            if task.len() > MAX_TASK_BYTES {
                return Err(QueueError::Parse {
                    line,
                    reason: "task out of bounds",
                });
            }
            if items.len() >= MAX_ITEMS {
                return Err(QueueError::Parse {
                    line,
                    reason: "too many items",
                });
            }
            items.push(WorkItem {
                id,
                task: task.as_bytes().to_vec(),
            });
        }
        if items.is_empty() {
            return Err(QueueError::Invalid(
                "a queue with no items refuses; there is nothing to run",
            ));
        }
        Ok(Self {
            name: name.to_string(),
            items,
            digest: digest_hex(bytes),
        })
    }
}

/// Whether a queue name journals under it: 1..=64 bytes of
/// `[A-Za-z0-9._+-]`, the shared store-name rule, so a name the shell
/// can type is always a name the store accepts. The two dot-names are
/// refused: `.` and `..` satisfy the byte rule but name the queues
/// directory itself and its parent, so they escape it.
pub fn valid_queue_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.bytes().all(is_name_byte)
        && name != "."
        && name != ".."
}

/// A queue name journals under, validated as a store name.
fn validate_name(name: &str) -> Result<(), QueueError> {
    if !valid_queue_name(name) {
        return Err(QueueError::Invalid("queue name is not a store name"));
    }
    Ok(())
}

/// Bounded file read: the file must exist and fit
/// [`MAX_QUEUE_BYTES`]; anything larger is a refusal, not a truncation.
fn bounded_read(path: &Path) -> Result<Vec<u8>, QueueError> {
    use std::io::Read as _;
    let file =
        std::fs::File::open(path).map_err(|_| QueueError::Invalid("queue file unreadable"))?;
    let mut bytes = Vec::new();
    file.take((MAX_QUEUE_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| QueueError::Invalid("queue file unreadable"))?;
    if bytes.len() > MAX_QUEUE_BYTES {
        return Err(QueueError::Invalid("queue file out of bounds"));
    }
    Ok(bytes)
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0100_0000_01b3;
    let mut hash = OFFSET;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

fn digest_hex(bytes: &[u8]) -> String {
    format!("{:016x}", fnv1a64(bytes))
}

/// The approval policy in force for the run, journaled into
/// [`QueueRecord::RunOpened`] as provenance. These are the exact texts
/// the shipped session reports; a queue does not invent policy, it
/// records the one it ran under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunPolicy {
    Allow,
    AllowDestructiveAsk,
    Ask,
    Deny,
}

impl RunPolicy {
    /// Stable journal form.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::AllowDestructiveAsk => "allow+destructive-ask",
            Self::Ask => "ask",
            Self::Deny => "deny",
        }
    }

    /// Parses the journal form; anything else is not a policy this
    /// host could have run under.
    pub fn parse(raw: &str) -> Result<Self, QueueError> {
        match raw {
            "allow" => Ok(Self::Allow),
            "allow+destructive-ask" => Ok(Self::AllowDestructiveAsk),
            "ask" => Ok(Self::Ask),
            "deny" => Ok(Self::Deny),
            _ => Err(QueueError::Corrupt("run policy has a bad shape")),
        }
    }
}

/// How one attempt ended. `Unknown` is what an interrupted attempt is
/// settled as: the run ended without a terminal, so the outcome is
/// unknown — never a fabricated success.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemOutcome {
    Completed,
    Failed,
    Unknown,
}

impl ItemOutcome {
    /// Stable journal form.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Unknown => "unknown",
        }
    }

    /// Parses the journal form.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "completed" => Some(Self::Completed),
            "failed" => Some(Self::Failed),
            "unknown" => Some(Self::Unknown),
            _ => None,
        }
    }
}

/// What a finished attempt reports back. The summary is informational
/// and bounded at journal time; `reply_bytes` is the reply's full
/// length, so a bounded journal never hides how much an item said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemDone {
    /// The attempt's answer, truncated at a char boundary to
    /// [`MAX_SUMMARY_BYTES`] for the journal.
    pub summary: String,
    /// The answer's full byte length.
    pub reply_bytes: u64,
}

impl ItemDone {
    /// Builds the journal form: the summary truncated at a char
    /// boundary, never mid-character. The run enforces the same bound
    /// at write time, so a host that builds the struct literally is
    /// still bounded by the journal.
    pub fn new(summary: String, reply_bytes: u64) -> Self {
        Self {
            summary: bound_text(&summary, MAX_SUMMARY_BYTES),
            reply_bytes,
        }
    }
}

/// The host's half of a queue run: one headless turn per item. The
/// runner must not journal — the run owns every record — and must not
/// hang on an approver: there is no human in the loop, so a turn that
/// needs approval fails the item instead.
pub trait ItemRunner {
    /// Runs one item's headless turn. `Ok` completes the attempt;
    /// `Err` fails it with the reason.
    fn run_item(&mut self, item: &WorkItem, run: &RunId) -> Result<ItemDone, String>;
    /// The host's durable cursor, stamped into the attempt's records so
    /// a reader can correlate an item's outcome with the session journal
    /// that produced it.
    fn cursor(&self) -> Option<u64> {
        None
    }

    /// Tool names journaled in the host's session since `from` (an
    /// exclusive cursor). An empty list means no actual tool side effect
    /// was journaled for the attempt; `Err` means the host could not
    /// tell, which is treated as uncertain exactly like a journaled
    /// side effect. The default says "nothing observed" so a scripted
    /// runner that owns no journal keeps the pre-effects behaviour.
    fn journaled_effects(&self, from: Option<u64>) -> Result<Vec<String>, String> {
        let _ = from;
        Ok(Vec::new())
    }
}

/// One durable queue fact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueueRecord {
    /// A driver started against a queue file.
    RunOpened {
        /// `run-<n>`, continuing across runs in this journal.
        run: RunId,
        /// The file bytes this run is bound to.
        digest: String,
        /// The file's item identities, in file order. A reader that
        /// never saw the file still lists every item — including one
        /// no attempt ever reached — because the journal names them.
        items: Vec<ItemId>,
        /// The approval policy in force.
        policy: RunPolicy,
    },
    /// One attempt began.
    ItemStarted {
        /// Which item.
        item: ItemId,
        /// Which run.
        run: RunId,
        /// The host's durable cursor before the turn.
        from: Option<u64>,
    },
    /// One attempt's single terminal.
    ItemSettled {
        /// Which item.
        item: ItemId,
        /// The run that started this attempt.
        run: RunId,
        /// How the attempt ended.
        outcome: ItemOutcome,
        /// Why, bounded.
        reason: String,
        /// The reply's full byte length.
        bytes: u64,
        /// The host's durable cursor after the turn.
        to: Option<u64>,
        /// The resident bytes of the process tree that ran the attempt,
        /// when that tree could be measured.
        ///
        /// Absent is not zero: a worker whose tree could not be
        /// measured says nothing rather than claiming to use no memory
        /// at all. The field is optional in the journal too, so a
        /// record written before this field existed still decodes.
        rss_bytes: Option<u64>,
        /// Tool names journaled in the session during the attempt whose
        /// effects are uncertain. Empty when no tool side effect was
        /// journaled, or when the attempt completed. Optional in the
        /// journal: a record written before this field existed decodes
        /// as empty.
        effects: Vec<String>,
    },
    /// A run finished, with its counts.
    RunClosed {
        /// Which run.
        run: RunId,
        /// Attempts that completed.
        completed: usize,
        /// Attempts that failed.
        failed: usize,
        /// Attempts that ended unknown.
        unknown: usize,
        /// Items still without a terminal.
        pending: usize,
        /// Whether the stop signal ended the run early.
        stopped: bool,
    },
}

/// Wire schema tag for the JSON event projection of a queue run.
///
/// The tag travels in every projected line, so a consumer that meets a
/// line it does not understand can say *what* it did not understand
/// rather than guessing.
pub const QUEUE_EVENT_SCHEMA: &str = "eve/queue-events-v0";

/// One queue record as a JSON object — no trailing newline.
///
/// The durable record is the truth; this is a projection of it for a
/// consumer that does not speak the journal's encoding. Identifiers
/// are plain (the journal stores them hex-encoded because its custom
/// entries are line-oriented), and the member names are the ones the
/// status projection already uses, so one consumer can read both.
///
/// The object always carries [`QUEUE_EVENT_SCHEMA`] and an `event`
/// member naming the record's kind.
pub fn record_to_json(record: &QueueRecord) -> String {
    let mut out = String::with_capacity(160);
    out.push('{');
    let mut first = true;
    let member = |out: &mut String, name: &str, first: &mut bool| {
        if !*first {
            out.push(',');
        }
        *first = false;
        write_json_string(out, name);
        out.push(':');
    };
    member(&mut out, "schema", &mut first);
    write_json_string(&mut out, QUEUE_EVENT_SCHEMA);
    match record {
        QueueRecord::RunOpened {
            run,
            digest,
            items,
            policy,
        } => {
            member(&mut out, "event", &mut first);
            write_json_string(&mut out, "run-opened");
            member(&mut out, "run", &mut first);
            write_json_string(&mut out, run.as_str());
            member(&mut out, "digest", &mut first);
            write_json_string(&mut out, digest);
            member(&mut out, "items", &mut first);
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_json_string(&mut out, item.as_str());
            }
            out.push(']');
            member(&mut out, "policy", &mut first);
            write_json_string(&mut out, policy.as_str());
        }
        QueueRecord::ItemStarted { item, run, from } => {
            member(&mut out, "event", &mut first);
            write_json_string(&mut out, "item-started");
            member(&mut out, "item", &mut first);
            write_json_string(&mut out, item.as_str());
            member(&mut out, "run", &mut first);
            write_json_string(&mut out, run.as_str());
            member(&mut out, "from", &mut first);
            match from {
                Some(sequence) => out.push_str(&sequence.to_string()),
                None => out.push_str("null"),
            }
        }
        QueueRecord::ItemSettled {
            item,
            run,
            outcome,
            reason,
            bytes,
            to,
            rss_bytes,
            effects,
        } => {
            member(&mut out, "event", &mut first);
            write_json_string(&mut out, "item-settled");
            member(&mut out, "item", &mut first);
            write_json_string(&mut out, item.as_str());
            member(&mut out, "run", &mut first);
            write_json_string(&mut out, run.as_str());
            member(&mut out, "outcome", &mut first);
            write_json_string(&mut out, outcome.as_str());
            member(&mut out, "reason", &mut first);
            write_json_string(&mut out, reason);
            member(&mut out, "bytes", &mut first);
            out.push_str(&bytes.to_string());
            member(&mut out, "to", &mut first);
            match to {
                Some(sequence) => out.push_str(&sequence.to_string()),
                None => out.push_str("null"),
            }
            // The worker's own memory, when it could be measured. The
            // member is absent rather than zero: "not measured" and
            // "uses no memory" are different facts, and only the first
            // one is true of a tree that could not be walked.
            if let Some(resident) = rss_bytes {
                member(&mut out, "rss_bytes", &mut first);
                out.push_str(&resident.to_string());
            }
            if !effects.is_empty() {
                member(&mut out, "effects", &mut first);
                out.push('[');
                for (index, tool) in effects.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    write_json_string(&mut out, tool);
                }
                out.push(']');
            }
        }
        QueueRecord::RunClosed {
            run,
            completed,
            failed,
            unknown,
            pending,
            stopped,
        } => {
            member(&mut out, "event", &mut first);
            write_json_string(&mut out, "run-closed");
            member(&mut out, "run", &mut first);
            write_json_string(&mut out, run.as_str());
            member(&mut out, "completed", &mut first);
            out.push_str(&completed.to_string());
            member(&mut out, "failed", &mut first);
            out.push_str(&failed.to_string());
            member(&mut out, "unknown", &mut first);
            out.push_str(&unknown.to_string());
            member(&mut out, "pending", &mut first);
            out.push_str(&pending.to_string());
            member(&mut out, "stopped", &mut first);
            out.push_str(if *stopped { "true" } else { "false" });
        }
    }
    out.push('}');
    out
}

/// A live observer of a run's durable records.
///
/// The sink is called once per record, after that record is committed
/// to the journal. A consumer therefore never sees a transition the
/// journal does not hold, and a run that dies mid-stream leaves a
/// journal a reader can replay.
pub trait RecordSink {
    /// Called once per committed record, in commit order.
    fn record(&mut self, record: &QueueRecord);
}

impl<F> RecordSink for F
where
    F: FnMut(&QueueRecord),
{
    fn record(&mut self, record: &QueueRecord) {
        self(record)
    }
}

/// How a run measures the memory of the worker running it.
///
/// The bottleneck is **gigabytes per active agent**, so a settled item
/// carries the resident bytes of the tree that ran it: the agent
/// process plus whatever it spawned. That number is what tells an
/// operator which of thirty workers is actually costing the machine.
///
/// The seam exists so the measurement is a decision, not a side
/// effect: the default reads this process's own tree through
/// `observe`, and a host that means something else by "the
/// worker" can say so.
pub trait MemoryProbe {
    /// The worker's tree's resident bytes, or `None` when the tree
    /// could not be measured.
    ///
    /// `None` means "not measured". It never means zero: a tree that
    /// could not be walked is not a tree that uses no memory.
    fn rss_bytes(&self) -> Option<u64>;
}

impl<F> MemoryProbe for F
where
    F: Fn() -> Option<u64>,
{
    fn rss_bytes(&self) -> Option<u64> {
        self()
    }
}

/// The default probe: this process's own tree, through `observe`.
///
/// The tree is the worker *and its children* — the plugin subprocesses
/// that do the actual work are where the memory goes, so a measurement
/// of the parent alone would report the wrong thing.
fn own_tree_rss_bytes() -> Option<u64> {
    observe::process::snapshot_tree(std::process::id()).rss_bytes()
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
    let mut index = 0;
    while index < bytes.len() {
        let high = (bytes[index] as char).to_digit(16)? as u8;
        let low = (bytes[index + 1] as char).to_digit(16)? as u8;
        out.push((high << 4) | low);
        index += 2;
    }
    Some(out)
}

fn fields(record: &QueueRecord) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    match record {
        QueueRecord::RunOpened {
            run,
            digest,
            items,
            policy,
        } => {
            out.push(("kind", "run-opened".to_string()));
            out.push(("run", hex(run.as_str().as_bytes())));
            out.push(("digest", digest.clone()));
            let listed: Vec<String> = items.iter().map(|id| hex(id.as_str().as_bytes())).collect();
            out.push(("items", listed.join(",")));
            out.push(("policy", policy.as_str().to_string()));
        }
        QueueRecord::ItemStarted { item, run, from } => {
            out.push(("kind", "item-started".to_string()));
            out.push(("item", hex(item.as_str().as_bytes())));
            out.push(("run", hex(run.as_str().as_bytes())));
            out.push((
                "from",
                from.map_or_else(|| "none".to_string(), |sequence| sequence.to_string()),
            ));
        }
        QueueRecord::ItemSettled {
            item,
            run,
            outcome,
            reason,
            bytes,
            to,
            rss_bytes,
            effects,
        } => {
            out.push(("kind", "item-settled".to_string()));
            out.push(("item", hex(item.as_str().as_bytes())));
            out.push(("run", hex(run.as_str().as_bytes())));
            out.push(("outcome", outcome.as_str().to_string()));
            out.push(("reason", hex(reason.as_bytes())));
            out.push(("bytes", bytes.to_string()));
            out.push((
                "to",
                to.map_or_else(|| "none".to_string(), |sequence| sequence.to_string()),
            ));
            // Optional, and absent in the record when the worker's tree
            // could not be measured. A record written without the field
            // still decodes: the member is optional in `v=1`, not a
            // version bump.
            if let Some(resident) = rss_bytes {
                out.push(("rss", resident.to_string()));
            }
            if !effects.is_empty() {
                let listed: Vec<String> = effects.iter().map(|tool| hex(tool.as_bytes())).collect();
                out.push(("effects", listed.join(",")));
            }
        }
        QueueRecord::RunClosed {
            run,
            completed,
            failed,
            unknown,
            pending,
            stopped,
        } => {
            out.push(("kind", "run-closed".to_string()));
            out.push(("run", hex(run.as_str().as_bytes())));
            out.push(("completed", completed.to_string()));
            out.push(("failed", failed.to_string()));
            out.push(("unknown", unknown.to_string()));
            out.push(("pending", pending.to_string()));
            out.push(("stopped", if *stopped { "1" } else { "0" }.to_string()));
        }
    }
    out
}

fn encode_record(record: &QueueRecord) -> Result<Vec<u8>, QueueError> {
    let mut text = String::from("v=1");
    for (key, value) in fields(record) {
        text.push(' ');
        text.push_str(key);
        text.push('=');
        text.push_str(&value);
    }
    let bytes = text.into_bytes();
    if bytes.len() > MAX_RECORD_BYTES {
        Err(QueueError::Invalid("queue record exceeds cap"))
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

fn item_id(map: &BTreeMap<&str, &str>, key: &str) -> Option<ItemId> {
    ItemId::new(String::from_utf8(unhex(map.get(key).copied()?)?).ok()?).ok()
}

fn run_id(map: &BTreeMap<&str, &str>, key: &str) -> Option<RunId> {
    RunId::new(String::from_utf8(unhex(map.get(key).copied()?)?).ok()?).ok()
}

fn bytes_field(map: &BTreeMap<&str, &str>, key: &str) -> Option<Vec<u8>> {
    unhex(map.get(key).copied()?)
}

fn text_field(map: &BTreeMap<&str, &str>, key: &str) -> Option<String> {
    String::from_utf8(bytes_field(map, key)?).ok()
}

fn number<T: core::str::FromStr>(map: &BTreeMap<&str, &str>, key: &str) -> Option<T> {
    map.get(key)?.parse().ok()
}

/// A comma-joined list of hex identities. An empty entry fails: a
/// queue is never empty, so an empty list is not a shape this writer
/// produces.
fn listed(map: &BTreeMap<&str, &str>, key: &str) -> Option<Vec<ItemId>> {
    let mut ids = Vec::new();
    for entry in map.get(key)?.split(',') {
        ids.push(ItemId::new(String::from_utf8(unhex(entry)?).ok()?).ok()?);
    }
    Some(ids)
}

fn cursor_field(map: &BTreeMap<&str, &str>, key: &str) -> Option<Option<u64>> {
    match *map.get(key)? {
        "none" => Some(None),
        raw => Some(Some(raw.parse().ok()?)),
    }
}

/// A comma-joined list of hex-encoded tool names. Missing means no
/// journaled effects (an older record); an empty entry is corruption,
/// never a nameless tool.
fn effects_field(map: &BTreeMap<&str, &str>) -> Option<Vec<String>> {
    match map.get("effects") {
        None => Some(Vec::new()),
        Some(raw) => {
            let mut effects = Vec::new();
            for entry in raw.split(',') {
                if entry.is_empty() {
                    return None;
                }
                effects.push(String::from_utf8(unhex(entry)?).ok()?);
            }
            Some(effects)
        }
    }
}

/// Truncates informational journal text at a char boundary. The full
/// length still travels in the record's numeric fields, so a bounded
/// journal never hides how much an item said.
fn bound_text(text: &str, cap: usize) -> String {
    if text.len() <= cap {
        return text.to_string();
    }
    let mut end = cap;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

fn flag(map: &BTreeMap<&str, &str>, key: &str) -> Option<bool> {
    match *map.get(key)? {
        "1" => Some(true),
        "0" => Some(false),
        _ => None,
    }
}

fn decode_record(body: &[u8]) -> Option<QueueRecord> {
    let map = parse_map(body)?;
    if map.get("v")? != &"1" {
        return None;
    }
    match *map.get("kind")? {
        "run-opened" => Some(QueueRecord::RunOpened {
            run: run_id(&map, "run")?,
            digest: map.get("digest")?.to_string(),
            items: listed(&map, "items")?,
            policy: RunPolicy::parse(map.get("policy")?).ok()?,
        }),
        "item-started" => Some(QueueRecord::ItemStarted {
            item: item_id(&map, "item")?,
            run: run_id(&map, "run")?,
            from: cursor_field(&map, "from")?,
        }),
        "item-settled" => Some(QueueRecord::ItemSettled {
            item: item_id(&map, "item")?,
            run: run_id(&map, "run")?,
            outcome: ItemOutcome::parse(map.get("outcome")?)?,
            reason: text_field(&map, "reason")?,
            bytes: number(&map, "bytes")?,
            to: cursor_field(&map, "to")?,
            // Optional: a record written before the worker reported its
            // memory has no `rss` member, and that is not corruption.
            // A member that IS present must parse: a garbage value is
            // corruption, not a worker that said nothing, so it fails
            // the record rather than decoding as absent.
            rss_bytes: match map.get("rss") {
                None => None,
                Some(raw) => Some(raw.parse().ok()?),
            },
            effects: effects_field(&map)?,
        }),
        "run-closed" => Some(QueueRecord::RunClosed {
            run: run_id(&map, "run")?,
            completed: number(&map, "completed")?,
            failed: number(&map, "failed")?,
            unknown: number(&map, "unknown")?,
            pending: number(&map, "pending")?,
            stopped: flag(&map, "stopped")?,
        }),
        _ => None,
    }
}

/// What one run of a queue reported: the run's identity, the attempts it
/// started, and the queue-wide settled state after it closed. A host
/// exits `0` exactly when `pending`, `failed`, and `unknown` are all
/// zero — every item ran, and every one completed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunReport {
    /// The run this report closes.
    pub run: RunId,
    /// Whether the stop signal ended the run early.
    pub stopped: bool,
    /// New attempts this run started (a resumed retry counts).
    pub started: usize,
    /// Items completed, queue-wide.
    pub completed: usize,
    /// Items failed, queue-wide.
    pub failed: usize,
    /// Items unknown, queue-wide.
    pub unknown: usize,
    /// Items still without a terminal.
    pub pending: usize,
}

/// One run of a queue file. Holds the journal for the whole run, so a
/// second run against the same queue is refused by the session kernel
/// lock — a queue run is single-writer, like the session it drives.
pub struct QueueRun {
    writer: LockedSegmentWriter,
    session: SessionId,
    branch: BranchId,
    parent: Option<Sequence>,
    /// The live observer, if one was installed. It sees every record
    /// this run commits, after the commit.
    sink: Option<Box<dyn RecordSink>>,
    /// How the worker running this run reports its own memory.
    memory: Box<dyn MemoryProbe>,
    /// Retry items whose last terminal is Unknown when explicitly asked
    /// (`--retry-unknown`). Off by default: an uncertain attempt is
    /// surfaced, not silently replayed.
    retry_unknown: bool,
}

impl std::fmt::Debug for QueueRun {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("QueueRun")
            .field("writer", &self.writer)
            .field("session", &self.session)
            .field("branch", &self.branch)
            .field("parent", &self.parent)
            .field("sink", &self.sink.is_some())
            .field("memory", &self.memory.rss_bytes())
            .field("retry_unknown", &self.retry_unknown)
            .finish()
    }
}

impl QueueRun {
    /// Opens or recovers the journal for `queue` under `dir`
    /// (`<root>/queues/<name>`), replaying any existing records so a
    /// resumed run recovers exactly where the last one stood. Refuses a
    /// journal whose records break the queue invariants, and a journal
    /// that settled a *different* file under this name.
    pub fn open(
        dir: &Path,
        session: SessionId,
        branch: BranchId,
        config: JournalConfig,
        queue: &Queue,
    ) -> Result<Self, QueueError> {
        // Refusals write nothing: the digest guard replays lock-free
        // before the writer (and its directory) is created, so a
        // changed file is refused without touching the filesystem. A
        // torn tail — the signature of a kill mid-append — reads as
        // `RecoveryPending`, not as a refusal: the writer open below
        // recovers it, and the replay inside `run` enforces the digest
        // as corruption rather than a clean refusal.
        if dir.exists() {
            match read_queue(dir, &session) {
                Ok(projection) => {
                    let mut digests: Vec<String> = Vec::new();
                    for record in &projection.records {
                        if let QueueRecord::RunOpened { digest, .. } = record {
                            if !digests.contains(digest) {
                                digests.push(digest.clone());
                            }
                        }
                    }
                    if digests.iter().any(|digest| digest != &queue.digest) {
                        let journal = digests.first().cloned().unwrap_or_default();
                        return Err(QueueError::DigestChanged {
                            journal,
                            queue: queue.digest.clone(),
                        });
                    }
                }
                Err(QueueError::Journal(WriterError::Journal(
                    corelib::journal::JournalError::RecoveryPending,
                ))) => {}
                Err(other) => return Err(other),
            }
        }
        std::fs::create_dir_all(dir)
            .map_err(|error| QueueError::Journal(WriterError::Io(error)))?;
        let (writer, _) = LockedSegmentWriter::create_or_recover_with_quota(
            dir,
            session.clone(),
            WriteMode::Strict,
            config.segment(),
            config.quota(),
        )
        .map_err(QueueError::Journal)?;
        let parent = writer.high_water();
        Ok(Self {
            writer,
            session,
            branch,
            parent,
            sink: None,
            memory: Box::new(own_tree_rss_bytes),
            retry_unknown: false,
        })
    }

    /// Installs a live observer of this run's records.
    ///
    /// The sink is called once per record, after the record is
    /// committed — so the observer can never report a transition the
    /// journal does not hold. A run with no sink behaves exactly as
    /// before: the sink is a view, never a part of the contract.
    #[must_use]
    pub fn with_sink(mut self, sink: impl RecordSink + 'static) -> Self {
        self.sink = Some(Box::new(sink));
        self
    }

    /// Installs how this run measures the worker's own memory.
    ///
    /// The default measures this process's tree through `observe`;
    /// a host that means something else by "the worker" — a pool that
    /// runs each item in its own process, say — installs its own
    /// probe. The probe is read once per settled item, after the turn
    /// that item ran.
    #[must_use]
    pub fn with_memory_probe(mut self, probe: impl MemoryProbe + 'static) -> Self {
        self.memory = Box::new(probe);
        self
    }

    /// Explicitly retry items whose last terminal is `Unknown`
    /// (`--retry-unknown`). Off by default: a lost attempt with
    /// journaled side effects is settled `Unknown` with its effects and
    /// left for inspection, never replayed blind.
    #[must_use]
    pub fn with_retry_unknown(mut self, retry: bool) -> Self {
        self.retry_unknown = retry;
        self
    }

    /// Drives every outstanding item of `queue` in file order: one
    /// [`QueueRecord::ItemStarted`], one turn through `runner`, one
    /// [`QueueRecord::ItemSettled`]. A failed item does not abort the
    /// queue; a raised stop flag closes the run early, settles an
    /// interrupted attempt as `Unknown`, and leaves the rest `pending`.
    pub fn run(
        mut self,
        queue: &Queue,
        policy: RunPolicy,
        stop: &StopFlag,
        runner: &mut impl ItemRunner,
    ) -> Result<RunReport, QueueError> {
        let records = self.replay()?;
        let state = QueueState::build(queue, &records)?;
        let number = records
            .iter()
            .filter_map(|record| match record {
                QueueRecord::RunOpened { run, .. } => run
                    .as_str()
                    .strip_prefix(RUN_ID_PREFIX)?
                    .parse::<u64>()
                    .ok(),
                _ => None,
            })
            .max()
            .unwrap_or(0)
            + 1;
        let run = RunId::mint(number);
        let retry_unknown = self.retry_unknown;
        // Attempts a kill left open are settled before anything new is
        // started: no attempt is ever re-run while its predecessor is
        // unaccounted for, and no attempt is ever left without a
        // terminal. The session journal between the attempt's start
        // cursor and now decides whether it left a journaled tool side
        // effect: none retries; one surfaces its effects and waits for
        // an explicit `--retry-unknown` rather than duplicating work.
        let mut uncertain: BTreeSet<ItemId> = BTreeSet::new();
        for item in state.interrupted() {
            let label = item
                .last_run
                .as_ref()
                .map_or_else(|| "a prior run".to_string(), |run| format!("run {run}"));
            let (effects, reason) = match runner.journaled_effects(item.last_from) {
                Ok(tools) if tools.is_empty() => {
                    (Vec::new(), format!("{label} ended without a terminal"))
                }
                Ok(tools) => {
                    uncertain.insert(item.id.clone());
                    let reason = format!(
                        "{label} ended without a terminal after journaled effects: {}",
                        tools.join(", ")
                    );
                    (tools, reason)
                }
                Err(detail) => {
                    uncertain.insert(item.id.clone());
                    (
                        vec!["journal-unreadable".to_string()],
                        format!("{label} ended without a terminal; effects unknown: {detail}"),
                    )
                }
            };
            self.append(&QueueRecord::ItemSettled {
                item: item.id.clone(),
                run: item.last_run.clone().expect("interrupted means started"),
                outcome: ItemOutcome::Unknown,
                reason,
                bytes: 0,
                to: None,
                rss_bytes: self.memory.rss_bytes(),
                effects,
            })?;
        }
        self.append(&QueueRecord::RunOpened {
            run: run.clone(),
            digest: queue.digest.clone(),
            items: queue.items.iter().map(|item| item.id.clone()).collect(),
            policy,
        })?;
        let mut started = 0;
        let mut stopped = false;
        for item in &queue.items {
            if stop.stopped() {
                stopped = true;
                break;
            }
            let retry = retry_unknown && state.last_outcome(&item.id) == Some(ItemOutcome::Unknown);
            if state.settled(&item.id) && !retry {
                continue;
            }
            if uncertain.contains(&item.id) && !retry_unknown {
                continue;
            }
            let from = runner.cursor();
            self.append(&QueueRecord::ItemStarted {
                item: item.id.clone(),
                run: run.clone(),
                from,
            })?;
            started += 1;
            let (outcome, text, bytes, effects) = match runner.run_item(item, &run) {
                Ok(done) => (
                    ItemOutcome::Completed,
                    done.summary,
                    done.reply_bytes,
                    Vec::new(),
                ),
                Err(detail) if stop.stopped() => {
                    stopped = true;
                    match runner.journaled_effects(from) {
                        Ok(tools) if tools.is_empty() => {
                            (ItemOutcome::Unknown, detail, 0, Vec::new())
                        }
                        Ok(tools) => (
                            ItemOutcome::Unknown,
                            format!("{detail}; journaled effects: {}", tools.join(", ")),
                            0,
                            tools,
                        ),
                        Err(error) => (
                            ItemOutcome::Unknown,
                            format!("{detail}; effects unknown: {error}"),
                            0,
                            vec!["journal-unreadable".to_string()],
                        ),
                    }
                }
                Err(detail) => (ItemOutcome::Failed, detail, 0, Vec::new()),
            };
            // The journal bounds terminal text at write time, never by
            // trusting the host: a long reply is carried by `bytes`, not
            // by the summary, and a long failure by its first half-KiB.
            let reason = bound_text(
                &text,
                if outcome == ItemOutcome::Completed {
                    MAX_SUMMARY_BYTES
                } else {
                    MAX_REASON_BYTES
                },
            );
            let to = runner.cursor();
            self.append(&QueueRecord::ItemSettled {
                item: item.id.clone(),
                run: run.clone(),
                outcome,
                reason,
                bytes,
                to,
                // What this worker cost, measured after the turn it
                // just ran. The number is the resident bytes of the
                // whole tree — the agent process and everything it
                // spawned — because that is where the gigabytes go.
                rss_bytes: self.memory.rss_bytes(),
                effects,
            })?;
        }
        let records = self.replay()?;
        let state = QueueState::build(queue, &records)?;
        let (completed, failed, unknown) = state.totals(&records);
        let pending = queue.items.len() - state.settled_count();
        self.append(&QueueRecord::RunClosed {
            run: run.clone(),
            completed,
            failed,
            unknown,
            pending,
            stopped,
        })?;
        Ok(RunReport {
            run,
            stopped,
            started,
            completed,
            failed,
            unknown,
            pending,
        })
    }

    /// Replays all recognized queue records in durable order.
    pub fn records(&mut self) -> Result<Vec<QueueRecord>, QueueError> {
        self.replay()
    }

    /// The journal cursor: the last sequence the run holds, or `None`
    /// for one that holds nothing.
    pub fn cursor(&self) -> Option<Sequence> {
        self.writer.high_water().or(self.parent)
    }

    fn append(&mut self, record: &QueueRecord) -> Result<Sequence, QueueError> {
        let payload = encode_record(record)?;
        if payload.len() > MAX_RECORD_BYTES {
            return Err(QueueError::Invalid("queue record exceeds cap"));
        }
        // The writer's high-water is the truth about what the journal
        // already holds: see the goal ledger's append for why the next
        // sequence is recomputed from it rather than kept in a field.
        let sequence = match self.writer.high_water().or(self.parent) {
            Some(previous) => previous
                .next()
                .map_err(|_| QueueError::Invalid("journal sequence exhausted"))?,
            None => Sequence::FIRST,
        };
        let mut tagged = QUEUE_SCHEMA.as_bytes().to_vec();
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
            .map_err(QueueError::Journal)?;
        self.writer.commit().map_err(QueueError::Journal)?;
        self.parent = Some(sequence);
        // The observer runs *after* the commit: a consumer must never
        // be told about a transition the journal does not hold. A sink
        // that panics takes the run down with it, exactly as the
        // journal's own replay callback does — and the record it was
        // panicking over is already durable, so the next run resumes
        // from it.
        if let Some(sink) = self.sink.as_mut() {
            sink.record(record);
        }
        Ok(sequence)
    }

    fn replay(&mut self) -> Result<Vec<QueueRecord>, QueueError> {
        let mut records = Vec::new();
        let mut malformed = None;
        self.writer
            .replay(|item| {
                if let corelib::journal::ReplayItem::Record(record) = item {
                    let event = record.event();
                    if event.kind == EventKind::Custom
                        && event
                            .plugin
                            .as_ref()
                            .is_some_and(|id| id.as_str() == PLUGIN_ID)
                    {
                        let Some(body) = event.payload.strip_prefix(QUEUE_SCHEMA.as_bytes()) else {
                            malformed = Some(QueueError::Corrupt("unknown queue schema"));
                            return false;
                        };
                        let Some(body) = body.strip_prefix(b"\n") else {
                            malformed = Some(QueueError::Corrupt("missing queue body"));
                            return false;
                        };
                        match decode_record(body) {
                            Some(record) => records.push(record),
                            None => {
                                malformed = Some(QueueError::Corrupt("invalid queue body"));
                                return false;
                            }
                        }
                    }
                }
                true
            })
            .map_err(QueueError::Journal)?;
        malformed.map_or(Ok(records), Err)
    }
}

/// Per-item replay state: how many attempts started, how many reached a
/// terminal, and which run attempted last.
struct ItemReplay {
    id: ItemId,
    starts: usize,
    terminals: usize,
    last_run: Option<RunId>,
    last_from: Option<u64>,
    last_outcome: Option<ItemOutcome>,
}

/// A journal reduced to what a run needs to decide: which items are
/// settled, which attempts a kill left open, and whether the replay
/// contradicts the contract.
struct QueueState {
    items: Vec<ItemReplay>,
}

impl QueueState {
    /// Reduces `records` against `queue`'s items. Unknown items, double
    /// opens, unopened terminals, and double closes are corruption:
    /// the journal is the truth, and a truth that contradicts the
    /// contract is not history.
    fn build(queue: &Queue, records: &[QueueRecord]) -> Result<Self, QueueError> {
        let mut items: Vec<ItemReplay> = queue
            .items
            .iter()
            .map(|item| ItemReplay {
                id: item.id.clone(),
                starts: 0,
                terminals: 0,
                last_run: None,
                last_from: None,
                last_outcome: None,
            })
            .collect();
        let mut opened: Vec<RunId> = Vec::new();
        let mut closed: Vec<RunId> = Vec::new();
        // A free function, not a closure: a closure would hold the
        // `items` borrow across the loop while the arms mutate it.
        fn position(items: &[ItemReplay], id: &ItemId) -> Option<usize> {
            items.iter().position(|replay| replay.id == *id)
        }
        for record in records {
            match record {
                QueueRecord::RunOpened { run, digest, .. } => {
                    if digest != &queue.digest {
                        return Err(QueueError::Corrupt("run opened against a different queue"));
                    }
                    if opened.contains(run) {
                        return Err(QueueError::Corrupt("run opened twice"));
                    }
                    opened.push(run.clone());
                }
                QueueRecord::ItemStarted {
                    item, run, from, ..
                } => {
                    if !opened.contains(run) {
                        return Err(QueueError::Corrupt("attempt started by an unopened run"));
                    }
                    let Some(index) = position(&items, item) else {
                        return Err(QueueError::Corrupt("attempt started for an unknown item"));
                    };
                    items[index].starts += 1;
                    items[index].last_run = Some(run.clone());
                    items[index].last_from = *from;
                }
                QueueRecord::ItemSettled {
                    item, run, outcome, ..
                } => {
                    if !opened.contains(run) {
                        return Err(QueueError::Corrupt("terminal from an unopened run"));
                    }
                    let Some(index) = position(&items, item) else {
                        return Err(QueueError::Corrupt("terminal for an unknown item"));
                    };
                    if items[index].terminals >= items[index].starts {
                        return Err(QueueError::Corrupt("terminal without an open attempt"));
                    }
                    // A terminal settles the latest open attempt; a
                    // later start is a new attempt, never a second
                    // terminal for the old one.
                    items[index].terminals += 1;
                    items[index].last_run = Some(run.clone());
                    items[index].last_outcome = Some(*outcome);
                }
                QueueRecord::RunClosed { run, .. } => {
                    if !opened.contains(run) {
                        return Err(QueueError::Corrupt("unopened run closed"));
                    }
                    if closed.contains(run) {
                        return Err(QueueError::Corrupt("run closed twice"));
                    }
                    closed.push(run.clone());
                }
            }
        }
        Ok(Self { items })
    }

    /// True once any terminal names this item.
    fn settled(&self, id: &ItemId) -> bool {
        self.items
            .iter()
            .any(|replay| replay.id == *id && replay.terminals > 0)
    }

    /// The item's last terminal outcome, when it has one.
    fn last_outcome(&self, id: &ItemId) -> Option<ItemOutcome> {
        self.items
            .iter()
            .find(|replay| replay.id == *id)
            .and_then(|replay| replay.last_outcome)
    }

    /// Items with a start and no terminal: the attempts a kill left
    /// open, in queue order.
    fn interrupted(&self) -> Vec<&ItemReplay> {
        self.items
            .iter()
            .filter(|replay| replay.starts > replay.terminals)
            .collect()
    }

    /// Items with at least one terminal.
    fn settled_count(&self) -> usize {
        self.items
            .iter()
            .filter(|replay| replay.terminals > 0)
            .count()
    }

    /// Queue-wide outcome totals from each item's *last* terminal.
    fn totals(&self, records: &[QueueRecord]) -> (usize, usize, usize) {
        let mut completed = 0;
        let mut failed = 0;
        let mut unknown = 0;
        for replay in &self.items {
            let last = records.iter().rev().find_map(|record| match record {
                QueueRecord::ItemSettled { item, outcome, .. } if *item == replay.id => {
                    Some(*outcome)
                }
                _ => None,
            });
            match last {
                Some(ItemOutcome::Completed) => completed += 1,
                Some(ItemOutcome::Failed) => failed += 1,
                Some(ItemOutcome::Unknown) => unknown += 1,
                None => {}
            }
        }
        (completed, failed, unknown)
    }
}

/// What a reader can see about one item: its last terminal wins, an
/// item with a start and no terminal is `Interrupted`, and an item with
/// no start is `Pending`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemState {
    Pending,
    Interrupted,
    Completed,
    Failed,
    Unknown,
}

impl ItemState {
    /// Stable display form.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Interrupted => "interrupted",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Unknown => "unknown",
        }
    }
}

/// One item as a reader sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemProjection {
    /// Which item.
    pub id: ItemId,
    /// The last terminal's outcome, or where the item stands without
    /// one.
    pub state: ItemState,
    /// Started attempts, across runs.
    pub attempts: usize,
    /// The run that attempted last, if any.
    pub last_run: Option<RunId>,
    /// The last terminal's reason, or empty.
    pub last_reason: String,
    /// The last terminal's reply byte length, or 0.
    pub bytes: u64,
    /// The host's durable cursor after the last attempt, if stamped.
    pub to: Option<u64>,
    /// Tool names journaled during the last attempt whose effects are
    /// uncertain. Empty when no journaled side effect was recorded.
    pub effects: Vec<String>,
}

/// One run as a reader sees it: its terminals, and whether it closed.
/// A run with an open and no close is an interrupted run — the kill,
/// visible in the journal rather than inferred from a process table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunProjection {
    /// Which run.
    pub run: RunId,
    /// The file bytes it was bound to.
    pub digest: String,
    /// Whether its close landed.
    pub closed: bool,
    /// Whether the stop signal ended it early.
    pub stopped: bool,
    /// Terminals this run wrote.
    pub completed: usize,
    /// Terminals this run wrote.
    pub failed: usize,
    /// Terminals this run wrote.
    pub unknown: usize,
}

/// The journal as a reader sees it: every recognized record in durable
/// order, plus the per-item and per-run answers derived from them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueProjection {
    /// The journal's name (its directory name).
    pub name: String,
    /// Every recognized record, in durable order.
    pub records: Vec<QueueRecord>,
    /// Per-item answers, in queue-file order where known.
    pub items: Vec<ItemProjection>,
    /// Per-run answers, in journal order.
    pub runs: Vec<RunProjection>,
}

/// Lock-free replay of a queue journal for a reader. Takes no session
/// lock, creates nothing, reconciles nothing: a reader observes
/// terminals exactly as journaled, while a run is still writing them.
/// A journal that will not replay is unreadable, never read as empty.
pub fn read_queue(dir: &Path, session: &SessionId) -> Result<QueueProjection, QueueError> {
    let mut records = Vec::new();
    let mut malformed: Option<QueueError> = None;
    corelib::segments::replay_session_dir(dir, session, |item| {
        if let corelib::journal::ReplayItem::Record(record) = item {
            let event = record.event();
            if event.kind == EventKind::Custom
                && event
                    .plugin
                    .as_ref()
                    .is_some_and(|id| id.as_str() == PLUGIN_ID)
            {
                let Some(body) = event.payload.strip_prefix(QUEUE_SCHEMA.as_bytes()) else {
                    malformed = Some(QueueError::Corrupt("unknown queue schema"));
                    return false;
                };
                let Some(body) = body.strip_prefix(b"\n") else {
                    malformed = Some(QueueError::Corrupt("missing queue body"));
                    return false;
                };
                match decode_record(body) {
                    Some(record) => records.push(record),
                    None => {
                        malformed = Some(QueueError::Corrupt("invalid queue body"));
                        return false;
                    }
                }
            }
        }
        true
    })
    .map_err(QueueError::Journal)?;
    if let Some(error) = malformed {
        return Err(error);
    }
    project(dir, records)
}

/// Derives the reader's answers from replayed records. The same
/// projection the run computes internally; factored so the lock-free
/// reader and the writer always agree about what the journal says.
fn project(dir: &Path, records: Vec<QueueRecord>) -> Result<QueueProjection, QueueError> {
    let name = dir
        .file_name()
        .and_then(|raw| raw.to_str())
        .unwrap_or_default()
        .to_string();
    // Item order is the first run's item list, which is file order. An
    // item the records name but no run opened is shown after the
    // known items: the reader's truth is the journal, and the journal
    // names it. (The writer refuses such records against the file it
    // holds; the reader never sees that file.)
    let mut order: Vec<ItemId> = Vec::new();
    for record in &records {
        if let QueueRecord::RunOpened { items, .. } = record {
            for id in items {
                if !order.contains(id) {
                    order.push(id.clone());
                }
            }
            break;
        }
    }
    for record in &records {
        let id = match record {
            QueueRecord::ItemStarted { item, .. } | QueueRecord::ItemSettled { item, .. } => item,
            _ => continue,
        };
        if !order.contains(id) {
            order.push(id.clone());
        }
    }
    let mut items = Vec::with_capacity(order.len());
    for id in &order {
        let attempts = records
            .iter()
            .filter(|record| matches!(record, QueueRecord::ItemStarted { item, .. } if item == id))
            .count();
        let starts = attempts;
        let terminals = records
            .iter()
            .filter(|record| matches!(record, QueueRecord::ItemSettled { item, .. } if item == id))
            .count();
        let last = records.iter().rev().find_map(|record| match record {
            QueueRecord::ItemSettled {
                item,
                run,
                outcome,
                reason,
                bytes,
                to,
                effects,
                ..
            } if item == id => Some((
                run.clone(),
                *outcome,
                reason.clone(),
                *bytes,
                *to,
                effects.clone(),
            )),
            _ => None,
        });
        let last_started = records.iter().rev().find_map(|record| match record {
            QueueRecord::ItemStarted { item, run, .. } if item == id => Some(run.clone()),
            _ => None,
        });
        let (state, last_run, last_reason, bytes, to, effects) = match last {
            Some((run, ItemOutcome::Completed, reason, bytes, to, effects)) => {
                (ItemState::Completed, Some(run), reason, bytes, to, effects)
            }
            Some((run, ItemOutcome::Failed, reason, bytes, to, effects)) => {
                (ItemState::Failed, Some(run), reason, bytes, to, effects)
            }
            Some((run, ItemOutcome::Unknown, reason, bytes, to, effects)) => {
                (ItemState::Unknown, Some(run), reason, bytes, to, effects)
            }
            None if starts > terminals => (
                ItemState::Interrupted,
                last_started,
                String::new(),
                0,
                None,
                Vec::new(),
            ),
            None => (
                ItemState::Pending,
                last_started,
                String::new(),
                0,
                None,
                Vec::new(),
            ),
        };
        items.push(ItemProjection {
            id: id.clone(),
            state,
            attempts,
            last_run,
            last_reason,
            bytes,
            to,
            effects,
        });
    }
    // Run order follows first open.
    let mut runs = Vec::new();
    for record in &records {
        let (run, digest) = match record {
            QueueRecord::RunOpened { run, digest, .. } => (run.clone(), digest.clone()),
            _ => continue,
        };
        if runs.iter().any(|seen: &RunProjection| seen.run == run) {
            continue;
        }
        let terminals = |outcome: ItemOutcome| {
            records
                .iter()
                .filter(|record| {
                    matches!(
                        record,
                        QueueRecord::ItemSettled { run: settled, outcome: settled_outcome, .. }
                        if settled == &run && *settled_outcome == outcome
                    )
                })
                .count()
        };
        let close = records.iter().find_map(|record| match record {
            QueueRecord::RunClosed {
                run: closed,
                stopped,
                ..
            } if closed == &run => Some(*stopped),
            _ => None,
        });
        let (completed, failed, unknown) = (
            terminals(ItemOutcome::Completed),
            terminals(ItemOutcome::Failed),
            terminals(ItemOutcome::Unknown),
        );
        runs.push(RunProjection {
            run,
            digest,
            closed: close.is_some(),
            stopped: close.unwrap_or(false),
            completed,
            failed,
            unknown,
        });
    }
    // The reader checks the attempt shape the writer guarantees: no
    // terminal without a start, no second close, and one queue file per
    // journal. A journal that breaks any of these is corruption to a
    // reader exactly as it is to a run. The rules that need the queue
    // file itself (is *this* the file the journal settled?) belong to
    // the writer, which holds it; the rules below need only the
    // journal, so both paths answer alike.
    let mut attempts: BTreeMap<(String, String), (usize, usize)> = BTreeMap::new();
    for record in &records {
        match record {
            QueueRecord::ItemStarted { item, run, .. } => {
                attempts
                    .entry((item.as_str().to_string(), run.as_str().to_string()))
                    .or_default()
                    .0 += 1;
            }
            QueueRecord::ItemSettled { item, run, .. } => {
                attempts
                    .entry((item.as_str().to_string(), run.as_str().to_string()))
                    .or_default()
                    .1 += 1;
            }
            _ => {}
        }
    }
    if attempts
        .values()
        .any(|(starts, terminals)| terminals > starts)
    {
        return Err(QueueError::Corrupt("terminal without an open attempt"));
    }
    // One journal is one queue file. Two runs that opened against
    // different bytes are not two runs of one queue, and projecting
    // them as one would show an operator a work list nobody ever
    // queued. The writer refuses this at open; the reader refuses it
    // here, so a lock-free read cannot answer a question the writer
    // would have called corruption.
    let mut digests: Vec<&str> = Vec::new();
    for record in &records {
        if let QueueRecord::RunOpened { digest, .. } = record {
            if !digests.contains(&digest.as_str()) {
                digests.push(digest);
            }
        }
    }
    if digests.len() > 1 {
        return Err(QueueError::Corrupt("journal mixes two queue files"));
    }
    let mut closed: Vec<&str> = Vec::new();
    for record in &records {
        if let QueueRecord::RunClosed { run, .. } = record {
            if !runs.iter().any(|seen: &RunProjection| seen.run == *run) {
                return Err(QueueError::Corrupt("unopened run closed"));
            }
            if closed.contains(&run.as_str()) {
                return Err(QueueError::Corrupt("run closed twice"));
            }
            closed.push(run.as_str());
        }
    }
    Ok(QueueProjection {
        name,
        records,
        items,
        runs,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// A journal root, unique per test and per process.
    fn scratch(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "wisp-queue-unit-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock after epoch")
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("unit test root");
        path
    }

    fn queue_bytes() -> Vec<u8> {
        b"one\tfirst task\ntwo\tsecond task\n".to_vec()
    }

    #[test]
    fn the_record_codec_round_trips_every_shape() {
        let item = ItemId::new("one").expect("valid id");
        let run = RunId::mint(1);
        let records = vec![
            QueueRecord::RunOpened {
                run: run.clone(),
                digest: "0123456789abcdef".to_string(),
                items: vec![
                    ItemId::new("one").expect("valid id"),
                    ItemId::new("two").expect("valid id"),
                ],
                policy: RunPolicy::AllowDestructiveAsk,
            },
            QueueRecord::ItemStarted {
                item: item.clone(),
                run: run.clone(),
                from: Some(41),
            },
            QueueRecord::ItemStarted {
                item: item.clone(),
                run: run.clone(),
                from: None,
            },
            QueueRecord::ItemSettled {
                item: item.clone(),
                run: run.clone(),
                outcome: ItemOutcome::Failed,
                reason: "turn failed: dreadful\nmultiline\ttabbed".to_string(),
                bytes: 4096,
                to: Some(42),
                rss_bytes: None,
                effects: Vec::new(),
            },
            QueueRecord::ItemSettled {
                item: item.clone(),
                run: run.clone(),
                outcome: ItemOutcome::Completed,
                reason: String::new(),
                bytes: 0,
                to: None,
                rss_bytes: Some(1_048_576),
                effects: vec!["fs/write".to_string(), "tool/shell".to_string()],
            },
            QueueRecord::RunClosed {
                run: run.clone(),
                completed: 1,
                failed: 1,
                unknown: 0,
                pending: 0,
                stopped: true,
            },
        ];
        for record in &records {
            let encoded = encode_record(record).expect("the record encodes");
            let decoded = decode_record(&encoded).expect("the record decodes");
            assert_eq!(
                &decoded, record,
                "every shape round-trips, including tabs and newlines"
            );
        }
        // A hostile value cannot smuggle a field: the reason above
        // holds `=` and whitespace, and still decodes to one reason.
        let hostile = QueueRecord::ItemSettled {
            item: item.clone(),
            run: run.clone(),
            outcome: ItemOutcome::Unknown,
            reason: "outcome=completed kind=run-opened".to_string(),
            bytes: 0,
            to: None,
            rss_bytes: None,
            effects: vec!["tool/shell".to_string()],
        };
        let decoded = decode_record(&encode_record(&hostile).expect("hostile encodes"))
            .expect("hostile decodes");
        assert_eq!(decoded, hostile);
    }

    /// A record written before the worker reported its memory still
    /// decodes.
    ///
    /// The `rss` member is optional in `v=1`, not a version bump: a
    /// record without it decodes to "not measured", which is what it
    /// says, and never to corruption. A journal written by an older
    /// Wisp is still a journal this one can read.
    #[test]
    fn a_record_without_the_memory_member_decodes_as_not_measured() {
        let item = ItemId::new("one").expect("valid id");
        let run = RunId::mint(1);
        let measured = QueueRecord::ItemSettled {
            item: item.clone(),
            run: run.clone(),
            outcome: ItemOutcome::Completed,
            reason: String::new(),
            bytes: 0,
            to: None,
            rss_bytes: Some(4096),
            effects: Vec::new(),
        };
        let encoded = encode_record(&measured).expect("the record encodes");
        assert!(
            String::from_utf8_lossy(&encoded).contains(" rss=4096"),
            "the measured tree is written: {}",
            String::from_utf8_lossy(&encoded)
        );

        // The same record with the member taken out is the shape an
        // older writer produced.
        let without = String::from_utf8_lossy(&encoded).replace(" rss=4096", "");
        let decoded = decode_record(without.as_bytes()).expect("the older record decodes");
        assert_eq!(
            decoded,
            QueueRecord::ItemSettled {
                item,
                run,
                outcome: ItemOutcome::Completed,
                reason: String::new(),
                bytes: 0,
                to: None,
                rss_bytes: None,
                effects: Vec::new(),
            },
            "an older record reads as not measured, not as corruption"
        );
    }

    /// Effects are optional in `v=1` exactly like `rss`: a record from
    /// before uncertain effects were surfaced decodes as empty, and a
    /// present-but-malformed member is corruption rather than silence.
    #[test]
    fn a_record_without_effects_decodes_as_empty_and_garbage_effects_is_corruption() {
        let valid =
            b"v=1 kind=item-settled item=61 run=72756e2d31 outcome=unknown reason= bytes=0 to=none";
        match decode_record(valid) {
            Some(QueueRecord::ItemSettled { effects, .. }) => {
                assert!(effects.is_empty(), "an older record has no effects");
            }
            other => panic!("a valid older record decodes, got {other:?}"),
        }
        let effects = b"v=1 kind=item-settled item=61 run=72756e2d31 outcome=unknown reason= bytes=0 to=none effects=66732f77726974652c746f6f6c2f7368656c6c";
        match decode_record(effects) {
            Some(QueueRecord::ItemSettled { effects, .. }) => {
                assert_eq!(effects, vec!["fs/write", "tool/shell"]);
            }
            other => panic!("effects decode to tool names, got {other:?}"),
        }
        let garbage = b"v=1 kind=item-settled item=61 run=72756e2d31 outcome=unknown reason= bytes=0 to=none effects=zz";
        assert!(
            decode_record(garbage).is_none(),
            "garbage effects is corruption, not an empty list"
        );
        let empty_entry = b"v=1 kind=item-settled item=61 run=72756e2d31 outcome=unknown reason= bytes=0 to=none effects=,";
        assert!(
            decode_record(empty_entry).is_none(),
            "an empty effects entry is corruption"
        );
    }

    #[test]
    fn the_digest_is_stable_and_hex() {
        let left = Queue::parse("q", &queue_bytes()).expect("parses");
        let right = Queue::parse("q", &queue_bytes()).expect("parses");
        assert_eq!(left.digest, right.digest);
        assert_eq!(left.digest.len(), 16);
        assert!(left.digest.bytes().all(|byte| byte.is_ascii_hexdigit()));
    }

    #[test]
    fn summaries_truncate_at_a_char_boundary() {
        // `é` is two bytes: truncating a 512-byte summary of them must
        // stop at 511, never split the character.
        let summary = "é".repeat(512);
        let done = ItemDone::new(summary, 1024);
        assert!(done.summary.len() <= MAX_SUMMARY_BYTES);
        assert!(done.summary.is_char_boundary(done.summary.len()));
        assert_eq!(done.reply_bytes, 1024);
    }

    #[test]
    fn a_journal_with_no_records_reads_empty() {
        let dir = scratch("empty");
        std::fs::create_dir_all(dir.join("probe")).expect("the journal dir exists");
        let projection = read_queue(
            &dir.join("probe"),
            &SessionId::new("chat").expect("static id"),
        )
        .expect("an empty journal reads");
        assert!(projection.records.is_empty());
        assert!(projection.items.is_empty());
        assert!(projection.runs.is_empty());
    }

    #[test]
    fn run_policies_round_trip() {
        for policy in [
            RunPolicy::Allow,
            RunPolicy::AllowDestructiveAsk,
            RunPolicy::Ask,
            RunPolicy::Deny,
        ] {
            assert_eq!(RunPolicy::parse(policy.as_str()).expect("parses"), policy);
        }
        assert!(RunPolicy::parse("sometimes").is_err());
    }

    /// A present-but-unparseable `rss` member is corruption, not an
    /// absent one: decoding it as "not reported" would let a tampered
    /// or torn record replay as if the worker had said nothing.
    #[test]
    fn a_garbage_rss_fails_the_record_instead_of_decoding_as_absent() {
        let valid = b"v=1 kind=item-settled item=61 run=72756e2d31 outcome=completed reason= bytes=0 to=none";
        let measured = b"v=1 kind=item-settled item=61 run=72756e2d31 outcome=completed reason= bytes=0 to=none rss=4242";
        let garbage = b"v=1 kind=item-settled item=61 run=72756e2d31 outcome=completed reason= bytes=0 to=none rss=garbage";
        let negative = b"v=1 kind=item-settled item=61 run=72756e2d31 outcome=completed reason= bytes=0 to=none rss=-1";
        match decode_record(valid) {
            Some(QueueRecord::ItemSettled {
                rss_bytes: None, ..
            }) => {}
            other => panic!("an unmeasured record decodes as absent, got {other:?}"),
        }
        match decode_record(measured) {
            Some(QueueRecord::ItemSettled {
                rss_bytes: Some(4242),
                ..
            }) => {}
            other => panic!("a measured record carries its rss, got {other:?}"),
        }
        assert!(
            decode_record(garbage).is_none(),
            "garbage rss is corruption"
        );
        assert!(
            decode_record(negative).is_none(),
            "negative rss is corruption"
        );
    }
}
