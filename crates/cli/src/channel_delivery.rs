//! Durable channel delivery records (`docs/design/channels-host-v0.md`):
//! one `eve/channel-delivery-v0` custom envelope per admitted platform
//! delivery, journaled before the turn becomes visible so a redelivered
//! receipt is applied at most once across a host restart.
//!
//! The journal is a dedicated locked segment journal under the session
//! root's `channel-deliveries/` directory (the same writer discipline as
//! the `hook-receipts/` side journal), with its 8 MiB budget measured
//! against the journal directory itself so it never spends the session's
//! main-journal budget.

use std::collections::BTreeSet;
use std::path::Path;

use corelib::journal::ReplayItem;
use corelib::quota::QuotaConfig;
use corelib::segments::{replay_session_dir, LockedSegmentWriter, SegmentConfig};
use corelib::writer::WriteMode;
use corelib::{
    encode_envelope, BranchId, EventEnvelope, EventKind, PluginId, SchemaVersion, Sequence,
    SessionId,
};
use looplib::channel::DeliveryState;
use provider::JVal;

/// Custom-envelope schema for one channel delivery record.
pub(crate) const DELIVERY_SCHEMA: &str = "eve/channel-delivery-v0";
/// Plugin provenance stamped on delivery envelopes.
pub(crate) const DELIVERY_PLUGIN: &str = "channels";
/// Side-journal directory under a session root.
pub(crate) const DELIVERY_DIR: &str = "channel-deliveries";
/// Payload version of the delivery record.
pub(crate) const DELIVERY_VERSION: u64 = 1;
/// Largest delivery record JSON payload the host writes or reads.
pub(crate) const MAX_DELIVERY_BYTES: usize = 1024;
/// Largest number of delivery records one session journal may hold.
pub(crate) const MAX_SESSION_DELIVERIES: usize = 4096;
/// Journal budget for the delivery segment writer.
const DELIVERY_JOURNAL_BUDGET_BYTES: u64 = 8 * 1024 * 1024;
/// Segment size for the delivery journal.
const DELIVERY_SEGMENT_BYTES: usize = 1 << 20;
/// Branch id carried by delivery envelopes.
const DELIVERY_BRANCH_ID: &str = "channel";

/// One durable delivery record: the session, the receipt, and the
/// delivery state the host returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DeliveryRecord {
    pub(crate) session: String,
    pub(crate) receipt: String,
    pub(crate) state: DeliveryState,
}

fn valid_receipt(receipt: &str) -> bool {
    !receipt.is_empty()
        && receipt.len() <= 128
        && !receipt.chars().any(char::is_whitespace)
        && !receipt.contains('\0')
}

