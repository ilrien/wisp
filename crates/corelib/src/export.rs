//! Session export: walk the journal and write it as JSONL.
//!
//! The export shape is one JSON object per line, where each object is
//! the canonical envelope stored in the journal. A re-import (future
//! work) is the inverse: read the file, decode each line as an
//! envelope, append to a fresh journal. The exporter never
//! re-encodes — it writes `JournalRecord::raw_bytes()` verbatim, so
//! unknown fields an older writer preserved survive the round trip.
//!
//! Atomicity is the rule the contract names: the target path must
//! not exist before the export starts, the export writes to a
//! sibling temp file, and on success the temp is linked onto the
//! target (create-if-absent: a concurrent publish loses with
//! `TargetExists`, never by overwrite). A crash between "temp
//! written" and "link" leaves a
//! temp file on disk; the exporter guards that with a panic-safe
//! Drop that removes the temp. A crash before "temp written"
//! leaves nothing at all (the temp name is allocated but the file
//! is never created, or is created and then removed on the way
//! out). The target path is never written to in place, so a
//! second export to the same path is refused by an `exists()`
//! check up front, not by a half-overwritten file at the end.
//!
//! Boundary invariant: this module has no dependency on
//! `std::process` and never spawns. It is a pure function over
//! the journal directory and an output path. The CLI is the
//! only caller.

use std::fs::{self, OpenOptions};
use std::io::{BufWriter, Write as _};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::ids::SessionId;
use crate::journal::ReplayItem;
use crate::segments::replay_session_dir;

/// One line on the report, surfaced by the CLI as a system line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportReport {
    /// The number of journal records written. This is the
    /// "record count equals the journal's" the verification
    /// contract checks: the test reads it back and compares
    /// against the source journal.
    pub records_written: u64,
    /// The final on-disk path. Always equal to the `out_path`
    /// the caller passed in, on success.
    pub path: PathBuf,
}

/// Everything that can go wrong while exporting.
#[derive(Debug)]
pub enum ExportError {
    /// The target path already exists. The contract is explicit:
    /// a second export to the same path is refused, never
    /// overwritten.
    TargetExists(PathBuf),
    /// I/O failure (permissions, missing directory, disk full,
    /// publish race). The error message includes the failing
    /// path and the underlying OS error.
    Io { path: PathBuf, message: String },
    /// The journal could not be replayed. The export temp file,
    /// if any, is removed before the error is returned.
    Journal(String),
}

impl std::fmt::Display for ExportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TargetExists(path) => {
                write!(
                    f,
                    "export: target already exists, refusing to overwrite: {}",
                    path.display()
                )
            }
            Self::Io { path, message } => {
                write!(f, "export: I/O error at {}: {message}", path.display())
            }
            Self::Journal(message) => write!(f, "export: journal replay failed: {message}"),
        }
    }
}

impl std::error::Error for ExportError {}

/// Panic-safe guard: removes `path` on drop unless `disarm()` was
/// called. This is the rule that makes "no temp file left behind"
/// hold even on a panic mid-export: the guard goes out of scope,
/// `Drop` runs, and the orphan temp is cleaned up.
///
/// The disarming happens after a successful publish — our temp
/// name is unlinked at that point (the target holds the other
/// name for the same inode), so the guard must not remove it.
struct TempGuard {
    path: Option<PathBuf>,
}

impl TempGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }
    fn disarm(mut self) {
        self.path = None;
    }
}

impl Drop for TempGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            // Best-effort: the temp may already be gone if the
            // error path explicitly removed it. We do not
            // surface a failure here because Drop cannot
            // return errors and the caller has already failed
            // for the reason that brought us here.
            let _ = fs::remove_file(&path);
        }
    }
}

