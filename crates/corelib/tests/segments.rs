//! Segment rollover keeps every acknowledged byte and replays incrementally.
use corelib::envelope::MAX_ENVELOPE_BYTES;
use corelib::journal::{Journal, JournalError, ReplayItem};
use corelib::segments::{segment_set_shape, LockedSegmentWriter, SegmentConfig, MIN_SEGMENT_BYTES};
use corelib::writer::{Ack, RelaxedLimits, WriteMode, WriterError};
use corelib::{
    encode_envelope, BranchId, EventEnvelope, EventKind, SchemaVersion, Sequence, SessionId,
};

fn session() -> SessionId {
    SessionId::new("s-segments").unwrap()
}

fn raw(seq: u64) -> Vec<u8> {
    let event = EventEnvelope {
        session: session(),
        branch: BranchId::new("b").unwrap(),
        sequence: Sequence::new(seq).unwrap(),
        parent: None,
        kind: EventKind::Message,
        call: None,
        plugin: None,
        schema: SchemaVersion::V0,
        payload: vec![7; 40],
    };
    encode_envelope(&event).into_bytes()
}

fn dir(name: &str) -> std::path::PathBuf {
    let root = std::env::temp_dir().join(format!(
        "eve10-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn config() -> SegmentConfig {
    SegmentConfig {
        max_segment_bytes: 300,
    }
}

fn stream_set(dir: &std::path::Path) -> (Vec<u64>, Vec<Vec<u8>>) {
    let (mut writer, _) =
        LockedSegmentWriter::create_or_recover(dir, session(), WriteMode::Strict, config())
            .unwrap();
    let mut seqs = Vec::new();
    let mut bytes = Vec::new();
    writer
        .replay(|item| {
            if let ReplayItem::Record(record) = item {
                seqs.push(record.event().sequence.get());
                bytes.push(record.raw_bytes().to_vec());
            }
            true
        })
        .unwrap();
    (seqs, bytes)
}

fn raw_big(seq: u64) -> Vec<u8> {
    let event = EventEnvelope {
        session: session(),
        branch: BranchId::new("b").unwrap(),
        sequence: Sequence::new(seq).unwrap(),
        parent: None,
        kind: EventKind::Message,
        call: None,
        plugin: None,
        schema: SchemaVersion::V0,
        payload: vec![7; 2000],
    };
    encode_envelope(&event).into_bytes()
}

#[test]
fn oversized_first_frame_is_admitted_without_sealing_an_empty_head() {
    let root = dir("oversize");
    let set_dir = root.join("set.segments");
    let (mut writer, _) =
        LockedSegmentWriter::create_or_recover(&set_dir, session(), WriteMode::Strict, config())
            .unwrap();
    // A single frame over budget is admitted whole into the empty head;
    // no empty sealed segment is left behind to brick reopen.
    let big = raw_big(1);
    assert!(big.len() as u64 + 4 > config().max_segment_bytes);
    writer.append(&big).unwrap();
    assert_eq!(writer.summaries().len(), 1);
    writer.append(&raw(2)).unwrap();
    assert!(writer.summaries().len() > 1);
    drop(writer);

    let (seqs, bytes) = stream_set(&set_dir);
    assert_eq!(seqs, vec![1, 2]);
    assert_eq!(bytes[0], big);
    assert_eq!(bytes[1], raw(2));
}

/// A crash between `create_new` and the first frame leaves a header-only
/// trailing segment. The contract says that segment is *not* deleted:
/// open accepts it as the active head and the next append continues
/// there, so no index is created and no sequence is skipped.
///
/// That is a rule about recovery shape, not about bytes — nothing was
/// acknowledged in the lost segment, so the lossless fixtures all pass
/// whether or not the segment is tidied away. What would break is the
/// documented behaviour itself: an "empty trailing segments are just
/// wasted space" cleanup would make the next append create a *new*
/// segment and re-derive its base, and every existing fixture would
/// still pass. The artifact is built from the same primitive the writer
/// uses (`create_new` plus a strict-mode header), so it is the real
/// on-disk shape of that crash, not a hand-rolled imitation.
#[test]
fn an_empty_trailing_segment_is_kept_and_the_next_append_continues_in_it() {
    let root = dir("empty-trailing");
    let set_dir = root.join("set.segments");
    {
        let (mut writer, _) = LockedSegmentWriter::create_or_recover(
            &set_dir,
            session(),
            WriteMode::Strict,
            config(),
        )
        .unwrap();
        for seq in 1..=6 {
            writer.append(&raw(seq)).unwrap();
        }
        assert_eq!(writer.high_water().map(|s| s.get()), Some(6));
    }
    // The crash artifact: a header-only segment at the next index,
    // carrying the same v2 writer metadata a strict segment 1 carries.
    let sealed_before = std::fs::read_dir(&set_dir).unwrap().count();
    let last_index = std::fs::read_dir(&set_dir)
        .unwrap()
        .map(|entry| {
            entry
                .expect("the set lists")
                .file_name()
                .to_string_lossy()
                .rsplit('-')
                .next()
                .and_then(|raw| {
                    raw.strip_suffix(".wispj")
                        .and_then(|n| n.parse::<u64>().ok())
                })
                .expect("a seg-NNNNNN.wispj name")
        })
        .max()
        .expect("the set has at least one segment");
    let empty_segment = set_dir.join(format!("seg-{:06}.wispj", last_index + 1));
    {
        use std::fs::OpenOptions;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&empty_segment)
            .expect("create_new, exactly as rollover does before the first frame");
        let journal =
            corelib::journal::Journal::create_with_extension(file, session(), &[0_u8; 17])
                .expect("the header lands");
        drop(journal);
    }

    // Open accepts it, indexes it as an empty head, and does not delete it.
    let (mut writer, _) =
        LockedSegmentWriter::create_or_recover(&set_dir, session(), WriteMode::Strict, config())
            .unwrap();
    let summaries = writer.summaries();
    let head = summaries.last().expect("the trailing segment is indexed");
    assert_eq!(
        head.count, 0,
        "an empty trailing segment contributes no records"
    );
    assert_eq!(
        head.base_sequence, None,
        "and no base: it is the head, not a continuation"
    );
    assert!(
        empty_segment.is_file(),
        "the empty trailing segment is kept, not tidied away"
    );
    assert_eq!(
        std::fs::read_dir(&set_dir).unwrap().count(),
        sealed_before + 1,
        "open added and removed nothing"
    );

    // The next append continues there: same index, dense sequence.
    writer.append(&raw(7)).unwrap();
    assert_eq!(writer.high_water().map(|s| s.get()), Some(7));
    let after = writer.summaries();
    assert_eq!(
        after.last().expect("still the head").count,
        1,
        "the record landed in the empty trailing segment, not a new one"
    );
    let mut seen = Vec::new();
    writer
        .replay(|item| {
            if let ReplayItem::Record(record) = item {
                seen.push(record.event().sequence.get());
            }
            true
        })
        .unwrap();
    assert_eq!(
        seen,
        vec![1, 2, 3, 4, 5, 6, 7],
        "history is dense across the recovered head"
    );
}

#[test]
fn rollover_is_lossless_and_byte_exact_across_segments() {
    let root = dir("rollover");
    let set_dir = root.join("set.segments");
    let (mut writer, notice) =
        LockedSegmentWriter::create_or_recover(&set_dir, session(), WriteMode::Strict, config())
            .unwrap();
    assert!(notice.is_none());
    let raws: Vec<Vec<u8>> = (1..=12).map(raw).collect();
    for raw in &raws {
        writer.append(raw).unwrap();
    }
    assert_eq!(writer.high_water().map(|s| s.get()), Some(12));
    let summaries = writer.summaries();
    assert!(summaries.len() > 1, "expected rollover: {summaries:?}");
    // Incremental index chains densely with no retained envelopes.
    let mut next = 1u64;
    let mut total = 0u64;
    for summary in summaries {
        if summary.count == 0 {
            continue;
        }
        assert_eq!(summary.base_sequence.map(|s| s.get()), Some(next));
        next += summary.count;
        total += summary.count;
    }
    assert_eq!(total, 12);
    drop(writer);

    // Cross-segment replay equals the single-journal byte stream.
    let (seqs, bytes) = stream_set(&set_dir);
    assert_eq!(seqs, (1..=12).collect::<Vec<_>>());
    assert_eq!(bytes, raws);

    let single_path = root.join("single.wispj");
    let mut single = Journal::create_file(&single_path, session()).unwrap();
    for raw in &raws {
        single.append(raw).unwrap();
    }
    let mut single_bytes = Vec::new();
    single
        .replay(|item| {
            if let ReplayItem::Record(record) = item {
                single_bytes.push(record.raw_bytes().to_vec());
            }
        })
        .unwrap();
    assert_eq!(bytes, single_bytes);
}

#[test]
fn relaxed_segment_high_water_excludes_flushed_only_frames() {
    let root = dir("relaxed-high-water");
    let set_dir = root.join("set.segments");
    let (mut writer, _) = LockedSegmentWriter::create_or_recover(
        &set_dir,
        session(),
        WriteMode::Relaxed(RelaxedLimits {
            max_bytes: 1 << 20,
            max_records: 16,
        }),
        config(),
    )
    .unwrap();
    let ack = writer.append(&raw(1)).unwrap();
    assert!(matches!(ack, Ack::FlushedNotDurable(_)));
    assert_eq!(writer.high_water(), None, "flush is not durability");
    assert!(matches!(
        writer.append(&raw(2)),
        Ok(Ack::FlushedNotDurable(_))
    ));
    assert_eq!(
        writer.commit().unwrap().map(|sequence| sequence.get()),
        Some(2)
    );
    assert_eq!(writer.high_water().map(|sequence| sequence.get()), Some(2));
}

#[test]
fn incompatible_versions_fail_visibly() {
    let root = dir("versions");
    let set_dir = root.join("set.segments");
    let (mut writer, _) =
        LockedSegmentWriter::create_or_recover(&set_dir, session(), WriteMode::Strict, config())
            .unwrap();
    writer.append(&raw(1)).unwrap();
    let before = writer.summaries().len();

    // A future-schema envelope is rejected before any segment is created.
    let mut future = raw(2);
    let needle = "\"schema\":\"0.1\"".as_bytes().to_vec();
    let pos = future
        .windows(needle.len())
        .position(|w| w == needle)
        .expect("canonical schema field");
    future.splice(
        pos..pos + needle.len(),
        b"\"schema\":\"9.9\"".iter().copied(),
    );
    let err = writer.append(&future).unwrap_err();
    assert!(
        matches!(
            err,
            corelib::writer::WriterError::Journal(JournalError::Envelope(_))
        ),
        "unexpected error: {err}"
    );
    assert_eq!(writer.summaries().len(), before);
    drop(writer);

    // A segment with an unknown format version fails open visibly.
    let seg1 = std::fs::read(set_dir.join("seg-000001.wispj")).unwrap();
    let mut bad = seg1.clone();
    bad[4..8].copy_from_slice(&99u32.to_be_bytes());
    std::fs::write(set_dir.join("seg-000002.wispj"), &bad).unwrap();
    let err =
        LockedSegmentWriter::create_or_recover(&set_dir, session(), WriteMode::Strict, config())
            .unwrap_err();
    assert!(
        matches!(
            err,
            corelib::writer::WriterError::Journal(JournalError::FormatVersion(99))
        ),
        "unexpected error: {err}"
    );
}

#[test]
fn incremental_replay_stops_between_segments_and_stays_usable() {
    let root = dir("incremental");
    let set_dir = root.join("set.segments");
    let (mut writer, _) =
        LockedSegmentWriter::create_or_recover(&set_dir, session(), WriteMode::Strict, config())
            .unwrap();
    for seq in 1..=8 {
        writer.append(&raw(seq)).unwrap();
    }
    assert!(writer.summaries().len() > 1);
    drop(writer);

    let (mut writer, _) =
        LockedSegmentWriter::create_or_recover(&set_dir, session(), WriteMode::Strict, config())
            .unwrap();
    // Early stop yields exactly the consumed prefix.
    let mut seen = Vec::new();
    writer
        .replay(|item| {
            if let ReplayItem::Record(record) = item {
                seen.push(record.event().sequence.get());
            }
            seen.len() < 2
        })
        .unwrap();
    assert_eq!(seen, vec![1, 2]);
    // The reader is not poisoned: a full replay still works afterwards.
    let mut full = Vec::new();
    writer
        .replay(|item| {
            if let ReplayItem::Record(record) = item {
                full.push(record.event().sequence.get());
            }
            true
        })
        .unwrap();
    assert_eq!(full, (1..=8).collect::<Vec<_>>());
}

#[test]
fn gap_refuses_open() {
    let root = dir("gap");
    let set_dir = root.join("set.segments");
    let (mut writer, _) =
        LockedSegmentWriter::create_or_recover(&set_dir, session(), WriteMode::Strict, config())
            .unwrap();
    for seq in 1..=4 {
        writer.append(&raw(seq)).unwrap();
    }
    assert!(writer.summaries().len() > 1);
    drop(writer);

    std::fs::rename(
        set_dir.join("seg-000002.wispj"),
        set_dir.join("seg-000003.wispj"),
    )
    .unwrap();
    let err =
        LockedSegmentWriter::create_or_recover(&set_dir, session(), WriteMode::Strict, config())
            .unwrap_err();
    assert!(
        matches!(
            err,
            corelib::writer::WriterError::Journal(JournalError::Corrupt(_))
        ),
        "unexpected error: {err}"
    );
}

#[test]
fn reopen_continues_dense_history_across_rollover() {
    let root = dir("reopen");
    let set_dir = root.join("set.segments");
    let (mut writer, _) =
        LockedSegmentWriter::create_or_recover(&set_dir, session(), WriteMode::Strict, config())
            .unwrap();
    for seq in 1..=3 {
        writer.append(&raw(seq)).unwrap();
    }
    drop(writer);

    let (mut writer, notice) =
        LockedSegmentWriter::create_or_recover(&set_dir, session(), WriteMode::Strict, config())
            .unwrap();
    assert!(notice.is_none());
    assert_eq!(writer.high_water().map(|s| s.get()), Some(3));
    for seq in 4..=9 {
        writer.append(&raw(seq)).unwrap();
    }
    drop(writer);

    let (seqs, _) = stream_set(&set_dir);
    assert_eq!(seqs, (1..=9).collect::<Vec<_>>());
}

#[test]
fn rejected_inputs_leave_no_empty_segments() {
    let root = dir("rejected");
    let set_dir = root.join("set.segments");
    let (mut writer, _) =
        LockedSegmentWriter::create_or_recover(&set_dir, session(), WriteMode::Strict, config())
            .unwrap();
    writer.append(&raw(1)).unwrap();
    let files_before = std::fs::read_dir(&set_dir).unwrap().count();

    // Wrong order, foreign session, and undecodable bytes all fail cleanly.
    assert!(writer.append(&raw(3)).is_err());
    let mut foreign = raw(2);
    let needle = "\"session\":\"s-segments\"".as_bytes().to_vec();
    let pos = foreign
        .windows(needle.len())
        .position(|w| w == needle)
        .expect("canonical session field");
    foreign.splice(
        pos..pos + needle.len(),
        b"\"session\":\"s-other\"".iter().copied(),
    );
    assert!(writer.append(&foreign).is_err());
    assert!(writer.append(b"not an envelope").is_err());

    let files_after = std::fs::read_dir(&set_dir).unwrap().count();
    assert_eq!(files_before, files_after);
    assert_eq!(writer.high_water().map(|s| s.get()), Some(1));
}

/// EVE-35 navigation listing: headers only, no lock, skips counted.
#[test]
fn sessions_in_dir_lists_present_session_and_counts_strays() {
    use corelib::segments::sessions_in_dir;

    let set_dir = dir("nav-list").join("set.segments");
    let config = SegmentConfig {
        max_segment_bytes: 1 << 20,
    };
    let (mut writer, _notice) =
        LockedSegmentWriter::create_or_recover(&set_dir, session(), WriteMode::Strict, config)
            .expect("creates");
    writer.append(&raw(1)).expect("one event journals");
    drop(writer);

    let (sessions, skipped) = sessions_in_dir(&set_dir);
    assert_eq!(sessions, vec![session()], "the journaled session lists");
    assert_eq!(skipped, 0, "clean set skips nothing");

    std::fs::write(set_dir.join("notes.txt"), b"stray").unwrap();
    let (sessions, skipped) = sessions_in_dir(&set_dir);
    assert_eq!(sessions, vec![session()]);
    assert_eq!(skipped, 1, "foreign files are skipped with a count");
}

/// A missing directory lists as empty with one skip, never an error:
/// there is simply nothing to resume.
#[test]
fn sessions_in_dir_missing_dir_is_empty_not_fatal() {
    use corelib::segments::sessions_in_dir;

    let missing = dir("nav-missing").join("no-such-dir");
    assert_eq!(sessions_in_dir(&missing), (vec![], 1));
}

/// A corrupt segment header is skipped, not fatal, and never parsed
/// as a session.
#[test]
fn sessions_in_dir_skips_corrupt_headers() {
    use corelib::segments::sessions_in_dir;

    let set_dir = dir("nav-corrupt").join("set.segments");
    std::fs::create_dir_all(&set_dir).unwrap();
    std::fs::write(set_dir.join("seg-000001.wispj"), b"not a journal").unwrap();
    let (sessions, skipped) = sessions_in_dir(&set_dir);
    assert!(sessions.is_empty(), "garbage is never a session");
    assert_eq!(skipped, 1);
}

/// A settle failure after a durable append reports Err but leaves
/// truthful cursors: the frame stays committed and a retry of the
/// same sequence is refused instead of duplicated.
#[test]
#[cfg(unix)]
fn settle_failure_keeps_cursors_truthful_and_refuses_retry() {
    use corelib::writer::WriterError;

    let root = dir("settle-cursor");
    let set_dir = root.join("set.segments");
    let roomy = SegmentConfig {
        max_segment_bytes: 1 << 20,
    };
    let (mut writer, _) =
        LockedSegmentWriter::create_or_recover(&set_dir, session(), WriteMode::Strict, roomy)
            .unwrap();
    writer.append(&raw(1)).unwrap();
    // A symlink under the quota root makes the settle rescan fail
    // deterministically after the frame is already durable.
    std::os::unix::fs::symlink(root.join("set.segments"), root.join("foreign")).unwrap();
    let error = writer.append(&raw(2)).expect_err("settle must fail");
    assert!(
        format!("{error:?}").contains("foreign file"),
        "unexpected error: {error:?}"
    );
    let mut seqs = Vec::new();
    writer
        .replay(|item| {
            if let ReplayItem::Record(record) = item {
                seqs.push(record.event().sequence.get());
            }
            true
        })
        .unwrap();
    assert_eq!(seqs, vec![1, 2], "the committed frame stays visible");
    let head = writer.summaries().last().expect("head summary");
    assert_eq!(head.count, 2, "the summary counts the committed frame");
    let retry = writer.append(&raw(2)).expect_err("duplicate refused");
    assert!(
        matches!(retry, WriterError::Journal(JournalError::SequenceOrder)),
        "retry fails closed, not duplicated: {retry:?}"
    );
    // With the fault gone the writer must advance: stale cursors
    // would demand seq 2 again and wedge the session.
    std::fs::remove_file(root.join("foreign")).unwrap();
    writer
        .append(&raw(3))
        .expect("writer advances after settle failure");
    let _ = std::fs::remove_dir_all(&root);
}

/// A settle failure after a durable *charged* append reports Err but
/// leaves truthful cursors, mirroring the plain `append` path: the
/// frame stays committed, the head summary counts it, the call is
/// marked unknown, and the next admission continues at the following
/// sequence instead of demanding the failed one again.
#[test]
#[cfg(unix)]
fn charged_settle_failure_keeps_cursors_truthful() {
    use corelib::segments::AdmissionConfig;
    use corelib::CallId;

    fn charged(seq: u64, kind: EventKind, call: &CallId, payload: Vec<u8>) -> Vec<u8> {
        let event = EventEnvelope {
            session: session(),
            branch: BranchId::new("b").unwrap(),
            sequence: Sequence::new(seq).unwrap(),
            parent: None,
            kind,
            call: Some(call.clone()),
            plugin: None,
            schema: SchemaVersion::V0,
            payload,
        };
        encode_envelope(&event).into_bytes()
    }

    let root = dir("settle-charged");
    let set_dir = root.join("set.segments");
    let roomy = SegmentConfig {
        max_segment_bytes: 1 << 20,
    };
    let (mut writer, _) =
        LockedSegmentWriter::create_or_recover(&set_dir, session(), WriteMode::Strict, roomy)
            .unwrap();
    let call = CallId::new("c-charged").unwrap();
    let token = writer
        .admit_call(
            call.clone(),
            BranchId::new("b").unwrap(),
            200,
            AdmissionConfig {
                max_output_bytes: 128,
            },
        )
        .unwrap();
    writer
        .dispatch_intent(
            &token,
            &charged(1, EventKind::CallAdmitted, &call, vec![1; 16]),
        )
        .unwrap();
    // A symlink under the quota root makes the settle rescan fail
    // deterministically after the frame is already durable.
    std::os::unix::fs::symlink(root.join("set.segments"), root.join("foreign")).unwrap();
    let error = writer
        .settle_output(&token, &charged(2, EventKind::Message, &call, vec![2; 32]))
        .expect_err("settle must fail");
    assert!(
        format!("{error:?}").contains("foreign file"),
        "unexpected error: {error:?}"
    );
    let mut seqs = Vec::new();
    writer
        .replay(|item| {
            if let ReplayItem::Record(record) = item {
                seqs.push((record.event().sequence.get(), record.event().kind));
            }
            true
        })
        .unwrap();
    assert_eq!(
        seqs,
        vec![
            (1, EventKind::CallAdmitted),
            (2, EventKind::Message),
            (3, EventKind::CallSettled),
        ],
        "the committed frames stay visible, ending in the durable unknown trace"
    );
    let head = writer.summaries().last().expect("head summary");
    assert_eq!(head.count, 3, "the summary counts every committed frame");
    let unknown: Vec<String> = writer
        .unknown_calls()
        .iter()
        .map(|id| id.as_str().to_string())
        .collect();
    assert_eq!(unknown, vec!["c-charged"], "the call is marked unknown");
    // With the fault gone the next admission must continue after the
    // unknown trace: stale cursors would demand an older sequence again.
    std::fs::remove_file(root.join("foreign")).unwrap();
    let next = CallId::new("c-next").unwrap();
    let token = writer
        .admit_call(
            next.clone(),
            BranchId::new("b").unwrap(),
            200,
            AdmissionConfig {
                max_output_bytes: 128,
            },
        )
        .unwrap();
    writer
        .dispatch_intent(
            &token,
            &charged(4, EventKind::CallAdmitted, &next, vec![3; 16]),
        )
        .expect("writer advances after charged settle failure");
    let _ = std::fs::remove_dir_all(&root);
}

/// "A set whose segments disagree on format version or writer metadata
/// refuses to open even if each segment is individually well-formed" was
/// asserted for the format-version half only. `incompatible_versions_fail_visibly`
/// covers a future *envelope* schema and a segment whose format version is
/// 99, but no test built a set whose segments disagree on v2 writer
/// metadata, even though that is the third branch the rule names.
///
/// The fixture is assembled the way a mixed set actually appears: two
/// segment sets written by the same session under different durability
/// policies, same records, same sequences. Each set is opened first and
/// must be individually well-formed, so the spliced set cannot be
/// dismissed as corrupt bytes — it is a set of good segments that do not
/// belong together, which is exactly what must not replay.
#[test]
fn segments_disagreeing_on_writer_metadata_refuse_to_open() {
    let root = dir("mixed-metadata");
    let strict_dir = root.join("strict.segments");
    let relaxed_dir = root.join("relaxed.segments");
    let relaxed_mode = WriteMode::Relaxed(RelaxedLimits {
        max_bytes: 1 << 20,
        max_records: 64,
    });

    // Both sets carry the same four records and roll into two segments,
    // so only the v2 metadata region differs between them.
    let mut strict =
        LockedSegmentWriter::create_or_recover(&strict_dir, session(), WriteMode::Strict, config())
            .unwrap()
            .0;
    let mut relaxed =
        LockedSegmentWriter::create_or_recover(&relaxed_dir, session(), relaxed_mode, config())
            .unwrap()
            .0;
    for seq in 1..=4u64 {
        strict.append(&raw(seq)).unwrap();
        relaxed.append(&raw(seq)).unwrap();
    }
    drop(strict);
    drop(relaxed);

    // Each set is well-formed on its own terms.
    assert!(
        LockedSegmentWriter::create_or_recover(&strict_dir, session(), WriteMode::Strict, config())
            .is_ok(),
        "the strict set opens"
    );
    assert!(
        LockedSegmentWriter::create_or_recover(&relaxed_dir, session(), relaxed_mode, config())
            .is_ok(),
        "the relaxed set opens"
    );
    let names: Vec<String> = std::fs::read_dir(&strict_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        names.iter().filter(|n| n.ends_with(".wispj")).count() >= 2,
        "the fixture needs a sealed predecessor and a head: {names:?}"
    );

    // Splice the relaxed tail into the strict set. Every segment is
    // individually valid; the set as a whole mixes durability policies.
    std::fs::copy(
        relaxed_dir.join("seg-000002.wispj"),
        strict_dir.join("seg-000002.wispj"),
    )
    .expect("the relaxed tail replaces the strict one");

    let opened =
        LockedSegmentWriter::create_or_recover(&strict_dir, session(), WriteMode::Strict, config());
    assert!(
        opened.is_err(),
        "a set mixing durability policies opened and indexed {} segments",
        opened
            .map(|(writer, _)| writer.summaries().len())
            .unwrap_or_default()
    );
    let err = opened.err().expect("the open already refused");
    assert!(
        matches!(
            err,
            WriterError::Journal(JournalError::Corrupt("segment writer metadata mismatch"))
        ),
        "the open names the metadata mismatch: {err:?}"
    );

    // The refusal is total: the mixed set yields no replay at all,
    // rather than silently continuing the history from the segment
    // whose metadata happened to be read first.
    let mut reader =
        LockedSegmentWriter::create_or_recover(&relaxed_dir, session(), relaxed_mode, config())
            .unwrap()
            .0;
    let mut replayed = Vec::new();
    reader
        .replay(|item| {
            if let ReplayItem::Record(record) = item {
                replayed.push(record.event().sequence.get());
            }
            true
        })
        .unwrap();
    assert_eq!(
        replayed,
        vec![1, 2, 3, 4],
        "the intact set still replays completely, so the splice is the only fault"
    );
}

/// The doc said "unknown files in the directory are ignored only if
/// they do not match the `seg-*.wispj` pattern". That is false as
/// written, and the false part is the consequential part: a stray file
/// does not get ignored, it makes the session refuse to open.
///
/// The refusal comes from the quota scan, not the segment lister. The
/// scan walks the session root and must classify every byte to bound
/// the budget, so it knows exactly six name classes — `seg-*`+`.wispj`,
/// `*.recovery`, `*.lock`, `snap-*`, `*.tmp` (and session-state
/// scratch), `*.cache` — and answers `Corrupt("foreign file in session
/// root")` for anything else. `README` and `notes.txt` are in that
/// anything-else bucket.
///
/// So "matches the pattern" and "is accounted for" are different
/// questions, and the test pins all four answers rather than the one
/// the doc guessed.
#[test]
fn stray_files_are_accounted_or_refused_never_ignored() {
    /// A fresh two-plus-segment set, its replay, and the directory to
    /// drop a stray into.
    fn fresh(tag: &str) -> (std::path::PathBuf, Vec<u64>) {
        let set_dir = dir(tag).join("set.segments");
        let (mut writer, _) = LockedSegmentWriter::create_or_recover(
            &set_dir,
            session(),
            WriteMode::Strict,
            config(),
        )
        .unwrap();
        for seq in 1..=4u64 {
            writer.append(&raw(seq)).unwrap();
        }
        drop(writer);
        let (seqs, _) = stream_set(&set_dir);
        (set_dir, seqs)
    }

    // 1. Every class the scan accounts for is invisible to history.
    for (tag, name) in [
        ("recovery", "seg-000001.wisp.recovery"),
        ("tmp", "scan-in-progress.tmp"),
        ("snapshot", "snap-000001.wispjs"),
        ("cache", "replay.cache"),
    ] {
        let (set_dir, before) = fresh(&format!("stray-{tag}"));
        std::fs::write(set_dir.join(name), b"sidecar").unwrap();
        let (after, _) = stream_set(&set_dir);
        assert_eq!(
            after, before,
            "{name} is accounted and leaves history alone"
        );
    }

    // 2. A name the scan classes as a segment but the lister's digit
    //    rule rejects is accounted yet never read as history. This is
    //    the half of the doc's sentence that is true.
    let (set_dir, before) = fresh("stray-nonumeric");
    std::fs::write(set_dir.join("seg-abc.wispj"), b"not a segment").unwrap();
    let (after, _) = stream_set(&set_dir);
    assert_eq!(
        after, before,
        "a non-numeric seg-* name is accounted but not indexed, so history is unchanged"
    );

    // 3. The false half: an unaccountable name is refused, not ignored.
    //    Each case gets its own set, because the first refusal leaves a
    //    directory nobody can open again.
    for (tag, name) in [("readme", "README"), ("notes", "notes.txt")] {
        let (set_dir, _) = fresh(&format!("stray-foreign-{tag}"));
        std::fs::write(set_dir.join(name), b"stray").unwrap();
        let opened = LockedSegmentWriter::create_or_recover(
            &set_dir,
            session(),
            WriteMode::Strict,
            config(),
        );
        assert!(
            opened.is_err(),
            "{name} was ignored; it must refuse instead"
        );
        assert!(
            matches!(
                opened.err(),
                Some(WriterError::Journal(JournalError::Corrupt(
                    "foreign file in session root"
                )))
            ),
            "{name} refuses for the right reason"
        );
    }

    // 4. Matching the pattern is necessary but not sufficient to be
    //    seen: a *directory* named like a segment is recursed into
    //    before it is ever classified, so nothing accounts for it and
    //    the lister sees a gap where the file would have been.
    let (set_dir, _) = fresh("stray-dir-segment");
    std::fs::create_dir_all(set_dir.join("seg-000009.wispj")).unwrap();
    let opened =
        LockedSegmentWriter::create_or_recover(&set_dir, session(), WriteMode::Strict, config());
    assert!(
        matches!(
            opened.err(),
            Some(WriterError::Journal(JournalError::Corrupt(
                "segment gap refuses open"
            )))
        ),
        "a directory wearing a segment name is a gap, not a stray to skip"
    );

    // A plain subdirectory is walked and found empty, so it costs
    // nothing and breaks nothing — the tolerance is real, and stops
    // at names, not at directories.
    let (set_dir, before) = fresh("stray-subdir");
    std::fs::create_dir_all(set_dir.join("nested")).unwrap();
    let (after, _) = stream_set(&set_dir);
    assert_eq!(
        after, before,
        "an empty subdirectory is walked, not refused"
    );
}

/// "The builder scans each segment by reading its header plus per-frame
/// u32 lengths only (bounded 1..=1_048_576 reads)" was bounded only on
/// one side. `journal.rs` checks a corrupt length against
/// `MAX_ENVELOPE_BYTES`, but every existing fixture declares 0 or
/// 1 048_577 — one byte *over* the cap — so the edge itself was never
/// walked. A cap written `>=` instead of `>` would refuse a
/// maximum-legal frame and every test would still pass.
///
/// Both sides of the edge are measured here, and each frame is written
/// with the bytes its length declares. That matters: sizing the buffer
/// to the declared length *including* the 4-byte prefix leaves the
/// reader four bytes short, and a short frame is a torn tail, which is
/// repaired rather than refused. A fixture built that way would report
/// a clean open for the wrong reason.
///
/// **What this does not prove:** the check's position relative to the
/// allocation. Moving `vec![0; length]` above the cap check yields the
/// same `RecordSize`, because the allocation succeeds on a host with
/// room and is never observable from outside otherwise — a regression
/// there only shows up as an allocator abort on a smaller machine. The
/// bound is therefore asserted as an error contract, not as a
/// memory-safety property.
#[test]
fn a_frame_exactly_at_the_cap_is_decoded_and_one_byte_over_is_refused() {
    /// A one-record set plus one hand-built frame appended after it, so
    /// the walk reaches the corrupt length with the valid prefix
    /// already behind it and exactly one frame to judge.
    fn set_with_trailer(tag: &str, frame: Vec<u8>) -> std::path::PathBuf {
        let set_dir = dir(tag).join("set.segments");
        let (mut writer, _) = LockedSegmentWriter::create_or_recover(
            &set_dir,
            session(),
            WriteMode::Strict,
            config(),
        )
        .unwrap();
        writer.append(&raw(1)).unwrap();
        drop(writer);
        let mut segment = std::fs::OpenOptions::new()
            .append(true)
            .open(set_dir.join("seg-000001.wispj"))
            .expect("the sealed segment is appendable on disk");
        std::io::Write::write_all(&mut segment, &frame).expect("the frame lands on disk");
        segment.sync_all().expect("the frame is durable");
        set_dir
    }

    /// `declared` counts the payload only; see the note above.
    fn frame_of(declared: usize) -> Vec<u8> {
        let mut frame = Vec::with_capacity(declared + 4);
        frame.extend_from_slice(&(declared as u32).to_be_bytes());
        frame.extend(std::iter::repeat_n(b'x', declared));
        frame
    }

    let open = |set_dir: &std::path::Path| -> Result<(), String> {
        LockedSegmentWriter::create_or_recover(set_dir, session(), WriteMode::Strict, config())
            .map(|_| ())
            .map_err(|error| format!("{error:?}"))
    };

    // One byte over: the length alone decides, and nothing is decoded.
    let over_cap = MAX_ENVELOPE_BYTES + 1;
    let set_dir = set_with_trailer("length-over-cap", frame_of(over_cap));
    assert!(
        matches!(open(&set_dir), Err(ref error) if error.contains("RecordSize")),
        "a {over_cap}-byte frame over the {MAX_ENVELOPE_BYTES} cap is refused as RecordSize: {:?}",
        open(&set_dir)
    );

    // Exactly at the cap is legal to declare, and must be *read*: the
    // payload is not an envelope, so this one fails at the decode. That
    // it fails there rather than on the length is what pins the cap as
    // `>` and not `>=`.
    let at_cap = MAX_ENVELOPE_BYTES;
    let set_dir = set_with_trailer("length-at-cap", frame_of(at_cap));
    assert!(
        matches!(open(&set_dir), Err(ref error) if error.contains("Envelope")),
        "a frame exactly at the cap passes the length check and fails the decode: {:?}",
        open(&set_dir)
    );
}

/// "floor 64: room for a header plus a minimal frame; creation rejects
/// smaller values" was unasserted at both halves, and the justification
/// turns out to be wrong. The floor is where the doc says, but 64 is not
/// room for a header plus a minimal frame: the smallest envelope that can
/// exist is already 95 bytes, and the quota's own per-segment header
/// allowance is 256. The constant is a conservative floor, not a derived
/// one, and a set configured at it degenerates to one frame per segment.
///
/// Both edges are pinned here, because nothing came near them: every
/// existing fixture configures 300.
#[test]
fn the_segment_size_floor_is_sixty_four_and_is_below_one_frame() {
    let creates = |max_segment_bytes: u64| -> Result<(), String> {
        let set_dir = dir(&format!("floor-{max_segment_bytes}")).join("set.segments");
        LockedSegmentWriter::create_or_recover(
            &set_dir,
            session(),
            WriteMode::Strict,
            SegmentConfig { max_segment_bytes },
        )
        .map(|_| ())
        .map_err(|error| format!("{error:?}"))
    };

    // One below the floor is refused, and the refusal names the config
    // rather than surfacing later as a failed append.
    for below in [0u64, 1, MIN_SEGMENT_BYTES - 1] {
        assert!(
            matches!(creates(below), Err(ref error) if error.contains("max_segment_bytes too small")),
            "{below} is below the floor of {MIN_SEGMENT_BYTES} and must refuse: {:?}",
            creates(below)
        );
    }
    // The floor itself is accepted, so the check is `<` and not `<=`.
    for at_or_above in [MIN_SEGMENT_BYTES, MIN_SEGMENT_BYTES + 1] {
        assert!(
            creates(at_or_above).is_ok(),
            "{at_or_above} is at or above the floor and must be accepted"
        );
    }

    // The floor is smaller than a frame, which is the point the doc got
    // wrong. A minimal envelope is already longer than the floor, so a
    // set configured there seals after every append.
    let minimal = raw(1);
    assert!(
        minimal.len() as u64 > MIN_SEGMENT_BYTES,
        "a minimal envelope is {} bytes, over the {MIN_SEGMENT_BYTES}-byte floor",
        minimal.len()
    );
    let set_dir = dir("floor-degenerate").join("set.segments");
    let (mut writer, _) = LockedSegmentWriter::create_or_recover(
        &set_dir,
        session(),
        WriteMode::Strict,
        SegmentConfig {
            max_segment_bytes: MIN_SEGMENT_BYTES,
        },
    )
    .unwrap();
    for seq in 1..=3u64 {
        writer.append(&raw(seq)).unwrap();
    }
    assert_eq!(
        writer.summaries().len(),
        3,
        "at the floor every frame is oversized, so each one seals its own segment"
    );
    // It is still lossless: the rule that admits an oversized first
    // frame whole is what keeps a floor-sized set usable at all. The
    // writer holds the set lock, so it has to go before the replay.
    drop(writer);
    let (seqs, _) = stream_set(&set_dir);
    assert_eq!(
        seqs,
        vec![1, 2, 3],
        "a degenerate set still replays dense history"
    );
}

/// "It does not open for write, repair, flush, or sync; recovery evidence
/// is read and emitted but never altered" describes
/// `Journal::replay_file_readonly`, which every `replay_session_dir` call
/// goes through. `replay_session_dir` is what the frontend, CLI, loop,
/// eval, subagent, and queue read sessions with — a dozen call sites —
/// and nothing tested the promise that reading does not write.
///
/// The proof that it never opens for write is the filesystem's, not
/// the test's: a read-only descriptor cannot write, so a replay that
/// succeeded against a `0444` segment inside a `0555` directory is a
/// replay that never asked. The proof that it never repairs is
/// separate, because a read-only fixture would fail on the write rather
/// than show the absence of one — so the torn tail is replayed against a
/// writable directory and the bytes are compared.
#[test]
fn replay_session_dir_never_writes_the_session_it_reads() {
    use std::os::unix::fs::PermissionsExt;

    /// A writable multi-segment set, plus its root and per-segment paths.
    fn build(tag: &str) -> (std::path::PathBuf, Vec<u64>) {
        let root = dir(tag);
        let set_dir = root.join("set.segments");
        let (mut writer, _) = LockedSegmentWriter::create_or_recover(
            &set_dir,
            session(),
            WriteMode::Strict,
            config(),
        )
        .unwrap();
        for seq in 1..=4u64 {
            writer.append(&raw(seq)).unwrap();
        }
        drop(writer);
        let (seqs, _) = stream_set(&set_dir);
        (root, seqs)
    }

    fn segments(set_dir: &std::path::Path) -> Vec<std::path::PathBuf> {
        let mut out: Vec<std::path::PathBuf> = std::fs::read_dir(set_dir)
            .expect("set is readable")
            .map(|entry| entry.expect("entry").path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "wispj"))
            .collect();
        out.sort();
        out
    }

    // 1. A read-only session replays in full. If any step opened for
    //    write, created a sidecar, or took the session lock, this fails
    //    with EACCES.
    let (root, expected) = build("readonly-replay");
    let set_dir = root.join("set.segments");
    let before: Vec<Vec<u8>> = segments(&set_dir)
        .iter()
        .map(|path| std::fs::read(path).expect("segment readable"))
        .collect();
    for path in segments(&set_dir) {
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444))
            .expect("segment becomes read-only");
    }
    std::fs::set_permissions(&set_dir, std::fs::Permissions::from_mode(0o555))
        .expect("set directory becomes read-only");
    let mut replayed = Vec::new();
    corelib::segments::replay_session_dir(&set_dir, &session(), |item| {
        if let ReplayItem::Record(record) = item {
            replayed.push(record.event().sequence.get());
        }
        true
    })
    .expect("a read-only session replays without opening for write");
    assert_eq!(replayed, expected, "and yields the whole history");
    let after: Vec<Vec<u8>> = segments(&set_dir)
        .iter()
        .map(|path| std::fs::read(path).expect("segment still readable"))
        .collect();
    assert_eq!(after, before, "a read replay is byte-for-byte inert");
    // Nothing new appeared either: no lock, no sidecar, no temp file.
    let names: Vec<String> = std::fs::read_dir(&set_dir)
        .expect("set still readable")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert!(
        names.iter().all(|name| name.ends_with(".wispj")),
        "and the directory still holds nothing but segments: {names:?}"
    );

    // Restore write permission so the fixture can be cleaned up.
    std::fs::set_permissions(&set_dir, std::fs::Permissions::from_mode(0o755))
        .expect("set directory writable again");
    for path in segments(&set_dir) {
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))
            .expect("segment writable again");
    }

    // 2. A read-only replay does not repair a torn tail. The directory is
    //    writable here on purpose, so this fails on the absence of a
    //    write rather than on permission.
    let (root, _) = build("readonly-no-repair");
    let set_dir = root.join("set.segments");
    let head = segments(&set_dir).pop().expect("a head segment");
    let clean = std::fs::read(&head).expect("head readable");
    let mut torn = clean.clone();
    torn.extend_from_slice(b"\0\0\0\x05he");
    std::fs::write(&head, &torn).expect("tail is torn");
    let mut seen = Vec::new();
    let result = corelib::segments::replay_session_dir(&set_dir, &session(), |item| {
        if let ReplayItem::Record(record) = item {
            seen.push(record.event().sequence.get());
        }
        true
    });
    assert_eq!(
        seen,
        vec![1, 2, 3],
        "readers observe exactly what was journaled, stopping at the tear"
    );
    assert!(
        result.is_err(),
        "and a torn head is reported, never silently repaired: {result:?}"
    );
    assert_eq!(
        std::fs::read(&head).unwrap(),
        torn,
        "the tear is left in place for the writer to reconcile"
    );

    // 3. Recovery evidence is read and emitted, never altered.
    let (root, _) = build("readonly-evidence");
    let set_dir = root.join("set.segments");
    let head = segments(&set_dir).pop().expect("a head segment");
    let mut evidence = vec![0u8; 32];
    evidence[..8].copy_from_slice(b"EVERCV01");
    evidence[8..16].copy_from_slice(&0u64.to_be_bytes());
    evidence[16..24].copy_from_slice(&16u64.to_be_bytes());
    let sidecar = head.with_extension("wispj.recovery");
    std::fs::write(&sidecar, &evidence).expect("evidence present");
    let mut tails = 0usize;
    corelib::segments::replay_session_dir(&set_dir, &session(), |item| {
        if let ReplayItem::RecoveredTail(_) = item {
            tails += 1;
        }
        true
    })
    .expect("evidence is not a reason to refuse a read");
    assert_eq!(
        tails, 1,
        "and the earlier repair stays visible to the reader"
    );
    assert_eq!(
        std::fs::read(&sidecar).unwrap(),
        evidence,
        "but the reader never rewrites it"
    );
}

