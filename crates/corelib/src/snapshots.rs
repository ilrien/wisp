//! Optional capped core snapshots: disposable acceleration caches over the
//! authoritative journal.
//!
//! A snapshot records the deterministic resume state at a covered journal
//! sequence (admitted-call outcomes plus the durability policy) with
//! version/reducer/branch/sequence/checksum metadata. Loading validates
//! everything and returns `None` on any defect — oversize, incompatible,
//! corrupted, or missing — so the caller always falls back to journal
//! replay. Publication is all-or-nothing through the session's shared
//! quota ledger: the scratch reservation precedes any I/O, the bytes are
//! verified by read-back before the atomic rename, and any failure keeps
//! the prior snapshot and the journal intact.
//!
//! Encoding is hand-rolled length-delimited (no new dependencies, MSRV
//! 1.95): all integers little-endian, ids length-prefixed (`u16`, already
//! capped at 128 bytes). Integrity is FNV-1a-64 over the payload — a
//! non-cryptographic torn-write/bitrot check, documented as such in the
//! spec: a checksum failure only discards a disposable cache.

use crate::quota::{accounted_len, QuotaLedger};
use crate::segments::terminal_outcome;
use crate::{BranchId, CallId, EventKind, Sequence, SessionId};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// Snapshot framing version. A bump means old files fail the version check
/// and fall back to replay (never migrated in place).
pub const SNAPSHOT_FORMAT_VERSION: u32 = 1;
/// Resume-state reducer version. A bump means old files are incompatible by
/// construction and fall back to replay.
pub const SNAPSHOT_REDUCER_VERSION: u32 = 1;
const MAGIC: &[u8; 8] = b"EVESNAP1";
/// Upper bound on every byte outside the payload (magic, versions, session
/// and branch ids at max length, covered length, checksum): actual headers
/// stay near 300 bytes, this bounds loader reads.
const MAX_SNAPSHOT_HEADER_BYTES: u64 = 512;
/// Name width for the covered sequence; wider values still parse.
const NAME_WIDTH: usize = 6;

/// Byte cap on the resume-state payload. Zero disables snapshots: every
/// payload exceeds it, so publication always skips and loads always miss.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnapshotConfig {
    pub max_snapshot_bytes: u64,
}

/// One call's reduced outcome at the covered sequence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotCall {
    pub id: CallId,
    pub branch: BranchId,
    pub outcome: crate::segments::CallOutcome,
}

/// The exact core resume state at a covered journal sequence: every
/// admitted call at or below `covered` (sorted by call id) with its
/// outcome — the terminal discriminant when journaled, else in-flight
/// `Unknown` — plus the session durability policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreResumeState {
    pub covered: Sequence,
    pub calls: Vec<SnapshotCall>,
    pub relaxed: bool,
}

/// Publication result. Oversize is an expected skip, not an error: the
/// journal replay remains available.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublishOutcome {
    Published { covered: Sequence },
    SkippedOversize { bytes: u64 },
}