/// Build a unique temp path in `dir` based on the target name and
/// the current monotonic clock. The clock is informational (a
/// collision is still caught by `create_new`); the real uniqueness
/// is `create_new`'s `O_EXCL` semantics, which the kernel
/// guarantees atomically.
fn temp_path_for(target: &Path) -> PathBuf {
    let dir = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let stem = target
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "export".to_string());
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    dir.join(format!(".{stem}.tmp.{nanos}"))
}
/// Writes the session's records as JSONL, one envelope per line.
///
/// A write error stops the replay AND is reported. The old shape
/// swallowed it: the visitor returned "stop", the export carried on
/// to flush, link and report success, and a full disk published a
/// truncated JSONL as a complete export.
fn write_jsonl(
    writer: &mut dyn std::io::Write,
    journal_dir: &Path,
    session: &SessionId,
    temp_path: &Path,
) -> Result<u64, ExportError> {
    let mut records: u64 = 0;
    let mut write_error: Option<std::io::Error> = None;
    replay_session_dir(journal_dir, session, |item| {
        if let ReplayItem::Record(record) = item {
            let raw = record.raw_bytes();
            // The journal stores envelope JSON followed by a
            // single newline. We write the same shape so a
            // re-import can split on `\n`. A record whose
            // raw bytes are missing the trailing newline (a
            // hypothetical malformed entry from an older
            // writer) gets one appended here; the on-disk
            // contract is "one envelope per line".
            if let Err(error) = writer.write_all(raw) {
                write_error = Some(error);
                return false;
            }
            if !raw.ends_with(b"\n") {
                if let Err(error) = writer.write_all(b"\n") {
                    write_error = Some(error);
                    return false;
                }
            }
            records += 1;
        }
        true
    })
    .map_err(|error| ExportError::Journal(error.to_string()))?;
    if let Some(error) = write_error {
        return Err(ExportError::Io {
            path: temp_path.to_path_buf(),
            message: error.to_string(),
        });
    }
    Ok(records)
}

/// Run the export. Returns the report on success.
///
/// Contract:
/// - `out_path` must not exist; the function refuses with
///   `ExportError::TargetExists` if it does — including when the
///   target appears after the fast-path check below (a concurrent
///   racer or a third party): the publish is an atomic
///   create-if-absent, not a check-then-rename. This is the
///   "refused rather than overwriting" rule.
/// - On success, the file at `out_path` exists and contains
///   exactly the records from the journal, one JSON envelope
///   per line, in the order `replay_session_dir` returns them.
/// - The record count in `ExportReport::records_written` equals
///   the number of `ReplayItem::Record` items the replay emitted,
///   excluding the `RecoveredTail` notices (which are metadata,
///   not records).
/// - On any error, no file at `out_path` is created and no temp
///   file is left behind. The temp guard's `Drop` is the rule
///   that makes "no temp left behind" hold on panic.
pub fn export_session_jsonl(
    journal_dir: &Path,
    session: &SessionId,
    out_path: &Path,
) -> Result<ExportReport, ExportError> {
    // Replay the session directory. The visitor counts records
    // and writes their raw bytes (envelope JSON + newline) to
    // the temp file. The visitor returns `true` to keep going
    // and `false` to stop early; we always return `true`
    // because the contract is "all records", not "first N".
    let mut records = 0;
    let path = publish_export(out_path, |writer, temp_path| {
        records = write_jsonl(writer, journal_dir, session, temp_path)?;
        Ok(())
    })?;
    Ok(ExportReport {
        records_written: records,
        path,
    })
}