/// "Records from another session fail loudly instead of leaking across"
/// had no fixture. The `ForeignSession` tests in this crate cover
/// `Journal`, `Resync`, and `Spine`; the segment-level replay that the
/// frontend, CLI, loop, eval, subagent, and queue all read through was
/// untested, and it is the one whose visitor is handed decoded records
/// from another session's bytes.
///
/// The subtle part is ordering. The check is deferred to the end of the
/// segment, so the guarantee is not "the call fails" — it is that the
/// foreign record is never handed to the visitor at all. `foreign` is
/// set before the visit is dispatched, and the visit is guarded by
/// `!foreign`. Visit first and check second, and every caller would
/// already have committed a stranger's event by the time the error
/// arrived.
///
/// The fixture makes the foreign segment *dense* rather than merely
/// foreign, so the sequence check cannot fire first and mask what is
/// being tested: a real segment three is lifted out of another
/// session's set and dropped in as segment two.
#[test]
fn replay_session_dir_withholds_a_foreign_record_before_failing_loudly() {
    /// `raw` above is fixed to this file's session; the donor set needs
    /// envelopes belonging to the other one, at the same frame size so
    /// the segment layout lands where the fixture expects it.
    fn raw_for(id: &SessionId, seq: u64) -> Vec<u8> {
        let event = EventEnvelope {
            session: id.clone(),
            branch: BranchId::new("b").unwrap(),
            sequence: Sequence::new(seq).unwrap(),
            parent: None,
            kind: EventKind::Message,
            call: None,
            plugin: None,
            schema: SchemaVersion::V0,
            payload: vec![7; 40],
        };
        encode_envelope(&event).into_bytes()
    }

    let root = dir("foreign-replay");
    let set_dir = root.join("set.segments");
    let (mut writer, _) =
        LockedSegmentWriter::create_or_recover(&set_dir, session(), WriteMode::Strict, config())
            .unwrap();
    for seq in 1..=3u64 {
        writer.append(&raw(seq)).unwrap();
    }
    // The segment to replace, and the sequence its first record must
    // carry for the host's dense continuation to hold. Replacing the
    // *last* segment means every earlier one is this session's, so the
    // foreign record is reached rather than jumped over.
    let (target_index, target_base) = writer
        .summaries()
        .last()
        .and_then(|summary| {
            summary
                .base_sequence
                .map(|base| (summary.index, base.get()))
        })
        .expect("the host set has at least one record");
    drop(writer);

    // Another session's set, written with the same frame sizes so a
    // segment boundary lands on the same base sequence.
    let other_session = SessionId::new("s-other").expect("a second session id");
    let other_dir = root.join("other.segments");
    let (mut other, _) = LockedSegmentWriter::create_or_recover(
        &other_dir,
        other_session.clone(),
        WriteMode::Strict,
        config(),
    )
    .unwrap();
    for seq in 1..=target_base {
        other
            .append(&raw_for(&other_session, seq))
            .expect("the donor set takes its own session's records");
    }
    let donor = other
        .summaries()
        .iter()
        .find(|summary| summary.base_sequence.map(|base| base.get()) == Some(target_base))
        .map(|summary| other_dir.join(format!("seg-{:06}.wispj", summary.index)))
        .expect("the donor has a segment starting exactly where the host needs one");
    drop(other);

    assert!(donor.is_file(), "the donor segment exists");
    std::fs::copy(&donor, set_dir.join(format!("seg-{target_index:06}.wispj")))
        .expect("the foreign segment replaces the host's tail");
    std::fs::remove_dir_all(&other_dir).expect("the donor set is gone");

    // Replaying as the segment's own session must refuse.
    let mut delivered: Vec<(SessionId, u64)> = Vec::new();
    let err = corelib::segments::replay_session_dir(&set_dir, &session(), |item| {
        if let ReplayItem::Record(record) = item {
            let event = record.event();
            delivered.push((event.session.clone(), event.sequence.get()));
        }
        true
    })
    .expect_err("a foreign segment refuses");
    assert!(
        matches!(err, WriterError::Journal(JournalError::ForeignSession)),
        "and it refuses as a foreign session: {err:?}"
    );
    assert_eq!(
        delivered,
        vec![(session(), 1), (session(), 2)],
        "the foreign record is withheld, not delivered and then retracted"
    );
    assert!(
        !delivered.iter().any(|(id, _)| *id == other_session),
        "nothing from the other session reaches a caller at all"
    );

    // The other direction fails too, at the first segment this time: the
    // set is genuinely two sessions, and neither reading is valid.
    let mut delivered_other: Vec<u64> = Vec::new();
    let err = corelib::segments::replay_session_dir(&set_dir, &other_session.clone(), |item| {
        if let ReplayItem::Record(record) = item {
            delivered_other.push(record.event().sequence.get());
        }
        true
    })
    .expect_err("reading the set as the other session refuses");
    assert!(
        matches!(err, WriterError::Journal(JournalError::ForeignSession)),
        "the refusal is symmetric: {err:?}"
    );
    assert!(
        delivered_other.is_empty(),
        "and the very first segment is already foreign, so nothing is handed over"
    );

    // Reading did not change a thing on the way to refusing.
    assert!(
        std::fs::metadata(set_dir.join("seg-000002.wispj"))
            .unwrap()
            .len()
            > 0,
        "the foreign segment is still on disk, untouched"
    );
}

