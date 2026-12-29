//! Hook invocation receipts (`docs/design/hook-receipts-v0.md`): one
//! durable `eve/hook-receipt-v0` custom envelope per hook invocation.
//!
//! The journal is a dedicated locked segment journal under the session
//! root's `hook-receipts/` directory (same writer discipline as the
//! `goals/` side journal): the session's main `segments/` journal has
//! one writer held by the loop, so receipts take their own journal and
//! keep their own dense sequence. A receipt records the hook, the
//! hookable fact, the declared channel scope, the closed outcome
//! vocabulary, the bounded verdict text, and the invocation's order
//! within its fact dispatch.

use std::path::Path;

use corelib::segments::{replay_session_dir, LockedSegmentWriter, SegmentConfig};
use corelib::writer::WriteMode;
use corelib::{
    encode_envelope, BranchId, EventEnvelope, EventKind, PluginId, SchemaVersion, Sequence,
    SessionId,
};

use crate::wire;

/// Custom-envelope schema for one hook invocation receipt.
pub const RECEIPT_SCHEMA: &str = "eve/hook-receipt-v0";
/// Plugin provenance stamped on receipt envelopes.
pub const RECEIPT_PLUGIN: &str = "hooks";
/// Payload version of the receipt record.
pub const RECEIPT_VERSION: u64 = 1;
/// Largest receipt JSON payload the host writes or reads.
pub const MAX_RECEIPT_BYTES: usize = 1024;
/// Largest number of receipts one session journal may hold.
pub const MAX_SESSION_RECEIPTS: usize = 4096;
/// Side-journal directory under a session root.
pub const HOOK_RECEIPTS_DIR: &str = "hook-receipts";
/// Journal budget for the receipt segment writer.
const RECEIPT_JOURNAL_BUDGET_BYTES: u64 = 1 << 26;

/// The hook point a receipt was produced by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReceiptKind {
    PreTool,
    PostTool,
    Turn,
    Session,
    Observe,
}

impl ReceiptKind {
    pub const ALL: &'static [ReceiptKind] = &[
        ReceiptKind::PreTool,
        ReceiptKind::PostTool,
        ReceiptKind::Turn,
        ReceiptKind::Session,
        ReceiptKind::Observe,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PreTool => "pre_tool",
            Self::PostTool => "post_tool",
            Self::Turn => "turn",
            Self::Session => "session",
            Self::Observe => "observe",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "pre_tool" => Some(Self::PreTool),
            "post_tool" => Some(Self::PostTool),
            "turn" => Some(Self::Turn),
            "session" => Some(Self::Session),
            "observe" => Some(Self::Observe),
            _ => None,
        }
    }
}

/// The closed outcome vocabulary of a receipt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReceiptOutcome {
    Allow,
    Deny,
    Retire,
    ObserveNoop,
    Error,
}

impl ReceiptOutcome {
    pub const ALL: &'static [ReceiptOutcome] = &[
        ReceiptOutcome::Allow,
        ReceiptOutcome::Deny,
        ReceiptOutcome::Retire,
        ReceiptOutcome::ObserveNoop,
        ReceiptOutcome::Error,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Deny => "deny",
            Self::Retire => "retire",
            Self::ObserveNoop => "observe-noop",
            Self::Error => "error",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "allow" => Some(Self::Allow),
            "deny" => Some(Self::Deny),
            "retire" => Some(Self::Retire),
            "observe-noop" => Some(Self::ObserveNoop),
            "error" => Some(Self::Error),
            _ => None,
        }
    }
}

/// One hook invocation receipt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookReceipt {
    /// Subscription name invoked.
    pub hook: String,
    /// Invocation channel.
    pub kind: ReceiptKind,
    /// Hookable fact name (or the point word for class-based points).
    pub fact: String,
    /// Declared channel scope word (`*`, `<adapter>`, `<adapter>:<scope>`).
    pub scope: String,
    /// Closed outcome.
    pub outcome: ReceiptOutcome,
    /// 0-based invocation index within the fact dispatch.
    pub order: u32,
    /// Bounded verdict/reason/error text; empty when none.
    pub text: String,
}