/// Deterministic v0 reducer over replayed raw record bytes: folds
/// `CallAdmitted` intents and `CallSettled` terminals into the resume
/// state covered by the highest sequence observed. Custom entries and
/// messages do not affect the state but their sequences still advance
/// coverage — the snapshot never claims to summarize them. Returns `None`
/// for empty history or for any undecodable frame (replay guarantees
/// validity, so a cache builder must not invent state past a gap).
pub fn reduce_resume_state<'a, I>(frames: I, relaxed: bool) -> Option<CoreResumeState>
where
    I: IntoIterator<Item = &'a [u8]>,
{
    let mut intents: BTreeMap<CallId, (BranchId, Sequence)> = BTreeMap::new();
    let mut terminals: BTreeMap<CallId, crate::segments::CallOutcome> = BTreeMap::new();
    let mut covered: Option<Sequence> = None;
    for raw in frames {
        let event = crate::decode_envelope(raw).ok()?;
        covered = Some(match covered {
            Some(top) if top.get() >= event.sequence.get() => top,
            _ => event.sequence,
        });
        match event.kind {
            EventKind::CallAdmitted => {
                if let Some(id) = event.call.clone() {
                    intents.insert(id, (event.branch.clone(), event.sequence));
                }
            }
            EventKind::CallSettled => {
                if let Some(id) = event.call.clone() {
                    terminals.insert(id, terminal_outcome(raw).ok()?);
                }
            }
            _ => {}
        }
    }
    let covered = covered?;
    let mut calls = Vec::with_capacity(intents.len());
    for (id, (branch, _)) in intents {
        let outcome = terminals
            .get(&id)
            .copied()
            .unwrap_or(crate::segments::CallOutcome::Unknown);
        calls.push(SnapshotCall {
            id,
            branch,
            outcome,
        });
    }
    Some(CoreResumeState {
        covered,
        calls,
        relaxed,
    })
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn outcome_to_u8(outcome: crate::segments::CallOutcome) -> u8 {
    match outcome {
        crate::segments::CallOutcome::Settled => 0,
        crate::segments::CallOutcome::Failed => 1,
        crate::segments::CallOutcome::Unknown => 2,
    }
}

fn u8_to_outcome(raw: u8) -> Option<crate::segments::CallOutcome> {
    match raw {
        0 => Some(crate::segments::CallOutcome::Settled),
        1 => Some(crate::segments::CallOutcome::Failed),
        2 => Some(crate::segments::CallOutcome::Unknown),
        _ => None,
    }
}

fn put_u16(out: &mut Vec<u8>, value: usize) {
    out.extend_from_slice(&(value as u64 as u16).to_le_bytes());
}

fn take_u16(input: &mut &[u8]) -> Option<usize> {
    if input.len() < 2 {
        return None;
    }
    let (head, tail) = input.split_at(2);
    *input = tail;
    Some(u16::from_le_bytes([head[0], head[1]]) as usize)
}

fn take_bytes<'b>(input: &mut &'b [u8], len: usize) -> Option<&'b [u8]> {
    if input.len() < len {
        return None;
    }
    let (head, tail) = input.split_at(len);
    *input = tail;
    Some(head)
}

fn encode_payload(state: &CoreResumeState) -> Vec<u8> {
    let mut out = Vec::new();
    // Fail loud, never wrap: a count above u32::MAX would decode as a
    // different count and poison the resume with a wrong-length read.
    // Unreachable in practice (every call journals bytes against the
    // quota budget), so firing names a corrupt in-memory state.
    let count = u32::try_from(state.calls.len())
        .expect("snapshot call count fits u32: journal quota bounds calls far below");
    out.extend_from_slice(&count.to_le_bytes());
    for call in &state.calls {
        put_u16(&mut out, call.id.as_str().len());
        out.extend_from_slice(call.id.as_str().as_bytes());
        put_u16(&mut out, call.branch.as_str().len());
        out.extend_from_slice(call.branch.as_str().as_bytes());
        out.push(outcome_to_u8(call.outcome));
    }
    out.push(u8::from(state.relaxed));
    out
}

fn encode_file(
    state: &CoreResumeState,
    session: &SessionId,
    branch: &BranchId,
    payload: &[u8],
) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&SNAPSHOT_FORMAT_VERSION.to_le_bytes());
    out.extend_from_slice(&SNAPSHOT_REDUCER_VERSION.to_le_bytes());
    put_u16(&mut out, session.as_str().len());
    out.extend_from_slice(session.as_str().as_bytes());
    put_u16(&mut out, branch.as_str().len());
    out.extend_from_slice(branch.as_str().as_bytes());
    out.extend_from_slice(&state.covered.get().to_le_bytes());
    out.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    out.extend_from_slice(payload);
    out.extend_from_slice(&fnv1a64(payload).to_le_bytes());
    out
}

/// File-backed snapshot store: `<dir>/snap-{covered:06}.snap` plus
/// `snap-{covered:06}.tmp` publication scratch. The store holds no ledger;
/// publication takes the session's shared ledger so old, new, and temp
/// allocations charge one budget.
#[derive(Debug)]
pub struct SnapshotStore {
    dir: PathBuf,
}

impl SnapshotStore {
    /// Opens (creating) the snapshot directory. Directory creation is
    /// safety-first and scanned into disk truth on the next refresh.
    pub fn open(dir: &Path) -> Result<Self, crate::writer::WriterError> {
        fs::create_dir_all(dir)?;
        crate::lock::sync_parent(dir)?;
        Ok(Self {
            dir: dir.to_path_buf(),
        })
    }