/// "An empty (not yet written) directory replays as empty history" names
/// one case, and it is the one that works. The neighbouring case is not
/// named and does not behave the same way: a directory that was never
/// created is not empty, and `list_segments` reads it before anything
/// else, so the read fails.
///
/// That distinction is not academic. `SessionInfo` in `frontend`
/// maps a journal I/O error to `HostError::StorageUnavailable`, so
/// asking a frontend for the high-water of a session that has not been
/// written yet reports the storage as unavailable rather than the
/// session as empty — and six other callers read sessions the same way.
///
/// So the two cases are pinned separately rather than left to whichever
/// happens to be true today. The empty case is the documented promise
/// and is asserted as one; the missing case is asserted as the visible
/// error it is, because that is what every caller currently handles.
/// Changing either is then a deliberate act with a test that says so.
#[test]
fn an_empty_segment_directory_replays_as_empty_history_and_a_missing_one_errors() {
    // The documented case: the directory exists and holds no segments.
    let empty_root = dir("empty-replay");
    let empty_dir = empty_root.join("set.segments");
    std::fs::create_dir_all(&empty_dir).expect("an existing, empty set directory");
    let mut visits = 0usize;
    let result = corelib::segments::replay_session_dir(&empty_dir, &session(), |_item| {
        visits += 1;
        true
    });
    assert!(
        result.is_ok(),
        "an empty set replays as empty history, not an error: {result:?}"
    );
    assert_eq!(visits, 0, "and the visitor is never called");

    // A directory that exists but has no session in it: a stray file is
    // still not a segment, so this is the same empty history. That
    // distinguishes "no history" from "no directory" without inventing
    // a third case.
    let stray_root = dir("stray-replay");
    let stray_dir = stray_root.join("set.segments");
    std::fs::create_dir_all(&stray_dir).expect("set directory");
    std::fs::write(stray_dir.join("notes.txt"), b"not a segment").unwrap();
    let mut visits = 0usize;
    corelib::segments::replay_session_dir(&stray_dir, &session(), |_item| {
        visits += 1;
        true
    })
    .expect("a set directory holding no segments is still empty history");
    assert_eq!(visits, 0, "and still visits nothing");

    // The unnamed case: never created at all.
    let missing_dir = dir("missing-replay").join("set.segments");
    assert!(!missing_dir.exists(), "the directory was never made");
    let err = corelib::segments::replay_session_dir(&missing_dir, &session(), |_item| true)
        .expect_err("a missing set directory is a visible error");
    assert!(
        matches!(err, WriterError::Io(_)),
        "and it is an I/O error, which every caller maps to storage-unavailable \
         or equivalent rather than to empty history: {err:?}"
    );
}

