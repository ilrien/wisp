//! Memory receipt journal (`eve/memory-receipt-v0`,
//! `docs/design/memory-v0.md`).
//!
//! Captured facts and provider tool effects ride custom envelopes in the
//! existing locked segment writer. Each receipt carries the session
//! sequence observed when it was created so a recall can cite its source.

use corelib::segments::{LockedSegmentWriter, SegmentConfig};
use corelib::writer::{WriteMode, WriterError};
use corelib::{
    encode_envelope, BranchId, EventEnvelope, EventKind, PluginId, SchemaVersion, Sequence,
    SessionId,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Custom-envelope schema for every memory receipt.
pub const RECEIPT_SCHEMA: &str = "eve/memory-receipt-v0";
/// Provenance stamped on memory envelopes.
pub const PLUGIN_ID: &str = "memory";
/// Receipt journal directory relative to a session root.
pub const RECEIPTS_DIR: &str = "memory/receipts";

const MAX_RECORD_BYTES: usize = 64 * 1024;

/// One durable memory receipt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryReceipt {
    Capture {
        slot: String,
        namespace: String,
        scope_key: String,
        operation_id: String,
        source_sequence: Option<u64>,
        turn: u64,
        messages: u64,
        bytes: u64,
    },
    Tool {
        slot: String,
        namespace: String,
        scope_key: String,
        operation_id: String,
        tool: String,
        source_sequence: Option<u64>,
        turn: u64,
        args_digest: String,
        bytes: u64,
    },
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() / 2);
    let bytes: Vec<u8> = text
        .as_bytes()
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
        .collect::<Option<_>>()?;
    out.extend(bytes);
    Some(out)
}

fn text_field(map: &BTreeMap<&str, &str>, key: &str) -> Option<String> {
    String::from_utf8(unhex(map.get(key).copied()?)?).ok()
}

fn number(map: &BTreeMap<&str, &str>, key: &str) -> Option<u64> {
    map.get(key)?.parse().ok()
}

fn sequence_field(map: &BTreeMap<&str, &str>, key: &str) -> Option<Option<u64>> {
    match *map.get(key)? {
        "none" => Some(None),
        raw => Some(Some(raw.parse().ok()?)),
    }
}

fn sequence_text(sequence: Option<u64>) -> String {
    sequence.map_or_else(|| "none".to_string(), |value| value.to_string())
}

fn fields(record: &MemoryReceipt) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    match record {
        MemoryReceipt::Capture {
            slot,
            namespace,
            scope_key,
            operation_id,
            source_sequence,
            turn,
            messages,
            bytes,
        } => {
            out.push(("kind", "capture".to_string()));
            out.push(("slot", hex(slot.as_bytes())));
            out.push(("namespace", hex(namespace.as_bytes())));
            out.push(("scope", hex(scope_key.as_bytes())));
            out.push(("op", hex(operation_id.as_bytes())));
            out.push(("seq", sequence_text(*source_sequence)));
            out.push(("turn", turn.to_string()));
            out.push(("messages", messages.to_string()));
            out.push(("bytes", bytes.to_string()));
        }
        MemoryReceipt::Tool {
            slot,
            namespace,
            scope_key,
            operation_id,
            tool,
            source_sequence,
            turn,
            args_digest,
            bytes,
        } => {
            out.push(("kind", "tool".to_string()));
            out.push(("slot", hex(slot.as_bytes())));
            out.push(("namespace", hex(namespace.as_bytes())));
            out.push(("scope", hex(scope_key.as_bytes())));
            out.push(("op", hex(operation_id.as_bytes())));
            out.push(("tool", hex(tool.as_bytes())));
            out.push(("seq", sequence_text(*source_sequence)));
            out.push(("turn", turn.to_string()));
            out.push(("args_digest", args_digest.clone()));
            out.push(("bytes", bytes.to_string()));
        }
    }
    out
}

fn encode_record(record: &MemoryReceipt) -> Option<Vec<u8>> {
    let mut text = String::from("v=1");
    for (key, value) in fields(record) {
        text.push(' ');
        text.push_str(key);
        text.push('=');
        text.push_str(&value);
    }
    let bytes = text.into_bytes();
    if bytes.len() > MAX_RECORD_BYTES {
        return None;
    }
    Some(bytes)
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

fn decode_record(body: &[u8]) -> Option<MemoryReceipt> {
    let map = parse_map(body)?;
    if map.get("v")? != &"1" {
        return None;
    }
    let slot = || text_field(&map, "slot");
    let namespace = || text_field(&map, "namespace");
    let scope_key = || text_field(&map, "scope");
    let operation_id = || text_field(&map, "op");
    match *map.get("kind")? {
        "capture" => Some(MemoryReceipt::Capture {
            slot: slot()?,
            namespace: namespace()?,
            scope_key: scope_key()?,
            operation_id: operation_id()?,
            source_sequence: sequence_field(&map, "seq")?,
            turn: number(&map, "turn")?,
            messages: number(&map, "messages")?,
            bytes: number(&map, "bytes")?,
        }),
        "tool" => {
            let digest = map.get("args_digest")?;
            if digest.is_empty()
                || digest.len() > 64
                || !digest.bytes().all(|byte| byte.is_ascii_hexdigit())
            {
                return None;
            }
            Some(MemoryReceipt::Tool {
                slot: slot()?,
                namespace: namespace()?,
                scope_key: scope_key()?,
                operation_id: operation_id()?,
                tool: text_field(&map, "tool")?,
                source_sequence: sequence_field(&map, "seq")?,
                turn: number(&map, "turn")?,
                args_digest: (*digest).to_string(),
                bytes: number(&map, "bytes")?,
            })
        }
        _ => None,
    }
}

/// The receipts directory for a session root.
pub fn receipts_dir(root: &Path) -> PathBuf {
    root.join("memory").join("receipts")
}

/// Everything that can go wrong writing or reading a receipt journal.
#[derive(Debug)]
pub enum ReceiptError {
    Invalid(&'static str),
    Journal(WriterError),
    Corrupt(&'static str),
}

impl std::fmt::Display for ReceiptError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(message) => write!(formatter, "invalid memory receipt: {message}"),
            Self::Journal(error) => write!(formatter, "memory receipt journal refused: {error}"),
            Self::Corrupt(message) => {
                write!(formatter, "memory receipt journal corrupt: {message}")
            }
        }
    }
}