impl HookReceipt {
    /// Builds a receipt, sanitising the free text with the v0 hook-text
    /// policy (`head`: ASCII graphics and space, at most
    /// `MAX_HOOK_TEXT_CHARS`).
    pub fn new(
        hook: String,
        kind: ReceiptKind,
        fact: impl Into<String>,
        scope: impl Into<String>,
        outcome: ReceiptOutcome,
        order: u32,
        text: &str,
    ) -> Self {
        Self {
            hook,
            kind,
            fact: fact.into(),
            scope: scope.into(),
            outcome,
            order,
            text: crate::head(text),
        }
    }
}

/// One replayed receipt with its journal sequence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceiptRecord {
    pub sequence: Sequence,
    pub receipt: HookReceipt,
}

fn valid_hook(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= crate::MAX_SESSION_FIELD_BYTES
        && raw.bytes().all(|b| b.is_ascii_graphic())
}

fn valid_fact(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 64
        && raw
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn valid_scope(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 64
        && raw.bytes().all(|b| {
            b.is_ascii_lowercase()
                || b.is_ascii_digit()
                || matches!(b, b'.' | b'-' | b'_' | b':' | b'*')
        })
}

fn valid_text(raw: &str) -> bool {
    raw.chars().count() <= crate::MAX_HOOK_TEXT_CHARS
        && raw.chars().all(|c| c.is_ascii_graphic() || c == ' ')
}

/// Validates one receipt before encoding or after parsing.
pub fn validate_receipt(receipt: &HookReceipt) -> Result<(), String> {
    if !valid_hook(&receipt.hook) {
        return Err("receipt hook is empty or outside its bound".to_string());
    }
    if !valid_fact(&receipt.fact) {
        return Err("receipt fact is outside its bound".to_string());
    }
    if !valid_scope(&receipt.scope) {
        return Err("receipt scope is outside its bound".to_string());
    }
    if !valid_text(&receipt.text) {
        return Err("receipt text is outside its bound".to_string());
    }
    Ok(())
}

/// Sink a hook chain writes receipts to. A chain with no sink keeps the
/// v1 behaviour byte for byte.
pub trait ReceiptSink {
    /// Appends one receipt, returning its journal sequence.
    fn append_receipt(&mut self, receipt: &HookReceipt) -> Result<Sequence, String>;
}

/// One session's receipt journal: a locked writer over the session
/// root's `hook-receipts/` directory.
#[derive(Debug)]
pub struct ReceiptJournal {
    writer: LockedSegmentWriter,
    session: SessionId,
    branch: BranchId,
    parent: Option<Sequence>,
    count: usize,
    max_receipts: usize,
}

impl ReceiptJournal {
    /// Opens (or creates) the receipt journal directory for writing.
    /// The session cap is [`MAX_SESSION_RECEIPTS`].
    pub fn open(dir: &Path, session: SessionId, branch: BranchId) -> Result<Self, String> {
        Self::open_with_cap(dir, session, branch, MAX_SESSION_RECEIPTS)
    }

    /// Opens the receipt journal with an explicit session cap. The
    /// contract pins [`MAX_SESSION_RECEIPTS`]; the override exists so
    /// cap behaviour is testable without writing 4096 records.
    pub fn open_with_cap(
        dir: &Path,
        session: SessionId,
        branch: BranchId,
        max_receipts: usize,
    ) -> Result<Self, String> {
        if max_receipts == 0 {
            return Err("receipt journal: zero receipt cap".to_string());
        }
        std::fs::create_dir_all(dir)
            .map_err(|error| format!("receipt journal: create {}: {error}", dir.display()))?;
        let (mut writer, _) = LockedSegmentWriter::create_or_recover_with_quota(
            dir,
            session.clone(),
            WriteMode::Strict,
            SegmentConfig {
                max_segment_bytes: 1 << 20,
            },
            corelib::quota::QuotaConfig {
                budget_bytes: RECEIPT_JOURNAL_BUDGET_BYTES,
            },
        )
        .map_err(|error| format!("receipt journal: {error}"))?;
        let mut count = 0usize;
        writer
            .replay(|item| {
                if let corelib::journal::ReplayItem::Record(record) = item {
                    let event = record.event();
                    if event.kind == EventKind::Custom
                        && event
                            .plugin
                            .as_ref()
                            .is_some_and(|id| id.as_str() == RECEIPT_PLUGIN)
                        && event
                            .payload
                            .starts_with(RECEIPT_SCHEMA.as_bytes())
                    {
                        count = count.saturating_add(1);
                    }
                }
                true
            })
            .map_err(|error| format!("receipt journal: {error}"))?;
        let parent = writer.high_water();
        Ok(Self {
            writer,
            session,
            branch,
            parent,
            count,
            max_receipts,
        })
    }

    /// Number of receipts the journal currently holds.
    pub fn count(&self) -> usize {
        self.count
    }

    /// Appends and commits one receipt, returning its sequence.
    pub fn append(&mut self, receipt: &HookReceipt) -> Result<Sequence, String> {
        if self.count >= self.max_receipts {
            return Err(format!(
                "receipt journal: session receipt cap {} reached",
                self.max_receipts
            ));
        }
        validate_receipt(receipt)?;
        let payload = wire::receipt_payload(receipt);
        if payload.len() > MAX_RECEIPT_BYTES {
            return Err(format!(
                "receipt journal: payload {} exceeds bound {MAX_RECEIPT_BYTES}",
                payload.len()
            ));
        }
        let sequence = match self.writer.high_water().or(self.parent) {
            Some(previous) => previous
                .next()
                .map_err(|_| "receipt journal: sequence exhausted".to_string())?,
            None => Sequence::FIRST,
        };
        let mut tagged = RECEIPT_SCHEMA.as_bytes().to_vec();
        tagged.push(b'\n');
        tagged.extend_from_slice(&payload);
        let event = EventEnvelope {
            session: self.session.clone(),
            branch: self.branch.clone(),
            sequence,
            parent: self.parent,
            kind: EventKind::Custom,
            call: None,
            plugin: Some(PluginId::new(RECEIPT_PLUGIN).expect("static receipt plugin id")),
            schema: SchemaVersion::V0,
            payload: tagged,
        };
        self.writer
            .append(encode_envelope(&event).as_bytes())
            .map_err(|error| format!("receipt journal: {error}"))?;
        self.writer
            .commit()
            .map_err(|error| format!("receipt journal: {error}"))?;
        self.parent = Some(sequence);
        self.count = self.count.saturating_add(1);
        Ok(sequence)
    }
}

impl ReceiptSink for ReceiptJournal {
    fn append_receipt(&mut self, receipt: &HookReceipt) -> Result<Sequence, String> {
        self.append(receipt)
    }
}

/// Lock-free replay of a session receipt journal. Malformed receipts are
/// an error, never read as empty; records of another session or schema
/// are not receipts.
pub fn read_receipts(dir: &Path, session: &SessionId) -> Result<Vec<ReceiptRecord>, String> {
    let mut records = Vec::new();
    let mut malformed: Option<String> = None;
    replay_session_dir(dir, session, |item| {
        if let corelib::journal::ReplayItem::Record(record) = item {
            let event = record.event();
            if event.kind == EventKind::Custom
                && event
                    .plugin
                    .as_ref()
                    .is_some_and(|id| id.as_str() == RECEIPT_PLUGIN)
            {
                let Some(body) = event.payload.strip_prefix(RECEIPT_SCHEMA.as_bytes()) else {
                    malformed = Some("receipt journal: unknown hooks schema".to_string());
                    return false;
                };
                let Some(body) = body.strip_prefix(b"\n") else {
                    malformed = Some("receipt journal: missing receipt body".to_string());
                    return false;
                };
                if body.len() > MAX_RECEIPT_BYTES {
                    malformed = Some("receipt journal: receipt exceeds its bound".to_string());
                    return false;
                }
                match wire::parse_receipt_payload(body) {
                    Ok(receipt) => records.push(ReceiptRecord {
                        sequence: event.sequence,
                        receipt,
                    }),
                    Err(reason) => {
                        malformed = Some(format!("receipt journal: {reason}"));
                        return false;
                    }
                }
            }
        }
        true
    })
    .map_err(|error| format!("receipt journal: {error}"))?;
    if let Some(reason) = malformed {
        return Err(reason);
    }
    Ok(records)
}