/// The early-stop half of `replay_session_dir` had no fixture. Every
/// other test of this function drives the visitor to completion, and the
/// `false` return is a resource bound rather than a convenience: the
/// frontend returns it at `MAX_REPLAY_EVENTS` and flags the result
/// truncated, and six call sites read sessions this way.
///
/// Two properties are load-bearing, and one of them is easy to state and
/// easy to lose. First, `false` stops *delivery* — the segment in
/// progress drains without invoking the visitor, so a consumer that
/// stops mid-segment is not handed the rest of it. Second, no further
/// segment file is opened after the stop. The second is the one the
/// fixture attacks: the later segments are replaced with garbage, so a
/// walk that kept going would fail on them rather than merely waste
/// time. Stopping early has to mean the tail was never touched.
#[test]
fn replay_session_dir_stops_early_without_opening_later_segments() {
    // Many segments, so there is a real tail to avoid.
    let root = dir("stop-early-multi");
    let set_dir = root.join("set.segments");
    let (mut writer, _) =
        LockedSegmentWriter::create_or_recover(&set_dir, session(), WriteMode::Strict, config())
            .unwrap();
    for seq in 1..=4u64 {
        writer.append(&raw(seq)).unwrap();
    }
    let segments = writer.summaries().len();
    drop(writer);
    assert!(
        segments >= 3,
        "the fixture needs a tail: {segments} segments"
    );

    // The complete history, for comparison.
    let mut complete = Vec::new();
    corelib::segments::replay_session_dir(&set_dir, &session(), |item| {
        if let ReplayItem::Record(record) = item {
            complete.push(record.event().sequence.get());
        }
        true
    })
    .expect("a full replay succeeds");
    assert_eq!(complete, vec![1, 2, 3, 4]);

    // Everything after the first segment is now unopenable. Nothing in
    // the contract says the set may not be damaged past the stop point,
    // so a walk that continued would surface the damage.
    // `read_dir` order is arbitrary, so the tail is chosen by sorted
    // name: skipping the first *entry* would sometimes overwrite the
    // head, and the fixture would fail for the wrong reason.
    let mut names: Vec<String> = std::fs::read_dir(&set_dir)
        .expect("set readable")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .filter(|name| name.ends_with(".wispj"))
        .collect();
    names.sort();
    // The damage starts at the *third* segment, because both stop points
    // below land inside the first two. Damaging from the second would
    // make the second probe fail on a segment the consumer legitimately
    // asked for.
    for name in names.iter().skip(2) {
        std::fs::write(set_dir.join(name), b"not a segment at all").unwrap();
    }

    for stop_after in 1..=2usize {
        let mut delivered = Vec::new();
        let result = corelib::segments::replay_session_dir(&set_dir, &session(), |item| {
            if let ReplayItem::Record(record) = item {
                delivered.push(record.event().sequence.get());
                // Stop once enough has been seen; the first segment
                // holds one record, so this leaves later segments to be
                // opened or not.
                return delivered.len() < stop_after;
            }
            true
        });
        assert!(
            result.is_ok(),
            "stopping after {stop_after} succeeded rather than reading the \
             damaged tail: {result:?}"
        );
        assert_eq!(
            delivered,
            (1..=stop_after as u64).collect::<Vec<u64>>(),
            "and delivered exactly the prefix the consumer asked for"
        );
    }

    // The in-progress segment drains without invoking the visitor. This
    // set puts every record in one segment, so stopping after two must
    // still not hand over records three and four.
    let single_root = dir("stop-early-single");
    let single_dir = single_root.join("set.segments");
    let (mut writer, _) = LockedSegmentWriter::create_or_recover(
        &single_dir,
        session(),
        WriteMode::Strict,
        SegmentConfig {
            max_segment_bytes: 1 << 20,
        },
    )
    .unwrap();
    for seq in 1..=4u64 {
        writer.append(&raw(seq)).unwrap();
    }
    assert_eq!(writer.summaries().len(), 1, "one segment holds all four");
    drop(writer);

    let mut delivered = Vec::new();
    corelib::segments::replay_session_dir(&single_dir, &session(), |item| {
        if let ReplayItem::Record(record) = item {
            delivered.push(record.event().sequence.get());
            return delivered.len() < 2;
        }
        true
    })
    .expect("stopping mid-segment succeeds");
    assert_eq!(
        delivered,
        vec![1, 2],
        "the rest of the segment drains without being delivered"
    );
}