impl std::error::Error for ReceiptError {}

/// The receipt journal of one session, held for its lifetime.
#[derive(Debug)]
pub struct MemoryJournal {
    writer: LockedSegmentWriter,
    session: SessionId,
    branch: BranchId,
    parent: Option<Sequence>,
}

impl MemoryJournal {
    /// Opens or recovers the journal under `dir`, holding its lock.
    pub fn open(dir: &Path, session: SessionId, branch: BranchId) -> Result<Self, ReceiptError> {
        std::fs::create_dir_all(dir).map_err(|error| {
            ReceiptError::Journal(WriterError::Io(std::io::Error::other(error.to_string())))
        })?;
        let (writer, _) = LockedSegmentWriter::create_or_recover(
            dir,
            session.clone(),
            WriteMode::Strict,
            SegmentConfig {
                max_segment_bytes: 1 << 20,
            },
        )
        .map_err(ReceiptError::Journal)?;
        let parent = writer.high_water();
        Ok(Self {
            writer,
            session,
            branch,
            parent,
        })
    }

    /// Replays every recognized receipt in durable order.
    pub fn records(&mut self) -> Result<Vec<MemoryReceipt>, ReceiptError> {
        self.replay()
    }

    /// Appends and commits one receipt.
    pub fn append(&mut self, record: &MemoryReceipt) -> Result<Sequence, ReceiptError> {
        let payload = encode_record(record).ok_or(ReceiptError::Invalid("receipt exceeds cap"))?;
        let sequence = match self.writer.high_water().or(self.parent) {
            Some(previous) => previous
                .next()
                .map_err(|_| ReceiptError::Invalid("journal sequence exhausted"))?,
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
            plugin: Some(PluginId::new(PLUGIN_ID).expect("static plugin id")),
            schema: SchemaVersion::V0,
            payload: tagged,
        };
        self.writer
            .append(encode_envelope(&event).as_bytes())
            .map_err(ReceiptError::Journal)?;
        self.writer.commit().map_err(ReceiptError::Journal)?;
        self.parent = Some(sequence);
        Ok(sequence)
    }

    fn replay(&mut self) -> Result<Vec<MemoryReceipt>, ReceiptError> {
        let mut records = Vec::new();
        let mut malformed = None;
        self.writer
            .replay(|item| {
                if let corelib::journal::ReplayItem::Record(record) = item {
                    let event = record.event();
                    match decode_event(&event) {
                        Ok(Some(receipt)) => records.push(receipt),
                        Ok(None) => {}
                        Err(error) => {
                            malformed = Some(error);
                            return false;
                        }
                    }
                }
                true
            })
            .map_err(ReceiptError::Journal)?;
        malformed.map_or(Ok(records), Err)
    }
}

fn decode_event(event: &corelib::EventEnvelope) -> Result<Option<MemoryReceipt>, ReceiptError> {
    if event.kind != EventKind::Custom
        || !event
            .plugin
            .as_ref()
            .is_some_and(|id| id.as_str() == PLUGIN_ID)
    {
        return Ok(None);
    }
    let Some(body) = event.payload.strip_prefix(RECEIPT_SCHEMA.as_bytes()) else {
        return Err(ReceiptError::Corrupt("unknown receipt schema"));
    };
    let Some(body) = body.strip_prefix(b"\n") else {
        return Err(ReceiptError::Corrupt("missing receipt body"));
    };
    decode_record(body)
        .map(Some)
        .ok_or(ReceiptError::Corrupt("invalid receipt body"))
}

/// Lock-free replay of a receipt journal for a reader.
pub fn read_receipts(dir: &Path, session: &SessionId) -> Result<Vec<MemoryReceipt>, ReceiptError> {
    let mut records = Vec::new();
    let mut malformed: Option<ReceiptError> = None;
    corelib::segments::replay_session_dir(dir, session, |item| {
        if let corelib::journal::ReplayItem::Record(record) = item {
            let event = record.event();
            match decode_event(&event) {
                Ok(Some(receipt)) => records.push(receipt),
                Ok(None) => {}
                Err(error) => {
                    malformed = Some(error);
                    return false;
                }
            }
        }
        true
    })
    .map_err(ReceiptError::Journal)?;
    if let Some(error) = malformed {
        return Err(error);
    }
    Ok(records)
}