    fn snap_path(&self, covered: u64) -> PathBuf {
        self.dir.join(format!("snap-{covered:0NAME_WIDTH$}.snap"))
    }

    fn tmp_path(&self, covered: u64) -> PathBuf {
        self.dir.join(format!("snap-{covered:0NAME_WIDTH$}.tmp"))
    }

    /// Publishes `state` all-or-nothing: oversize payloads skip before any
    /// I/O; otherwise the scratch reservation precedes creation, the bytes
    /// are verified by read-back before the atomic rename, and failures
    /// discard the scratch and release the reservation. Once the new
    /// file is visible, quota settlement is deterministic and cannot
    /// turn a successful publication into an error.
    pub fn publish(
        &self,
        state: &CoreResumeState,
        session: &SessionId,
        branch: &BranchId,
        config: SnapshotConfig,
        ledger: &mut QuotaLedger,
    ) -> Result<PublishOutcome, crate::writer::WriterError> {
        let payload = encode_payload(state);
        let payload_len = u64::try_from(payload.len()).unwrap_or(u64::MAX);
        if payload_len > config.max_snapshot_bytes {
            return Ok(PublishOutcome::SkippedOversize { bytes: payload_len });
        }
        let bytes = encode_file(state, session, branch, &payload);
        let file_len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        let new_cost = accounted_len(file_len);
        let old_costs = self.snapshot_costs();
        ledger.reserve(new_cost)?;
        let tmp = self.tmp_path(state.covered.get());
        // A crashed publish leaves its deterministic scratch behind
        // (`create_new` fails on it), which would block every retry at
        // this covered sequence forever. The name is ours alone for
        // this call, so a pre-existing file is definitionally stale:
        // remove it before the reservation-protected create. The
        // accounted cost of that stale scratch must be returned to
        // the ledger so `usage.temp` does not overstate `total()`
        // until the next refresh — see `settle_publication`.
        let stale_tmp_cost = if tmp.exists() {
            let size = fs::metadata(&tmp).map(|m| m.len()).unwrap_or(0);
            fs::remove_file(&tmp).map_err(crate::writer::WriterError::Io)?;
            accounted_len(size)
        } else {
            0
        };
        let publish = self.publish_reserved(&tmp, &bytes, state.covered.get());
        match publish {
            Ok(()) => {
                // The destination may itself have existed: rename replaces
                // that old inode, so its old cost must be returned to the
                // ledger. Other snapshots are charged back only when their
                // unlink actually succeeds; a failed supersede remains on
                // disk and therefore remains charged.
                let destination = self.snap_path(state.covered.get());
                let replaced_destination_cost = old_costs.get(&destination).copied().unwrap_or(0);
                let removed_other_cost = self.supersede(state.covered.get());
                ledger.settle_publication(
                    new_cost,
                    replaced_destination_cost.saturating_add(removed_other_cost),
                    stale_tmp_cost,
                );
                Ok(PublishOutcome::Published {
                    covered: state.covered,
                })
            }
            Err(error) => {
                let _ = fs::remove_file(&tmp);
                ledger.release(new_cost);
                Err(error)
            }
        }
    }

    fn publish_reserved(
        &self,
        tmp: &Path,
        bytes: &[u8],
        covered: u64,
    ) -> Result<(), crate::writer::WriterError> {
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        // Verify by read-back before the rename: a torn scratch must never
        // become the latest snapshot.
        let mut back = Vec::new();
        use std::io::Seek;
        file.rewind()?;
        (&mut file)
            .take(bytes.len() as u64 + 1)
            .read_to_end(&mut back)?;
        if back != bytes {
            return Err(crate::writer::WriterError::Journal(
                crate::journal::JournalError::Corrupt("snapshot scratch failed verification"),
            ));
        }
        drop(file);
        fs::rename(tmp, self.snap_path(covered))?;
        crate::lock::sync_parent(tmp)?;
        Ok(())
    }