/// `replay_session_dir` promises to take no session lock and keep no
/// quota ledger. The no-ledger half follows from the read-only fixtures
/// already here, but the no-lock half is a *concurrency* claim and was
/// untested — and it is the one a reader actually depends on. A reader
/// that took the lock would block behind any live writer, so the
/// frontend, CLI, loop, eval, subagent, and queue could all be stalled
/// by a session being written to.
///
/// The fixture holds the set lock from a separate writer handle and
/// then reads. If the read path acquired the same lock it would fail
/// with `Lock(Held)`; if it correctly ignores the lock, the history
/// comes back whole. That inverts the usual direction: instead of
/// proving the lock is exclusive, it proves a reader does not want it.
///
/// The second half is that a reader creates no quota state. A ledger
/// writes, and the read-only proof last time covered the *files*; this
/// covers the accounting, by checking the set directory and its parent
/// are byte-for-byte unchanged by a read on a session with a real
/// budget behind it.
#[test]
fn replay_session_dir_reads_while_a_writer_holds_the_set_lock() {
    let root = dir("concurrent-replay");
    let set_dir = root.join("set.segments");
    let (mut writer, _) =
        LockedSegmentWriter::create_or_recover(&set_dir, session(), WriteMode::Strict, config())
            .unwrap();
    for seq in 1..=3u64 {
        writer.append(&raw(seq)).unwrap();
    }
    // `writer` still holds the session lock for `set_dir` and is alive
    // for the whole read below. A reader that wanted the lock would be
    // refused here.
    let mut delivered = Vec::new();
    corelib::segments::replay_session_dir(&set_dir, &session(), |item| {
        if let ReplayItem::Record(record) = item {
            delivered.push(record.event().sequence.get());
        }
        true
    })
    .expect("a reader does not contend for the session lock");
    assert_eq!(
        delivered,
        vec![1, 2, 3],
        "and sees the whole acknowledged history while a writer is live"
    );

    // The writer is untouched by the read: it still owns the lock and
    // still appends densely, which it could not do if the reader had
    // taken and released it.
    writer
        .append(&raw(4))
        .expect("the live writer still appends after a concurrent read");
    assert_eq!(writer.summaries().len(), 4, "and its segment set advanced");

    // A read creates no quota or accounting state. The quota root is the
    // parent of the segment directory, so both are compared.
    let before: Vec<(String, Vec<u8>)> = list_files(&root);
    corelib::segments::replay_session_dir(&set_dir, &session(), |_| true)
        .expect("a second read succeeds");
    assert_eq!(
        list_files(&root),
        before,
        "a read leaves no ledger, temp, or lock file behind"
    );
}