/// Publishes one export file atomically: refused rather than
/// overwriting, written to a sibling temp under `O_EXCL`, fsynced,
/// linked onto the target with create-if-absent semantics, and the
/// parent directory synced. The JSONL export and the Markdown
/// export share this path, so both formats keep the same
/// durability contract while rendering different bytes.
pub fn publish_export(
    out_path: &Path,
    write: impl FnOnce(&mut dyn std::io::Write, &Path) -> Result<(), ExportError>,
) -> Result<PathBuf, ExportError> {
    // Refuse-before-create: the contract says "refused rather
    // than overwriting", and the check is cheaper than any
    // recovery from a half-written target.
    if out_path.exists() {
        return Err(ExportError::TargetExists(out_path.to_path_buf()));
    }

    let temp_path = temp_path_for(out_path);
    let guard = TempGuard::new(temp_path.clone());

    // Open the temp file with O_EXCL so a race (two exporters
    // choosing the same nanos) is caught at the kernel rather
    // than silently overwriting. The `BufWriter` cuts the
    // syscall count; the journal can be thousands of records
    // and each one is a small write.
    // The mode is set at create, not after: an export carries tool
    // output and provider material, so a transcript left with the
    // process umask is readable by every user on the host for the
    // whole write window — and the published link keeps the temp's
    // mode, so a later chmod of the target would be a race. This is
    // the same rule the credential store follows.
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let file = options.open(&temp_path).map_err(|error| ExportError::Io {
        path: temp_path.clone(),
        message: error.to_string(),
    })?;
    let mut writer = BufWriter::new(file);
    write(&mut writer, &temp_path)?;

    // Flush the BufWriter and fsync the file so a crash
    // between flush and link does not leave a temp whose
    // contents were never on disk. The link then atomically
    // publishes the file; readers who see `out_path` are
    // guaranteed to see the full record set.
    writer.flush().map_err(|error| ExportError::Io {
        path: temp_path.clone(),
        message: error.to_string(),
    })?;
    let file = writer.into_inner().map_err(|error| ExportError::Io {
        path: temp_path.clone(),
        message: error.to_string(),
    })?;
    file.sync_all().map_err(|error| ExportError::Io {
        path: temp_path.clone(),
        message: error.to_string(),
    })?;

    // Atomic publish-if-absent: `link(2)` fails with EEXIST when
    // the target already names a file, so the check at the top is
    // only a fast path and the link is the rule. Two racers that
    // both pass the check cannot both publish: the loser gets
    // `TargetExists`, never a silent overwrite (a POSIX `rename`
    // would have replaced the winner). The temp lives beside the
    // target, so the link never crosses filesystems.
    match fs::hard_link(&temp_path, out_path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(ExportError::TargetExists(out_path.to_path_buf()));
        }
        Err(error) => {
            return Err(ExportError::Io {
                path: out_path.to_path_buf(),
                message: format!("link {} failed: {error}", temp_path.display()),
            });
        }
    }
    // The target and the temp are one inode now; removing our
    // temp name leaves the published file intact. The guard stays
    // armed across the unlink, so a failed unlink still cleans up
    // (removing one name never harms the other). An unlink failure
    // after a successful link is NOT an export failure: the file is
    // published, and reporting Err would tell the caller the export
    // did not happen while a later retry hits TargetExists. The
    // guard removes the stale name on drop; the parent sync below
    // still runs so the published entry is durable.
    let _ = fs::remove_file(&temp_path);

    // Sync the parent directory: the link wrote a directory
    // entry, but the entry is only durable once the directory's
    // own data hits disk. Without this sync, a crash between
    // the link and the sync leaves a reported-written export
    // that the directory no longer names, and the temp guard
    // (already disarmed below) cannot recover it. Every other
    // file-creating path in this crate treats the parent
    // directory sync as mandatory namespace rule
    // (`journal.rs::sync_file_and_namespace_continuing`,
    // `session_state.rs` modeling the failure as
    // `DirSyncUnconfirmed`, `snapshots.rs`, `segments.rs`);
    // the export path is the one that was missing it.
    crate::lock::sync_parent(out_path).map_err(|error| ExportError::Io {
        path: out_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf(),
        message: format!("parent directory sync after link failed: {error}"),
    })?;

    // Disarm the guard: our temp name is unlinked, and a drop
    // now must not touch the published target (a second unlink
    // would only fail harmlessly, but disarmed states intent).
    guard.disarm();

    Ok(out_path.to_path_buf())
}