    fn snapshot_files(&self) -> impl Iterator<Item = PathBuf> + '_ {
        fs::read_dir(&self.dir)
            .into_iter()
            .flat_map(|entries| entries.flatten())
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("snap-") && name.ends_with(".snap"))
            })
    }

    fn snapshot_costs(&self) -> std::collections::BTreeMap<PathBuf, u64> {
        self.snapshot_files()
            .filter_map(|path| {
                fs::metadata(&path)
                    .ok()
                    .map(|metadata| (path, accounted_len(metadata.len())))
            })
            .collect()
    }

    /// Deletes superseded `.snap` files and returns the exact accounted
    /// cost removed from disk. Failed unlinks are deliberately not returned:
    /// their bytes remain present and must remain charged.
    fn supersede(&self, covered: u64) -> u64 {
        let keep = self.snap_path(covered);
        let mut removed = 0_u64;
        let entries = fs::read_dir(&self.dir);
        let entries = match entries {
            Ok(entries) => entries,
            Err(_) => return 0,
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path == keep {
                continue;
            }
            let name = entry.file_name();
            let name = name.to_str().unwrap_or("");
            // Superseded `.snap` files plus stale scratch from a killed
            // publish at an older covered sequence: deterministic names,
            // never a live file once this publish committed (its own tmp
            // was just renamed away).
            if name.starts_with("snap-") && (name.ends_with(".snap") || name.ends_with(".tmp")) {
                if let Ok(metadata) = fs::metadata(&path) {
                    if fs::remove_file(&path).is_ok() {
                        removed = removed.saturating_add(accounted_len(metadata.len()));
                    }
                }
            }
        }
        removed
    }

    /// Loads the latest snapshot, validating cap, magic, format, reducer,
    /// session, branch, covered cross-check, and checksum in order. Every
    /// defect — including I/O failures — returns `Ok(None)`: the snapshot
    /// is disposable, and the caller falls back to journal replay.
    pub fn load(
        &self,
        session: &SessionId,
        branch: &BranchId,
        config: SnapshotConfig,
    ) -> Result<Option<CoreResumeState>, crate::writer::WriterError> {
        let latest = match self.latest() {
            Some(latest) => latest,
            None => return Ok(None),
        };
        let bytes = match self.read_bounded(&latest.1, config) {
            Some(bytes) => bytes,
            None => return Ok(None),
        };
        Ok(self.decode(&bytes, session, branch, config, latest.0))
    }

    /// Highest-covered `.snap` file, ignoring unparseable names.
    fn latest(&self) -> Option<(u64, PathBuf)> {
        let entries = fs::read_dir(&self.dir).ok()?;
        let mut best: Option<(u64, PathBuf)> = None;
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = match name.to_str() {
                Some(name) => name,
                None => continue,
            };
            let covered = match name
                .strip_prefix("snap-")
                .and_then(|s| s.strip_suffix(".snap"))
            {
                Some(stem) => match stem.parse::<u64>() {
                    Ok(covered) => covered,
                    Err(_) => continue,
                },
                None => continue,
            };
            let replace = match &best {
                Some((top, _)) => covered > *top,
                None => true,
            };
            if replace {
                best = Some((covered, entry.path()));
            }
        }
        best
    }

    /// Reads at most cap + header bound bytes; oversize or unreadable →
    /// `None` without further reads.
    fn read_bounded(&self, path: &Path, config: SnapshotConfig) -> Option<Vec<u8>> {
        let limit = config
            .max_snapshot_bytes
            .saturating_add(MAX_SNAPSHOT_HEADER_BYTES)
            .saturating_add(1);
        let file = fs::File::open(path).ok()?;
        let mut bytes = Vec::new();
        file.take(limit).read_to_end(&mut bytes).ok()?;
        if bytes.len() as u64 >= limit {
            return None;
        }
        Some(bytes)
    }

    #[allow(clippy::too_many_arguments)]
    fn decode(
        &self,
        bytes: &[u8],
        session: &SessionId,
        branch: &BranchId,
        config: SnapshotConfig,
        file_covered: u64,
    ) -> Option<CoreResumeState> {
        let mut input = bytes;
        let magic = take_bytes(&mut input, MAGIC.len())?;
        if magic != MAGIC {
            return None;
        }
        let format = take_bytes(&mut input, 4)?;
        if u32::from_le_bytes([format[0], format[1], format[2], format[3]])
            != SNAPSHOT_FORMAT_VERSION
        {
            return None;
        }
        let reducer = take_bytes(&mut input, 4)?;
        if u32::from_le_bytes([reducer[0], reducer[1], reducer[2], reducer[3]])
            != SNAPSHOT_REDUCER_VERSION
        {
            return None;
        }
        let session_len = take_u16(&mut input)?;
        let file_session = take_bytes(&mut input, session_len)?;
        if file_session != session.as_str().as_bytes() {
            return None;
        }
        let branch_len = take_u16(&mut input)?;
        let file_branch = take_bytes(&mut input, branch_len)?;
        if file_branch != branch.as_str().as_bytes() {
            return None;
        }
        let covered_raw = take_bytes(&mut input, 8)?;
        let covered = u64::from_le_bytes([
            covered_raw[0],
            covered_raw[1],
            covered_raw[2],
            covered_raw[3],
            covered_raw[4],
            covered_raw[5],
            covered_raw[6],
            covered_raw[7],
        ]);
        if covered != file_covered {
            return None;
        }
        let payload_len_raw = take_bytes(&mut input, 8)?;
        let payload_len = u64::from_le_bytes([
            payload_len_raw[0],
            payload_len_raw[1],
            payload_len_raw[2],
            payload_len_raw[3],
            payload_len_raw[4],
            payload_len_raw[5],
            payload_len_raw[6],
            payload_len_raw[7],
        ]);
        if payload_len > config.max_snapshot_bytes {
            return None;
        }
        let payload_len = usize::try_from(payload_len).ok()?;
        let payload = take_bytes(&mut input, payload_len)?;
        let checksum_raw = take_bytes(&mut input, 8)?;
        if !input.is_empty() {
            return None;
        }
        let checksum = u64::from_le_bytes([
            checksum_raw[0],
            checksum_raw[1],
            checksum_raw[2],
            checksum_raw[3],
            checksum_raw[4],
            checksum_raw[5],
            checksum_raw[6],
            checksum_raw[7],
        ]);
        if checksum != fnv1a64(payload) {
            return None;
        }
        let covered_seq = Sequence::new(covered).ok()?;
        let mut payload_input = payload;
        let count_raw = take_bytes(&mut payload_input, 4)?;
        let count = u32::from_le_bytes([count_raw[0], count_raw[1], count_raw[2], count_raw[3]]);
        let mut calls = Vec::new();
        for _ in 0..count {
            let id_len = take_u16(&mut payload_input)?;
            let id_raw = take_bytes(&mut payload_input, id_len)?;
            let id_str = std::str::from_utf8(id_raw).ok()?;
            let branch_len = take_u16(&mut payload_input)?;
            let branch_raw = take_bytes(&mut payload_input, branch_len)?;
            let branch_str = std::str::from_utf8(branch_raw).ok()?;
            let outcome_raw = take_bytes(&mut payload_input, 1)?;
            calls.push(SnapshotCall {
                id: CallId::new(id_str).ok()?,
                branch: BranchId::new(branch_str).ok()?,
                outcome: u8_to_outcome(outcome_raw[0])?,
            });
        }
        let relaxed_raw = take_bytes(&mut payload_input, 1)?;
        if !payload_input.is_empty() {
            return None;
        }
        Some(CoreResumeState {
            covered: covered_seq,
            calls,
            relaxed: relaxed_raw[0] != 0,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot_call(id: &str) -> SnapshotCall {
        SnapshotCall {
            id: crate::CallId::new(id).expect("call id"),
            branch: crate::BranchId::new("b").expect("branch"),
            outcome: crate::segments::CallOutcome::Settled,
        }
    }

    #[test]
    fn encode_payload_writes_the_exact_call_count() {
        let state = CoreResumeState {
            covered: crate::Sequence::FIRST,
            calls: vec![
                snapshot_call("c-1"),
                snapshot_call("c-2"),
                snapshot_call("c-3"),
            ],
            relaxed: false,
        };
        let bytes = encode_payload(&state);
        assert_eq!(
            &bytes[..4],
            &3u32.to_le_bytes(),
            "the count field is exactly the call count, never wrapped"
        );
    }
}