/// Every regular file under `dir`, as (relative name, bytes), sorted, so
/// two points in time compare exactly.
fn list_files(dir: &std::path::Path) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        for entry in std::fs::read_dir(&current).expect("readable") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                stack.push(path);
            } else {
                let name = path
                    .strip_prefix(dir)
                    .expect("under the root")
                    .to_string_lossy()
                    .into_owned();
                out.push((name, std::fs::read(&path).expect("readable")));
            }
        }
    }
    out.sort();
    out
}

/// The live session is the one the directory most recently wrote
/// under, not the lexicographically first one. `sessions_in_dir`
/// sorts, so a root holding an older `chat` and a newer `s-m2`
/// had `.next()` name the stale id — and the fan-out attributed
/// its spawn facts and every per-worker terminal to a session
/// the root never had. The audit's point is that "first" is not
/// "live"; the newest segment's mtime is.
#[test]
fn live_session_in_dir_answers_the_newest_session_not_the_first_sorted_one() {
    use corelib::envelope::{encode_envelope, EventEnvelope, EventKind};
    use corelib::journal::Journal;
    use corelib::segments::{live_session_in_dir, sessions_in_dir};
    use corelib::{BranchId, SchemaVersion, Sequence, SessionId};
    use std::fs::File;

    /// One segment file carrying one header and one frame for `id`.
    /// `Journal::create` writes the header, so the file's session
    /// is exactly what `peek_session` reads back.
    fn segment(set_dir: &std::path::Path, file: &str, id: &str) {
        let path = set_dir.join(file);
        let mut journal = Journal::create(
            File::create(&path).expect("segment creates"),
            SessionId::new(id).expect("static id"),
        )
        .expect("header writes");
        let event = EventEnvelope {
            session: SessionId::new(id).expect("static id"),
            branch: BranchId::new("b").expect("static id"),
            sequence: Sequence::new(1).expect("static seq"),
            parent: None,
            kind: EventKind::Message,
            call: None,
            plugin: None,
            schema: SchemaVersion::V0,
            payload: vec![7; 40],
        };
        journal
            .append(&encode_envelope(&event).into_bytes())
            .expect("frame appends");
    }

    let set_dir = dir("live-newest").join("set.segments");
    std::fs::create_dir_all(&set_dir).expect("set dir");

    // Two sessions in one root: the lexicographically smaller is
    // the STALE one left by an earlier run, and the larger is the
    // live one. `LockedSegmentWriter` refuses a foreign session, so
    // the fixture writes the segment files directly — the state
    // `sessions_in_dir` exists to describe.
    segment(&set_dir, "seg-000000.wispj", "chat");
    segment(&set_dir, "seg-000001.wispj", "s-m2");

    // Ordering made explicit rather than dependent on write timing:
    // the stale session's segment is stamped well into the past.
    let stale_times = std::fs::FileTimes::new()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000));
    std::fs::OpenOptions::new()
        .write(true)
        .open(set_dir.join("seg-000000.wispj"))
        .expect("stale segment opens")
        .set_times(stale_times)
        .expect("stale segment stamps");

    // The trap the audit names: the sorted-first session is the
    // stale one, so reading "first" answers about the wrong session.
    let (sorted, _) = sessions_in_dir(&set_dir);
    assert_eq!(
        sorted.first().map(|id| id.as_str()),
        Some("chat"),
        "fixture sanity: the stale session sorts first: {sorted:?}"
    );

    assert_eq!(
        live_session_in_dir(&set_dir).map(|id| id.as_str().to_string()),
        Some("s-m2".to_string()),
        "the live session is the one most recently written, not the first sorted"
    );
}