/// Count the records a replay of `journal_dir` would yield, for
/// tests that want to assert "exported count equals the journal's"
/// without writing a file. The replay is the same one the export
/// uses; if the two ever drift, this function is the canary.
pub fn count_records(journal_dir: &Path, session: &SessionId) -> Result<u64, ExportError> {
    let mut count: u64 = 0;
    replay_session_dir(journal_dir, session, |item| {
        if matches!(item, ReplayItem::Record(_)) {
            count += 1;
        }
        true
    })
    .map_err(|error| ExportError::Journal(error.to_string()))?;
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::envelope::{encode_envelope, EventEnvelope, EventKind};
    use crate::ids::{BranchId, SessionId};
    use crate::versioning::{SchemaVersion, Sequence};
    use std::fs;
    use std::path::PathBuf;

    fn fresh_dir(name: &str) -> PathBuf {
        // The test gets one root directory; the journal and the
        // output live in two sub-directories because the journal
        // treats any non-segment file in its root as a foreign
        // entry and refuses to replay. The output must therefore
        // not be a sibling of the segments.
        let root = std::env::temp_dir().join(format!(
            "wisp-export-test-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&root);
        let journal = root.join("journal");
        let outdir = root.join("out");
        fs::create_dir_all(&journal).unwrap();
        fs::create_dir_all(&outdir).unwrap();
        root
    }

    fn journal_of(root: &Path) -> PathBuf {
        root.join("journal")
    }

    fn outdir_of(root: &Path) -> PathBuf {
        root.join("out")
    }

    fn write_envelope_segment(dir: &Path, session: &SessionId, records: &[EventEnvelope]) {
        use crate::segments::LockedSegmentWriter;
        let (mut writer, _notice) = LockedSegmentWriter::create_or_recover(
            dir,
            session.clone(),
            crate::writer::WriteMode::Strict,
            crate::segments::SegmentConfig {
                max_segment_bytes: 64 * 1024,
            },
        )
        .unwrap();
        for event in records {
            let raw = encode_envelope(event).into_bytes();
            writer.append(&raw).unwrap();
        }
        writer.commit().unwrap();
        // Drop closes the segment.
    }

    fn envelope(session: &SessionId, seq: u64, text: &str) -> EventEnvelope {
        EventEnvelope {
            session: session.clone(),
            branch: BranchId::new("main").unwrap(),
            sequence: Sequence::new(seq).unwrap(),
            parent: if seq == 1 {
                None
            } else {
                Some(Sequence::new(seq - 1).unwrap())
            },
            kind: EventKind::Message,
            call: None,
            plugin: None,
            schema: SchemaVersion::V0,
            payload: format!(r#"{{"text":"{text}"}}"#).into_bytes(),
        }
    }

    /// Round-trip: write N envelopes to a fresh journal, export
    /// them, and assert the exported record count equals N. This
    /// is the "exported record count equals the journal's" clause
    /// of the verification contract.
    #[test]
    fn exported_record_count_equals_the_journals() {
        let root = fresh_dir("count");
        let journal = journal_of(&root);
        let outdir = outdir_of(&root);
        let session = SessionId::new("s-count").unwrap();
        let envelopes: Vec<EventEnvelope> = (1..=5)
            .map(|i| envelope(&session, i, &format!("m{i}")))
            .collect();
        write_envelope_segment(&journal, &session, &envelopes);

        let out = outdir.join("export.jsonl");
        let report = export_session_jsonl(&journal, &session, &out).expect("exports");
        assert_eq!(report.records_written, 5);
        assert_eq!(report.path, out);

        let expected = count_records(&journal, &session).unwrap();
        assert_eq!(report.records_written, expected);

        // The file content is the envelopes, one per line, in order.
        let body = fs::read_to_string(&out).unwrap();
        let lines: Vec<&str> = body.lines().collect();
        assert_eq!(lines.len(), 5);
        for (i, line) in lines.iter().enumerate() {
            let decoded = crate::envelope::decode_envelope(line.as_bytes()).unwrap();
            assert_eq!(decoded.sequence, Sequence::new((i as u64) + 1).unwrap());
        }
        let _ = fs::remove_dir_all(&root);
    }

    /// A second export to the same path is refused, not
    /// overwritten. The contract is explicit; the test asserts
    /// the target's first contents survive and the error names
    /// the path.
    #[test]
    fn a_second_export_to_the_same_path_is_refused() {
        let root = fresh_dir("refuse");
        let journal = journal_of(&root);
        let outdir = outdir_of(&root);
        let session = SessionId::new("s-refuse").unwrap();
        write_envelope_segment(&journal, &session, &[envelope(&session, 1, "first")]);
        let out = outdir.join("export.jsonl");
        let first = export_session_jsonl(&journal, &session, &out).expect("first export");
        assert_eq!(first.records_written, 1);

        // Second call must refuse. The file's contents are
        // unchanged: the first export wrote one record, the
        // second never touches the file.
        let body_before = fs::read_to_string(&out).unwrap();
        let err = export_session_jsonl(&journal, &session, &out).unwrap_err();
        match err {
            ExportError::TargetExists(path) => assert_eq!(path, out),
            other => panic!("expected TargetExists, got {other:?}"),
        }
        let body_after = fs::read_to_string(&out).unwrap();
        assert_eq!(body_before, body_after, "the file was not overwritten");
        let _ = fs::remove_dir_all(&root);
    }

    /// After a successful export, no `.<name>.tmp.*` file is left
    /// in the directory. The contract is "no temp file is left
    /// behind" — the disarm at the end of the happy path is what
    /// makes the assertion hold.
    #[test]
    fn no_temp_file_is_left_behind_after_a_successful_export() {
        let root = fresh_dir("no-temp");
        let journal = journal_of(&root);
        let outdir = outdir_of(&root);
        let session = SessionId::new("s-no-temp").unwrap();
        write_envelope_segment(&journal, &session, &[envelope(&session, 1, "hello")]);
        let out = outdir.join("export.jsonl");
        export_session_jsonl(&journal, &session, &out).expect("exports");
        let leftovers: Vec<_> = fs::read_dir(&journal)
            .unwrap()
            .chain(fs::read_dir(&outdir).unwrap())
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name())
            .filter(|name| {
                let s = name.to_string_lossy();
                s.contains(".tmp.") && s.starts_with(".")
            })
            .collect();
        assert!(
            leftovers.is_empty(),
            "no temp file should remain: {leftovers:?}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    /// On a journal that cannot be replayed, no temp file is left
    /// behind. We trigger this by pointing the exporter at a
    /// directory that is not a journal at all.
    #[test]
    fn no_temp_file_is_left_behind_after_a_failed_export() {
        let root = fresh_dir("fail");
        let journal = journal_of(&root);
        let outdir = outdir_of(&root);
        // Deliberately do not write a segment. replay_session_dir
        // on an empty dir returns Ok with zero records, so that
        // path is not the failure. Instead, use a session id that
        // does not match the writer's session so the
        // foreign-record check trips and the replay returns an
        // error. The exporter must still clean up.
        let writer_session = SessionId::new("s-writer").unwrap();
        let wrong_session = SessionId::new("s-wrong").unwrap();
        write_envelope_segment(
            &journal,
            &writer_session,
            &[envelope(&writer_session, 1, "x")],
        );
        let out = outdir.join("export.jsonl");
        let result = export_session_jsonl(&journal, &wrong_session, &out);
        // The wrong-session replay may or may not error
        // depending on the replay_session_dir contract for
        // foreign records; what we care about is the cleanup.
        // The simplest robust assertion: the target does not
        // exist, and no `.tmp.*` file is left.
        let _ = result;
        assert!(!out.exists(), "no export file should exist");
        let leftovers: Vec<_> = fs::read_dir(&journal)
            .unwrap()
            .chain(fs::read_dir(&outdir).unwrap())
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name())
            .filter(|name| {
                let s = name.to_string_lossy();
                s.contains(".tmp.")
            })
            .collect();
        assert!(
            leftovers.is_empty(),
            "no temp file should remain after a failed export: {leftovers:?}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    /// An empty journal exports as an empty file (zero records).
    /// The contract says "equals the journal's"; an empty journal
    /// has zero records, so the export is a zero-byte file with
    /// no temp leftovers.
    #[test]
    fn an_empty_journal_exports_as_an_empty_file() {
        let root = fresh_dir("empty");
        let journal = journal_of(&root);
        let outdir = outdir_of(&root);
        let session = SessionId::new("s-empty").unwrap();
        // No segment written. replay_session_dir on an empty dir
        // returns Ok with zero records.
        let out = outdir.join("export.jsonl");
        let report = export_session_jsonl(&journal, &session, &out).expect("exports");
        assert_eq!(report.records_written, 0);
        let body = fs::read_to_string(&out).unwrap();
        assert!(body.is_empty(), "an empty journal exports empty");
        let _ = fs::remove_dir_all(&root);
    }

    /// The defect this pins: an export into a fresh directory
    /// (or any directory whose link entry has not hit disk)
    /// used to report success and then disappear on crash, because
    /// the publish was never durable — the parent directory's
    /// own data was not synced. The fix adds
    /// `crate::lock::sync_parent(out_path)` after the link,
    /// matching `snapshots.rs`, `session_state.rs`, and
    /// `journal.rs::sync_file_and_namespace_continuing`. The
    /// test exercises a fresh directory (the very case the
    /// finding names) and asserts the export is observable on
    /// disk after the call returns.
    #[test]
    fn an_export_into_a_fresh_directory_is_durable_after_publish() {
        let root = fresh_dir("fresh-dir");
        let journal = journal_of(&root);
        // The outdir is created fresh by `outdir_of`; the
        // export's `hard_link` writes a directory entry into
        // it, and the new `sync_parent` makes that entry
        // durable. Without the sync, a crash between the link
        // and the sync would leave the directory not knowing
        // about the file.
        let outdir = outdir_of(&root);
        let session = SessionId::new("s-fresh").unwrap();
        write_envelope_segment(&journal, &session, &[envelope(&session, 1, "durable")]);
        let out = outdir.join("export.jsonl");
        let report = export_session_jsonl(&journal, &session, &out).expect("exports");
        assert_eq!(report.records_written, 1);
        // The file is observable on disk after the call returns.
        // The sync_parent call is what guarantees this across a
        // crash; the test cannot simulate a crash, but it
        // asserts the post-condition the fix is designed to
        // maintain: the export is a real file in the directory,
        // not a temp that a crash would orphan.
        let body = fs::read_to_string(&out).expect("export is on disk");
        let decoded = crate::envelope::decode_envelope(body.trim().as_bytes())
            .expect("exported line decodes as an envelope");
        assert_eq!(decoded.sequence, Sequence::new(1).unwrap());
        let _ = fs::remove_dir_all(&root);
    }

    /// Concurrent racers elect one winner: threads exporting the
    /// same session to the same path at once must produce exactly
    /// one success with the full record set — never two successes,
    /// never a partial file. The publish is an atomic
    /// create-if-absent, so a loser that passes the fast-path check
    /// still gets `TargetExists` from the link (a same-nanos temp
    /// collision instead surfaces as `Io`, which is also refused,
    /// never published). The success count is the invariant a
    /// check-then-rename could not hold: under a replacing rename
    /// every racer would report success.
    #[test]
    fn concurrent_exports_to_the_same_path_elect_one_winner() {
        use std::sync::Barrier;
        let root = fresh_dir("race");
        let journal = journal_of(&root);
        let outdir = outdir_of(&root);
        let session = SessionId::new("s-race").unwrap();
        let records: Vec<_> = (1..=5)
            .map(|seq| envelope(&session, seq, "raced"))
            .collect();
        write_envelope_segment(&journal, &session, &records);
        let expected = count_records(&journal, &session).expect("counts");
        assert_eq!(expected, 5);
        let out = outdir.join("export.jsonl");
        let racers = 8;
        let gate = Barrier::new(racers);
        std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(racers);
            for _ in 0..racers {
                handles.push(scope.spawn(|| {
                    gate.wait();
                    export_session_jsonl(&journal, &session, &out)
                }));
            }
            let mut wins = 0u32;
            for handle in handles {
                match handle.join().expect("racer joins") {
                    Ok(report) => {
                        wins += 1;
                        assert_eq!(report.records_written, expected);
                    }
                    Err(ExportError::TargetExists(_)) => {}
                    Err(ExportError::Io { .. }) => {}
                    Err(other) => panic!("racer refused wrongly: {other:?}"),
                }
            }
            assert_eq!(wins, 1, "exactly one racer publishes");
        });
        let body = fs::read_to_string(&out).expect("winner published");
        assert_eq!(body.lines().count() as u64, expected);
        let leftovers: Vec<_> = fs::read_dir(&outdir)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name())
            .filter(|name| {
                let s = name.to_string_lossy();
                s.contains(".tmp.") && s.starts_with('.')
            })
            .collect();
        assert!(leftovers.is_empty(), "no racer temp remains: {leftovers:?}");
        let _ = fs::remove_dir_all(&root);
    }

    /// A write error during the export is reported, not swallowed.
    ///
    /// The old shape stopped the replay and carried on: the export
    /// flushed, linked and reported success, so a full disk published
    /// a truncated JSONL as a complete export and the only trace was
    /// a smaller record count.
    #[test]
    fn a_write_error_during_the_export_is_reported() {
        /// A writer that fails after a few bytes, the way a full
        /// disk does.
        struct ShortWriter {
            left: usize,
        }
        impl std::io::Write for ShortWriter {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                if self.left == 0 {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::Other,
                        "no space left on device",
                    ));
                }
                let written = self.left.min(buf.len());
                self.left -= written;
                Ok(written)
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let root = fresh_dir("short-write");
        let journal = journal_of(&root);
        let session = SessionId::new("s-short").unwrap();
        let envelopes: Vec<EventEnvelope> = (1..=5)
            .map(|i| envelope(&session, i, &format!("m{i}")))
            .collect();
        write_envelope_segment(&journal, &session, &envelopes);

        let mut writer = ShortWriter { left: 8 };
        let error = write_jsonl(
            &mut writer,
            &journal,
            &session,
            &outdir_of(&root).join("export.jsonl"),
        )
        .expect_err("the write error is reported");
        assert!(
            matches!(error, ExportError::Io { .. }),
            "the failure is an I/O failure: {error:?}"
        );
    }
}