fn valid_session(session: &str) -> bool {
    !session.is_empty()
        && session.len() <= corelib::MAX_ID_LEN
        && session
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn state_from_str(raw: &str) -> Option<DeliveryState> {
    match raw {
        "started" => Some(DeliveryState::Started),
        "steered" => Some(DeliveryState::Steered),
        "queued" => Some(DeliveryState::Queued),
        _ => None,
    }
}

/// Encodes one record as the flat JSON body carried after the schema
/// line.
pub(crate) fn encode_record(record: &DeliveryRecord) -> Vec<u8> {
    format!(
        "{{\"v\":{},\"session\":{},\"receipt\":{},\"state\":{}}}",
        DELIVERY_VERSION,
        provider::esc(&record.session),
        provider::esc(&record.receipt),
        provider::esc(record.state.as_str()),
    )
    .into_bytes()
}

/// Parses one flat JSON record body (exact keys, version 1, closed
/// state vocabulary, every field within its contract bound).
pub(crate) fn decode_record(body: &[u8]) -> Result<DeliveryRecord, String> {
    let doc = provider::parse_json(body)
        .map_err(|error| format!("malformed delivery record: {error}"))?;
    let JVal::Obj(pairs) = &doc else {
        return Err("malformed delivery record: not an object".to_string());
    };
    let expected = ["v", "session", "receipt", "state"];
    let keys: BTreeSet<&str> = pairs.iter().map(|(key, _)| key.as_str()).collect();
    if pairs.len() != expected.len() || keys.iter().any(|key| !expected.contains(key)) {
        return Err("malformed delivery record: keys".to_string());
    }
    let version = doc
        .get("v")
        .and_then(JVal::as_u64)
        .ok_or_else(|| "malformed delivery record: version".to_string())?;
    if version != DELIVERY_VERSION {
        return Err("malformed delivery record: version".to_string());
    }
    let session = doc
        .get("session")
        .and_then(JVal::as_str)
        .filter(|value| valid_session(value))
        .ok_or_else(|| "malformed delivery record: session".to_string())?;
    let receipt = doc
        .get("receipt")
        .and_then(JVal::as_str)
        .filter(|value| valid_receipt(value))
        .ok_or_else(|| "malformed delivery record: receipt".to_string())?;
    let state = doc
        .get("state")
        .and_then(JVal::as_str)
        .and_then(state_from_str)
        .ok_or_else(|| "malformed delivery record: state".to_string())?;
    Ok(DeliveryRecord {
        session: session.to_string(),
        receipt: receipt.to_string(),
        state,
    })
}

/// Lock-free replay of a session delivery journal. A missing journal
/// directory reads as empty; a malformed record or an unreadable journal
/// is an error, never read as an empty journal.
pub(crate) fn read_records(dir: &Path, session: &SessionId) -> Result<Vec<DeliveryRecord>, String> {
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut records = Vec::new();
    let mut malformed: Option<String> = None;
    replay_session_dir(dir, session, |item| {
        let ReplayItem::Record(record) = item else {
            return true;
        };
        let event = record.event();
        if event.kind != EventKind::Custom
            || !event
                .plugin
                .as_ref()
                .is_some_and(|id| id.as_str() == DELIVERY_PLUGIN)
        {
            return true;
        }
        let Some(body) = event.payload.strip_prefix(DELIVERY_SCHEMA.as_bytes()) else {
            malformed = Some("channel delivery journal: unknown schema".to_string());
            return false;
        };
        let Some(body) = body.strip_prefix(b"\n") else {
            malformed = Some("channel delivery journal: missing record body".to_string());
            return false;
        };
        if body.len() > MAX_DELIVERY_BYTES {
            malformed = Some("channel delivery journal: record exceeds its bound".to_string());
            return false;
        }
        match decode_record(body) {
            Ok(parsed) if parsed.session == session.as_str() => records.push(parsed),
            Ok(_) => {
                malformed = Some("channel delivery journal: foreign session record".to_string());
                return false;
            }
            Err(reason) => {
                malformed = Some(reason);
                return false;
            }
        }
        true
    })
    .map_err(|error| format!("channel delivery journal: {error}"))?;
    if let Some(reason) = malformed {
        return Err(reason);
    }
    Ok(records)
}

/// Appends and commits one delivery record to the session's locked
/// journal. The cap is [`MAX_SESSION_DELIVERIES`].
pub(crate) fn append_record(
    dir: &Path,
    session: &SessionId,
    record: &DeliveryRecord,
) -> Result<(), String> {
    append_record_with_cap(dir, session, record, MAX_SESSION_DELIVERIES)
}

/// Appends one record with an explicit session record cap. The contract
/// pins [`MAX_SESSION_DELIVERIES`]; the override exists so cap behaviour
/// is testable without writing 4096 records.
pub(crate) fn append_record_with_cap(
    dir: &Path,
    session: &SessionId,
    record: &DeliveryRecord,
    max_records: usize,
) -> Result<(), String> {
    if max_records == 0 {
        return Err("channel delivery journal: zero record cap".to_string());
    }
    if record.session != session.as_str() {
        return Err("channel delivery journal: foreign session record".to_string());
    }
    if !valid_receipt(&record.receipt) {
        return Err("channel delivery journal: receipt is outside its bound".to_string());
    }
    let payload = encode_record(record);
    if payload.len() > MAX_DELIVERY_BYTES {
        return Err(format!(
            "channel delivery journal: payload {} exceeds bound {MAX_DELIVERY_BYTES}",
            payload.len()
        ));
    }
    std::fs::create_dir_all(dir).map_err(|error| {
        format!(
            "channel delivery journal: create {}: {error}",
            dir.display()
        )
    })?;
    let (mut writer, _) = LockedSegmentWriter::create_or_recover_with_quota_rooted(
        dir,
        session.clone(),
        WriteMode::Strict,
        SegmentConfig {
            max_segment_bytes: DELIVERY_SEGMENT_BYTES,
        },
        QuotaConfig {
            budget_bytes: DELIVERY_JOURNAL_BUDGET_BYTES,
        },
        dir,
    )
    .map_err(|error| format!("channel delivery journal: {error}"))?;
    let mut count = 0usize;
    writer
        .replay(|item| {
            if let ReplayItem::Record(record) = item {
                let event = record.event();
                if event.kind == EventKind::Custom
                    && event
                        .plugin
                        .as_ref()
                        .is_some_and(|id| id.as_str() == DELIVERY_PLUGIN)
                    && event.payload.starts_with(DELIVERY_SCHEMA.as_bytes())
                {
                    count = count.saturating_add(1);
                }
            }
            true
        })
        .map_err(|error| format!("channel delivery journal: {error}"))?;
    if count >= max_records {
        return Err(format!(
            "channel delivery journal: session delivery cap {max_records} reached"
        ));
    }
    let parent = writer.high_water();
    let sequence = match parent {
        Some(previous) => previous
            .next()
            .map_err(|_| "channel delivery journal: sequence exhausted".to_string())?,
        None => Sequence::FIRST,
    };
    let mut tagged = DELIVERY_SCHEMA.as_bytes().to_vec();
    tagged.push(b'\n');
    tagged.extend_from_slice(&payload);
    let event = EventEnvelope {
        session: session.clone(),
        branch: BranchId::new(DELIVERY_BRANCH_ID).expect("static delivery branch id"),
        sequence,
        parent,
        kind: EventKind::Custom,
        call: None,
        plugin: Some(PluginId::new(DELIVERY_PLUGIN).expect("static delivery plugin id")),
        schema: SchemaVersion::V0,
        payload: tagged,
    };
    writer
        .append(encode_envelope(&event).as_bytes())
        .map_err(|error| format!("channel delivery journal: {error}"))?;
    writer
        .commit()
        .map_err(|error| format!("channel delivery journal: {error}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let id = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "wisp-channel-delivery-{tag}-{}-{id}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("scratch dir");
            Self(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn session() -> SessionId {
        SessionId::new("slack-channel-C1").expect("session id")
    }

    fn record(receipt: &str, state: DeliveryState) -> DeliveryRecord {
        DeliveryRecord {
            session: session().to_string(),
            receipt: receipt.to_string(),
            state,
        }
    }

    #[test]
    fn records_round_trip_every_delivery_state() {
        for state in [
            DeliveryState::Started,
            DeliveryState::Steered,
            DeliveryState::Queued,
        ] {
            let record = record("slack:Ev1", state);
            let encoded = encode_record(&record);
            assert!(encoded.len() <= MAX_DELIVERY_BYTES);
            assert_eq!(decode_record(&encoded).expect("decodes"), record);
        }
    }

    #[test]
    fn malformed_records_are_refused() {
        for body in [
            r#"not json"#,
            r#"{"v":1,"session":"slack-channel-C1","receipt":"slack:Ev1"}"#,
            r#"{"v":2,"session":"slack-channel-C1","receipt":"slack:Ev1","state":"started"}"#,
            r#"{"v":1,"session":"slack-channel-C1","receipt":"slack:Ev1","state":"bogus"}"#,
            r#"{"v":1,"session":"../escape","receipt":"slack:Ev1","state":"started"}"#,
            r#"{"v":1,"session":"slack-channel-C1","receipt":"slack:Ev 1","state":"started"}"#,
            r#"{"v":1,"session":"slack-channel-C1","receipt":"slack:Ev1","state":"started","x":1}"#,
        ] {
            assert!(decode_record(body.as_bytes()).is_err(), "{body:?}");
        }
    }

    #[test]
    fn append_caps_records_and_refuses_oversized_fields() {
        let scratch = Scratch::new("bounds");
        let dir = scratch.0.join("channel-deliveries");
        let session = session();
        let first = record("slack:Ev1", DeliveryState::Started);
        append_record_with_cap(&dir, &session, &first, 1).expect("first record");
        let second = record("slack:Ev2", DeliveryState::Started);
        let error = append_record_with_cap(&dir, &session, &second, 1)
            .expect_err("cap refuses a second record");
        assert!(error.contains("cap"), "{error}");
        let records = read_records(&dir, &session).expect("journal reads");
        assert_eq!(records, vec![first]);

        let long_receipt = record(&"r".repeat(129), DeliveryState::Started);
        assert!(append_record(&dir, &session, &long_receipt).is_err());
        let foreign = DeliveryRecord {
            session: "other-session".to_string(),
            receipt: "slack:Ev3".to_string(),
            state: DeliveryState::Started,
        };
        assert!(append_record(&dir, &session, &foreign).is_err());
        let records = read_records(&dir, &session).expect("journal reads");
        assert_eq!(records.len(), 1, "refused appends wrote nothing");
    }

    #[test]
    fn a_missing_journal_reads_as_empty() {
        let scratch = Scratch::new("missing");
        let dir = scratch.0.join("no-such-journal");
        assert!(read_records(&dir, &session())
            .expect("missing reads empty")
            .is_empty());
    }
}