/// The change detector: a follower asks the shape of a segment set
/// before it reads, so an idle session costs a stat per segment rather
/// than a replay of its whole history.
#[test]
fn the_shape_of_a_segment_set_changes_when_the_writer_appends() {
    let root = dir("shape");
    let set_dir = root.join("set.segments");

    // A root that has not run yet is an empty shape, not an error: a
    // supervisor may watch a root that starts later.
    assert!(
        segment_set_shape(&set_dir)
            .expect("a missing directory is not a failure")
            .is_empty(),
        "a root that has not started holds nothing"
    );

    let (mut writer, _) = LockedSegmentWriter::create_or_recover(
        &set_dir,
        session(),
        WriteMode::Strict,
        // A roomy segment, so the append grows the head rather than
        // rolling over: the shape change under test is the growth.
        SegmentConfig {
            max_segment_bytes: 1 << 20,
        },
    )
    .unwrap();
    writer.append(&raw(1)).unwrap();
    let first = segment_set_shape(&set_dir).expect("the shape reads");
    assert_eq!(first.len(), 1, "one segment: {first:?}");
    assert_eq!(first[0].index, 1, "the first segment is seg-000001");
    assert!(first[0].bytes > 0, "the segment holds bytes");

    // Nothing moved: the shape is the same, so a follower reads
    // nothing and costs a stat.
    assert_eq!(
        segment_set_shape(&set_dir).expect("the shape reads"),
        first,
        "an unwritten journal has the same shape"
    );

    // The writer appends: the shape moves.
    writer.append(&raw(2)).unwrap();
    let second = segment_set_shape(&set_dir).expect("the shape reads");
    assert_ne!(second, first, "an append changes the shape");
    assert!(
        second[0].bytes > first[0].bytes,
        "the segment grew: {:?} then {:?}",
        first[0].bytes,
        second[0].bytes
    );
}

fn raw_marker(seq: u64, payload: &[u8]) -> Vec<u8> {
    let event = EventEnvelope {
        session: session(),
        branch: BranchId::new("b").unwrap(),
        sequence: Sequence::new(seq).unwrap(),
        parent: None,
        kind: EventKind::Custom,
        call: None,
        plugin: Some(corelib::PluginId::new("loop").unwrap()),
        schema: SchemaVersion::V0,
        payload: payload.to_vec(),
    };
    encode_envelope(&event).into_bytes()
}

/// The listing peek reads from the newest segment backwards and stops
/// at the first segment that carries a match: an old or long history
/// yields its latest outcome without replaying the rest.
#[test]
fn newest_session_match_reads_the_tail_without_replaying_older_segments() {
    use corelib::segments::newest_session_match;

    let root = dir("newest-match");
    let set_dir = root.join("set.segments");
    let (mut writer, _) =
        LockedSegmentWriter::create_or_recover(&set_dir, session(), WriteMode::Strict, config())
            .unwrap();
    let mut seq = 1u64;
    writer.append(&raw_marker(seq, b"phase: EARLY")).unwrap();
    for _ in 0..12 {
        seq += 1;
        writer.append(&raw_marker(seq, &[b'x'; 120])).unwrap();
    }
    seq += 1;
    let late_seq = seq;
    writer.append(&raw_marker(seq, b"phase: LATE")).unwrap();
    for _ in 0..4 {
        seq += 1;
        writer.append(&raw_marker(seq, &[b'y'; 120])).unwrap();
    }
    drop(writer);
    let segments = std::fs::read_dir(&set_dir)
        .unwrap()
        .filter(|entry| {
            entry
                .as_ref()
                .is_ok_and(|entry| entry.file_name().to_string_lossy().ends_with(".wispj"))
        })
        .count();
    assert!(
        segments >= 3,
        "the fixture spans several segments: {segments}"
    );
    let before = list_files(&set_dir);

    let mut visited = Vec::new();
    let found: Option<String> = newest_session_match(&set_dir, &session(), |event| {
        visited.push(event.sequence.get());
        if event.payload.starts_with(b"phase: ") {
            Some(String::from_utf8_lossy(&event.payload).into_owned())
        } else {
            None
        }
    })
    .expect("the peek reads the tail");
    assert_eq!(found.as_deref(), Some("phase: LATE"));
    assert!(
        visited.contains(&late_seq),
        "the matching segment was scanned: {visited:?}"
    );
    assert!(
        !visited.contains(&1),
        "the older segment holding the stale outcome was not read: {visited:?}"
    );
    assert_eq!(list_files(&set_dir), before, "the peek writes nothing");
}

/// A torn trailing frame ends the peek cleanly and earlier complete
/// frames in the same segment still answer; the file is left alone.
#[test]
fn newest_session_match_tolerates_a_torn_tail_without_writing() {
    use corelib::segments::newest_session_match;

    let root = dir("newest-torn");
    let set_dir = root.join("set.segments");
    let roomy = SegmentConfig {
        max_segment_bytes: 1 << 20,
    };
    let (mut writer, _) =
        LockedSegmentWriter::create_or_recover(&set_dir, session(), WriteMode::Strict, roomy)
            .unwrap();
    writer
        .append(&raw_marker(1, b"phase: LAST-COMPLETE"))
        .unwrap();
    writer.append(&raw_marker(2, b"plain")).unwrap();
    drop(writer);
    let segment = set_dir.join("seg-000001.wispj");
    {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&segment)
            .unwrap();
        // A length prefix promising 50 bytes followed by only 3.
        file.write_all(&[0, 0, 0, 50, 1, 2, 3]).unwrap();
    }
    let before = list_files(&set_dir);
    let found = newest_session_match(&set_dir, &session(), |event| {
        event
            .payload
            .starts_with(b"phase: ")
            .then(|| String::from_utf8_lossy(&event.payload).into_owned())
    })
    .expect("a torn tail is not an error for the peek");
    assert_eq!(found.as_deref(), Some("phase: LAST-COMPLETE"));
    assert_eq!(list_files(&set_dir), before, "the peek writes nothing");
}
