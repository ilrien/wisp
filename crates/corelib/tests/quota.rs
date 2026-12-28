//! Quota accounting counts crash leftovers and refuses before overshoot.
use corelib::journal::{JournalError, ReplayItem};
use corelib::quota::{accounted_len, CategoryUsage, QuotaConfig, QuotaLedger};
use corelib::segments::{LockedSegmentWriter, SegmentConfig};
use corelib::writer::{WriteMode, WriterError};
use corelib::{
    encode_envelope, BranchId, CallId, EventEnvelope, EventKind, SchemaVersion, Sequence, SessionId,
};

fn session() -> SessionId {
    SessionId::new("s-quota").unwrap()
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

fn root(name: &str) -> std::path::PathBuf {
    let root = std::env::temp_dir().join(format!(
        "eve11-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn seg_config() -> SegmentConfig {
    SegmentConfig {
        max_segment_bytes: 300,
    }
}

#[test]
fn overhead_rule_is_deterministic() {
    assert_eq!(accounted_len(0), 256);
    assert_eq!(accounted_len(1), 4352);
    assert_eq!(accounted_len(4096), 4352);
    assert_eq!(accounted_len(4097), 8448);
}

#[test]
fn ledger_reserve_release_is_exact() {
    let dir = root("ledger");
    let config = QuotaConfig { budget_bytes: 5000 };
    let mut ledger = QuotaLedger::scan(config, &dir).unwrap();
    assert_eq!(ledger.total(), 0);
    assert_eq!(ledger.available(), 5000);
    ledger.reserve(5000).unwrap();
    assert_eq!(ledger.available(), 0);
    let err = ledger.reserve(1).unwrap_err();
    assert!(
        matches!(
            err,
            WriterError::QuotaExceeded {
                requested: 1,
                available: 0
            }
        ),
        "unexpected error: {err}"
    );
    ledger.release(5000);
    assert_eq!(ledger.available(), 5000);
}

/// The reservation protocol closes with: "Outstanding reservations
/// count toward the budget until settled or released, so concurrent
/// admissions cannot overshoot through interleaving."
///
/// That can only hold if settling one admission's reservation — which
/// re-reads disk truth first — releases *only its own* and leaves
/// every other live one counting. Nothing tests it. The writer
/// serializes admissions, so every existing fixture settles with no
/// other reservation outstanding, and the refactor that looks
/// correct — `refresh` re-deriving `reserved` from disk, matching
/// "reservations evaporate on crash" — would silently drop a live
/// reservation and hand the freed bytes to the next admission, which
/// is precisely the overshoot the sentence denies.
///
/// The refusals carry the reduced availability, so the reason an
/// admission was turned away is legible rather than a bare code: the
/// budget was 5000, the two live admissions held 4500 of it, and the
/// third was refused against the 500 that was actually left.
#[test]
fn an_outstanding_reservation_survives_another_admissions_settle() {
    let dir = root("interleave");
    let config = QuotaConfig { budget_bytes: 5000 };
    let mut ledger = QuotaLedger::scan(config, &dir).unwrap();

    // Two admissions reserve and are both still running: 2000 + 2500.
    ledger.reserve(2000).expect("A reserves 2000");
    ledger.reserve(2500).expect("B reserves 2500");
    assert_eq!(ledger.available(), 500, "both live reservations count");

    // A third is refused, and refused *against what is actually
    // left*, not against the whole budget.
    let err = ledger.reserve(3000).unwrap_err();
    assert!(
        matches!(
            err,
            WriterError::QuotaExceeded {
                requested: 3000,
                available: 500
            }
        ),
        "C is turned away against the remaining budget, not the whole one: {err}"
    );
    assert!(
        ledger.total() <= config.budget_bytes,
        "no interleaving ever took the ledger past its budget: {}",
        ledger.total()
    );

    // A settles. Its I/O is on disk, so this re-reads the root — and
    // B's reservation is still outstanding, so nothing comes free.
    ledger.settle(2000).expect("A settles");
    assert_eq!(ledger.available(), 2500, "A's settle freed only A's bytes");

    // C is still refused after A finished: A settling is not a new
    // budget, and B never gave up its 2500.
    let err = ledger.reserve(3000).unwrap_err();
    assert!(
        matches!(
            err,
            WriterError::QuotaExceeded {
                requested: 3000,
                available: 2500
            }
        ),
        "B's live reservation still holds the rest: {err}"
    );

    // B releases without I/O (a rejected or failed admission). C is
    // then admitted — the cap is a budget, not a queue, and a refused
    // admission is never remembered as one.
    ledger.release(2500);
    assert_eq!(ledger.available(), 5000, "the released bytes are all back");
    ledger
        .reserve(4000)
        .expect("C is admitted once the budget frees");
    assert_eq!(ledger.available(), 1000);
    let err = ledger.reserve(1001).unwrap_err();
    assert!(
        matches!(
            err,
            WriterError::QuotaExceeded {
                requested: 1001,
                available: 1000
            }
        ),
        "with C outstanding the budget really is gone: {err}"
    );

    // Everything is accounted out exactly: no leak, no shortfall.
    ledger.release(4000);
    ledger.settle(2000).expect("a repeated settle is harmless");
    assert_eq!(ledger.available(), 5000, "every reserved byte comes back");
    assert_eq!(ledger.total(), 0, "nothing is left reserved or counted");
}

#[test]
fn restart_accounting_includes_crash_leftovers() {
    let dir = root("leftovers");
    let set_dir = dir.join("set.segments");
    let quota = QuotaConfig {
        budget_bytes: 1 << 20,
    };
    let (mut writer, _) = LockedSegmentWriter::create_or_recover_with_quota(
        &set_dir,
        session(),
        WriteMode::Strict,
        seg_config(),
        quota,
    )
    .unwrap();
    writer.append(&raw(1)).unwrap();
    writer.append(&raw(2)).unwrap();
    let clean_total = writer.quota_total();
    drop(writer);

    // Crash leftovers: an orphaned temp file and an orphan recovery sidecar.
    std::fs::write(dir.join("crash.tmp"), vec![9; 100]).unwrap();
    std::fs::write(set_dir.join("seg-000009.recovery"), vec![8; 32]).unwrap();

    let (writer, _) = LockedSegmentWriter::create_or_recover_with_quota(
        &set_dir,
        session(),
        WriteMode::Strict,
        seg_config(),
        quota,
    )
    .unwrap();
    assert_eq!(writer.quota_usage().temp, accounted_len(100));
    assert_eq!(writer.quota_usage().recovery, accounted_len(32));
    assert_eq!(
        writer.quota_total(),
        clean_total + accounted_len(100) + accounted_len(32)
    );
    // History survived the restart untouched.
    assert_eq!(writer.high_water().map(|s| s.get()), Some(2));
}

#[test]
fn rejects_allocations_before_budget_exceeded() {
    let dir = root("reject");
    let set_dir = dir.join("set.segments");
    // Creation costs a header plus the lock file; the budget ends exactly
    // there, so the very first frame is refused before anything is written.
    // The reservation is the 4 KiB-rounded worst case, not the bare frame.
    let creation = accounted_len(256) + accounted_len(64);
    let quota = QuotaConfig {
        budget_bytes: creation,
    };
    let (mut writer, _) = LockedSegmentWriter::create_or_recover_with_quota(
        &set_dir,
        session(),
        WriteMode::Strict,
        seg_config(),
        quota,
    )
    .unwrap();
    assert_eq!(writer.quota_available(), 0);

    let files_before = std::fs::read_dir(&set_dir).unwrap().count();
    let err = writer.append(&raw(1)).unwrap_err();
    assert!(
        matches!(
            err,
            WriterError::QuotaExceeded {
                requested: 4096,
                available: 0
            }
        ),
        "unexpected error: {err}"
    );
    // The refusal left no files, segments, or reservations behind.
    assert_eq!(std::fs::read_dir(&set_dir).unwrap().count(), files_before);
    assert_eq!(writer.summaries().len(), 1);
    assert_eq!(writer.high_water(), None);
    assert_eq!(writer.quota_available(), 0);
    // Past exhaustion the session stays readable (empty history replays clean).
    let mut seqs = Vec::new();
    writer
        .replay(|item| {
            if let corelib::journal::ReplayItem::Record(record) = item {
                seqs.push(record.event().sequence.get());
            }
            true
        })
        .unwrap();
    assert!(seqs.is_empty());
}

/// Exhaustion must never cost an operator the history they already had.
/// The refusal path is only ever exercised against an *empty* session in
/// `rejects_allocations_before_budget_exceeded` — the budget is spent on
/// creation, so `high_water` is `None` and there is nothing to lose. This
/// fixture fills the budget *after* a session has durable history, which
/// is the case the claim is really about: a session that ran out of room
/// still replays its transcript, still reports its durable high-water, and
/// still shows its summaries, so the owner can export what was written.
/// A regression that made replay respect the budget, or collapsed
/// `high_water` on exhaustion, would be invisible without it.
#[test]
fn an_exhausted_session_still_replays_the_history_it_had() {
    let dir = root("exhausted-readable");
    let set_dir = dir.join("set.segments");
    let (mut writer, _) = LockedSegmentWriter::create_or_recover_with_quota(
        &set_dir,
        session(),
        WriteMode::Strict,
        seg_config(),
        QuotaConfig {
            budget_bytes: 1 << 20,
        },
    )
    .unwrap();
    // Two acknowledged turns, so there is real history to lose.
    for seq in 1..=2 {
        writer
            .append(&raw(seq))
            .expect("the early appends are admitted");
    }
    assert_eq!(writer.high_water().map(|s| s.get()), Some(2));
    let summaries_before = writer.summaries().len();
    assert!(summaries_before > 0, "the session has something to show");

    // Now shrink the budget under it, which is the documented owner action
    // for regaining control, and let the next append hit the ceiling. The
    // budget lives in host configuration, not in the journal, so this is a
    // reopen with a smaller ceiling over the same durable history.
    let admitted = writer.quota_total();
    drop(writer);
    let (mut writer, _) = LockedSegmentWriter::create_or_recover_with_quota(
        &set_dir,
        session(),
        WriteMode::Strict,
        seg_config(),
        QuotaConfig {
            budget_bytes: admitted,
        },
    )
    .unwrap();
    assert_eq!(
        writer.quota_available(),
        0,
        "the budget now covers exactly what is already written"
    );
    let files_before = std::fs::read_dir(&set_dir).unwrap().count();
    let err = writer
        .append(&raw(3))
        .expect_err("an append past the budget is refused, not admitted");
    assert!(
        matches!(err, WriterError::QuotaExceeded { .. }),
        "the refusal is typed: {err}"
    );
    assert_eq!(
        std::fs::read_dir(&set_dir).unwrap().count(),
        files_before,
        "the refusal left no file, segment, or empty segment behind"
    );

    // The whole point: the transcript is still there, intact and in order.
    let mut seqs = Vec::new();
    writer
        .replay(|item| {
            if let corelib::journal::ReplayItem::Record(record) = item {
                seqs.push(record.event().sequence.get());
            }
            true
        })
        .expect(
            "an exhausted session still replays: the budget is an admission rule, not a read rule",
        );
    assert_eq!(
        seqs,
        vec![1, 2],
        "every acknowledged record is still readable, in order"
    );
    assert_eq!(
        writer.high_water().map(|s| s.get()),
        Some(2),
        "the durable high-water survives exhaustion: the refused append was never a fact"
    );
    assert_eq!(
        writer.summaries().len(),
        summaries_before,
        "summaries keep working past exhaustion"
    );
}

#[test]
fn rollover_needing_a_new_file_is_refused_without_side_effects() {
    let dir = root("rollover-quota");
    let set_dir = dir.join("set.segments");
    let frame_need = raw(1).len() as u64 + 4;
    let creation = accounted_len(256) + accounted_len(64);
    // One frame fits; the rollover a second frame would trigger does not.
    let quota = QuotaConfig {
        budget_bytes: creation + frame_need + 4000,
    };
    let (mut writer, _) = LockedSegmentWriter::create_or_recover_with_quota(
        &set_dir,
        session(),
        WriteMode::Strict,
        seg_config(),
        quota,
    )
    .unwrap();
    writer.append(&raw(1)).unwrap();
    let files_before: Vec<_> = std::fs::read_dir(&set_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    let err = writer.append(&raw(2)).unwrap_err();
    assert!(
        matches!(err, WriterError::QuotaExceeded { .. }),
        "unexpected error: {err}"
    );
    let files_after: Vec<_> = std::fs::read_dir(&set_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(files_before, files_after);
    assert_eq!(writer.summaries().len(), 1);
}

#[test]
fn growth_across_block_boundary_never_exceeds_budget() {
    let dir = root("boundary");
    let set_dir = dir.join("set.segments");
    let creation = accounted_len(256) + accounted_len(64);
    // Room for creation, one 4 KiB block of growth, and a 2000-byte slack:
    // the second block crossing must refuse instead of overshooting.
    let quota = QuotaConfig {
        budget_bytes: creation + 4096 + 2000,
    };
    let no_roll = SegmentConfig {
        max_segment_bytes: u64::MAX,
    };
    let (mut writer, _) = LockedSegmentWriter::create_or_recover_with_quota(
        &set_dir,
        session(),
        WriteMode::Strict,
        no_roll,
        quota,
    )
    .unwrap();
    let mut admitted = 0u64;
    for seq in 1..=100u64 {
        match writer.append(&raw(seq)) {
            Ok(_) => {
                admitted += 1;
                assert!(
                    writer.quota_total() <= quota.budget_bytes,
                    "budget exceeded after {admitted} appends"
                );
            }
            Err(WriterError::QuotaExceeded { .. }) => break,
            Err(other) => panic!("unexpected error: {other}"),
        }
    }
    // One block crossing fits in budget; the next reservation (a full
    // block) does not, so admissions stop with history dense and intact.
    assert!(admitted >= 1, "no admission fit the budget");
    assert!(writer.quota_total() <= quota.budget_bytes);
    let mut seqs = Vec::new();
    writer
        .replay(|item| {
            if let corelib::journal::ReplayItem::Record(record) = item {
                seqs.push(record.event().sequence.get());
            }
            true
        })
        .unwrap();
    assert_eq!(seqs, (1..=admitted).collect::<Vec<_>>());
}

#[test]
fn session_state_scratch_is_counted_as_temp_not_foreign() {
    let dir = root("state-scratch");
    let set_dir = dir.join("set.segments");
    std::fs::create_dir_all(&set_dir).unwrap();
    let scratch = dir.join(".session.cache.tmp.123.0");
    std::fs::write(&scratch, vec![7; 32]).unwrap();
    let ledger = QuotaLedger::scan(
        QuotaConfig {
            budget_bytes: 1 << 20,
        },
        &dir,
    )
    .expect("state scratch is recoverable");
    assert_eq!(ledger.usage().temp, accounted_len(32));
}

/// Image assets live under `<root>/assets/` with caller-chosen names,
/// so the ledger accounts them by place, not by leaf: a stored image
/// must reopen the session, charge to `assets`, and never read as a
/// foreign file. A file anywhere else with the same name is still
/// foreign, and a nested tree under `assets` is not the sanctioned
/// place either.
#[test]
fn image_assets_are_accounted_by_place_and_reopen() {
    let dir = root("assets");
    let set_dir = dir.join("set.segments");
    let quota = QuotaConfig {
        budget_bytes: 1 << 20,
    };
    let (writer, _) = LockedSegmentWriter::create_or_recover_with_quota(
        &set_dir,
        session(),
        WriteMode::Strict,
        seg_config(),
        quota,
    )
    .unwrap();
    drop(writer);
    let assets = dir.join("assets");
    std::fs::create_dir_all(&assets).unwrap();
    std::fs::write(assets.join("image.png"), vec![9; 100]).unwrap();
    std::fs::write(assets.join("photo-2.png"), vec![9; 10]).unwrap();
    let ledger = QuotaLedger::scan(quota, &dir).expect("assets are accounted, not foreign");
    assert_eq!(
        ledger.usage().assets,
        accounted_len(100) + accounted_len(10)
    );
    // The session reopens with its assets in place.
    let (writer, _) = LockedSegmentWriter::create_or_recover_with_quota(
        &set_dir,
        session(),
        WriteMode::Strict,
        seg_config(),
        quota,
    )
    .expect("a session with assets reopens");
    drop(writer);
    // A nested tree under assets is not the sanctioned place.
    let nested = assets.join("sub");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::write(nested.join("deep.png"), vec![9; 4]).unwrap();
    assert!(
        QuotaLedger::scan(quota, &dir).is_err(),
        "nested asset tree is foreign"
    );
    std::fs::remove_dir_all(&nested).unwrap();
    // The same leaf outside assets is still foreign.
    std::fs::write(dir.join("image.png"), vec![9; 4]).unwrap();
    let err = QuotaLedger::scan(quota, &dir).unwrap_err();
    assert!(
        err.to_string().contains("foreign file in session root"),
        "unexpected: {err}"
    );
}

/// The default `.wisp-chat` session root holds the project's own
/// resource directories beside the journal. A scanned `.wisp-chat`
/// root therefore leaves its top-level `agents`, `memory`, and `skills`
/// directories to their own stores, while any other root name and any
/// foreign file outside those directories still refuses the open.
#[test]
fn default_wisp_chat_project_resources_share_the_root_without_refusing_the_scan() {
    let dir = root("project-resources");
    let session_root = dir.join(".wisp-chat");
    std::fs::create_dir_all(session_root.join("agents")).unwrap();
    std::fs::write(session_root.join("agents").join("reviewer.md"), b"brief").unwrap();
    std::fs::create_dir_all(session_root.join("memory")).unwrap();
    std::fs::write(
        session_root.join("memory").join("facts.log"),
        b"{\"seq\":1,\"op\":\"add\",\"fact\":\"f\"}\n",
    )
    .unwrap();
    std::fs::create_dir_all(session_root.join("skills").join("hello")).unwrap();
    std::fs::write(
        session_root.join("skills").join("hello").join("SKILL.md"),
        b"---\nname: hello\n---\n",
    )
    .unwrap();
    std::fs::write(session_root.join("seg-000001.wispj"), &[1u8; 32]).unwrap();

    let ledger = QuotaLedger::scan(
        QuotaConfig {
            budget_bytes: 1 << 20,
        },
        &session_root,
    )
    .expect("project resources in the default root are not foreign session files");
    assert_eq!(
        ledger.usage().segments,
        accounted_len(32),
        "the journal is still accounted and the project resources are left to their own stores"
    );

    std::fs::write(session_root.join("notes.txt"), b"stranger").unwrap();
    let refused = QuotaLedger::scan(
        QuotaConfig {
            budget_bytes: 1 << 20,
        },
        &session_root,
    )
    .expect_err("a foreign file outside the project resource dirs still refuses");
    assert!(
        format!("{refused:?}").contains("foreign file in session root"),
        "{refused:?}"
    );
    std::fs::remove_file(session_root.join("notes.txt")).unwrap();

    let other = dir.join("session");
    std::fs::create_dir_all(other.join("agents")).unwrap();
    std::fs::write(other.join("agents").join("reviewer.md"), b"brief").unwrap();
    let other_refused = QuotaLedger::scan(
        QuotaConfig {
            budget_bytes: 1 << 20,
        },
        &other,
    )
    .expect_err("the carve-out belongs only to the default .wisp-chat root");
    assert!(
        format!("{other_refused:?}").contains("foreign file in session root"),
        "{other_refused:?}"
    );
}

#[test]
fn foreign_file_refuses_open() {
    let dir = root("foreign");
    let set_dir = dir.join("set.segments");
    let quota = QuotaConfig {
        budget_bytes: 1 << 20,
    };
    let (writer, _) = LockedSegmentWriter::create_or_recover_with_quota(
        &set_dir,
        session(),
        WriteMode::Strict,
        seg_config(),
        quota,
    )
    .unwrap();
    drop(writer);
    std::fs::write(dir.join("notes.txt"), b"stranger").unwrap();
    let err = LockedSegmentWriter::create_or_recover_with_quota(
        &set_dir,
        session(),
        WriteMode::Strict,
        seg_config(),
        quota,
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            WriterError::Journal(JournalError::Corrupt("foreign file in session root"))
        ),
        "unexpected error: {err}"
    );
}

/// The session-root scan classifies every file into one of six named
/// categories, and the classification table had no fixture at all: no test
/// anywhere asserted a per-category total. Every existing quota test writes
/// segments and a lock, so two categories went entirely unexercised and the
/// rest were only ever seen in aggregate.
///
/// The table matters because the categories are reported separately. A
/// classifier charging a recovery sidecar to `temp` instead of `recovery`
/// would leave every total looking plausible while a caller reading
/// `usage().snapshots` to decide whether a publication fits was reading the
/// wrong number. Nothing about the aggregate would be wrong, so only
/// per-category assertions catch it.
///
/// The classifier is an ordered chain and the *first* matching arm wins,
/// which is not visible from the name alone. `snap-000009.tmp` matches both
/// the `snap-` prefix and the `.tmp` suffix, and the `.tmp` arm comes
/// first — so snapshot scratch charges to **temp**, not `snapshots`.
/// That is load-bearing (a crashed publish's leftover is swept and
/// retried, never kept as a snapshot that blocks its own retry), and
/// reordering the arms would move a file between buckets with no other
/// visible effect. Pinning each name to its bucket is what makes such a
/// reorder loud.
///
/// Each class is asserted by name against a scan of an empty root, so no
/// assertion can be satisfied by a neighbouring class's accounting.
#[test]
fn the_session_root_scan_charges_each_file_class_to_its_own_category() {
    let dir = root("categories");
    let ledger = QuotaLedger::scan(
        QuotaConfig {
            budget_bytes: u64::MAX,
        },
        &dir,
    )
    .unwrap();
    // `CategoryUsage::total` is private, so the whole-root figure is
    // reconstructed from the seven public fields. Summing them is also the
    // point: it makes any category that is charged twice, or not at all,
    // visible against the per-file costs below.
    let sum = |usage: CategoryUsage| {
        usage.segments
            + usage.recovery
            + usage.locks
            + usage.snapshots
            + usage.temp
            + usage.caches
            + usage.inbox
    };
    let usage = ledger.usage();
    assert_eq!(sum(usage), 0, "an empty session root is charged nothing");

    // One file per documented class, each of a distinct size so a
    // mis-charged class cannot accidentally produce the right number.
    let files: [(&str, &[u8]); 9] = [
        ("seg-000001.wispj", &[7u8; 11]),
        ("session.wispj.recovery", &[8u8; 23]),
        ("session.wispj.lock", &[9u8; 37]),
        ("snap-000009.snap", &[10u8; 53]),
        ("snap-000009.tmp", &[11u8; 71]),
        (".session.cache.tmp.123.4", &[12u8; 97]),
        // A `.tmp` that does *not* start with snap-. This is the only file
        // that reaches the `.tmp` arm at all, and without it that arm is
        // dead code as far as any test is concerned.
        ("rollover.tmp", &[13u8; 113]),
        // The steer inbox: a supervisor's channel into a running
        // session. It is core-managed and durable, so it has a category
        // of its own rather than borrowing `caches`.
        (corelib::inbox::INBOX_FILE, &[14u8; 127]),
        // The command inbox: the same reasoning, one channel over. A
        // swept command inbox is a lost command, so it is not a cache
        // either.
        (corelib::inbox::COMMAND_FILE, &[15u8; 131]),
    ];
    for (name, bytes) in files {
        std::fs::write(dir.join(name), bytes).expect("fixture file written");
    }

    let rescanned = QuotaLedger::scan(
        QuotaConfig {
            budget_bytes: u64::MAX,
        },
        &dir,
    )
    .expect("the root still scans");
    let after = rescanned.usage();
    let cost = |len: u64| accounted_len(len);

    assert_eq!(
        after.segments,
        usage.segments + cost(11),
        "a segment charges to segments"
    );
    assert_eq!(
        after.recovery,
        usage.recovery + cost(23),
        "a recovery sidecar charges to recovery, not to temp or segments"
    );
    assert_eq!(
        after.locks,
        usage.locks + cost(37),
        "a lock file charges to locks, its own category"
    );
    assert_eq!(
        after.snapshots,
        usage.snapshots + cost(53),
        "a published snapshot charges to snapshots; snapshot scratch no \
         longer does, because the classifier tests the .tmp suffix before \
         the snap- prefix and the first matching arm wins"
    );
    assert_eq!(
        after.temp,
        usage.temp + cost(71) + cost(97) + cost(113),
        "snapshot scratch charges to temp alongside session-state scratch \
         and a plain .tmp"
    );
    assert_eq!(
        after.caches, usage.caches,
        "and nothing here is a cache: .cache is its own class, keyed on the \
         suffix, and neither scratch kind is one"
    );
    assert_eq!(
        after.inbox,
        usage.inbox + cost(127) + cost(131),
        "the steer inbox and the command inbox charge to inbox, their own \
         category: they are durable, and a swept inbox is a lost instruction \
         and a swept command inbox is a lost command"
    );
    assert_eq!(
        sum(after),
        sum(usage)
            + cost(11)
            + cost(23)
            + cost(37)
            + cost(53)
            + cost(71)
            + cost(97)
            + cost(113)
            + cost(127)
            + cost(131),
        "the categories account for the whole root and nothing is double \
         counted or dropped"
    );
}

/// "Opening a session scans the whole root and classifies every file"
/// reads like a flat scan over the listed categories, and neither of the
/// two things the scan actually does to a tree is in the document: it
/// recurses into subdirectories, it stops at a fixed depth, and it
/// refuses the whole open on a symlink it finds anywhere.
///
/// The symlink refusal is the load-bearing one. A symlink in a session
/// root is a file whose bytes live somewhere the scan cannot see, so
/// classifying it would charge the session for content it does not own
/// — and a symlink named like a segment would be the worst case, because
/// the classifier would charge it to `segments` as though it were real.
/// Refusing the open is the fail-closed answer, and it is a property of
/// the *scan*, not of any single category, so the per-category fixtures
/// could not have covered it.
///
/// The depth cap is the availability cliff beside it. A root nested
/// deeper than the cap fails to open at all, which means a runaway
/// directory tree is a denial of service rather than a larger bill. Both
/// boundaries are asserted here: the last depth that scans, and the first
/// that refuses.
#[test]
fn the_session_root_scan_refuses_what_it_cannot_account_for() {
    let dir = root("walk");
    std::fs::write(dir.join("seg-000001.wispj"), &[1u8; 64]).expect("a segment");
    let scan = || {
        QuotaLedger::scan(
            QuotaConfig {
                budget_bytes: u64::MAX,
            },
            &dir,
        )
        .map(|ledger| ledger.usage())
        .map_err(|error| format!("{error:?}"))
    };
    assert!(scan().is_ok(), "a flat root scans");

    // A symlink is refused wherever it appears, and the name is chosen to
    // be one the classifier would otherwise charge. A symlink that
    // followed through would make this root look like it owned a segment.
    // The target lives outside the root: a link pointing at a file inside
    // it would leave an unrecognised name behind, and the refusal would no
    // longer be attributable to the symlink.
    let outside = std::env::temp_dir().join(format!("eve11-outside-{}", std::process::id()));
    std::fs::create_dir_all(&outside).expect("outside directory");
    let target = outside.join("elsewhere.bin");
    std::fs::write(&target, &[2u8; 64]).expect("the link target");
    std::os::unix::fs::symlink(&target, dir.join("seg-000002.wispj")).expect("symlink created");
    let err = scan().expect_err("a symlink in the session root refuses the open");
    assert!(
        err.contains("foreign file in session root"),
        "and it is refused as a foreign file, not silently charged: {err}"
    );
    std::fs::remove_file(dir.join("seg-000002.wispj")).expect("symlink removed");
    assert!(scan().is_ok(), "and removing it restores the scan");

    // The depth cap. The walk refuses *past* the cap, so the deepest
    // scannable directory is the cap itself.
    let nest = |levels: usize| {
        let nested = dir.join("deep");
        let _ = std::fs::remove_dir_all(&nested);
        let mut path = nested.clone();
        for level in 0..levels {
            path = path.join(format!("d{level}"));
        }
        std::fs::create_dir_all(&path).expect("nested directories");
        // A recognised class name: an unrecognised one would make every
        // depth fail for the wrong reason and the search would never
        // find a depth that scans.
        std::fs::write(path.join("snap-000001.snap"), &[3u8; 32]).expect("a nested file");
        nested
    };

    // The cap is private, so the boundary is found rather than assumed:
    // walk up from a depth that is known to be too deep until the scan
    // starts succeeding. A hardcoded number here would be a constant
    // copied out of the source, which is exactly what this loop avoids.
    let mut deepest = 64usize;
    loop {
        nest(deepest);
        if scan().is_ok() {
            break;
        }
        assert!(
            deepest > 1,
            "the walk refuses every depth down to 1, which is not a cap"
        );
        deepest -= 1;
    }

    // One level short of the cap scans, including a file inside it.
    nest(deepest - 1);
    let usage = scan().expect("a tree within the cap scans");
    assert_eq!(
        usage.snapshots,
        accounted_len(32),
        "and the nested file is charged to its own class, so the walk \
         really recurses rather than skipping subdirectories"
    );

    // Past the cap, the open fails. The charge is not merely clamped:
    // a session whose tree is too deep cannot be opened at all.
    nest(deepest + 1);
    let err = scan().expect_err("a tree past the cap refuses the open");
    assert!(
        err.contains("session root too deep"),
        "and it refuses for the documented reason: {err}"
    );
    let _ = std::fs::remove_dir_all(dir.join("deep"));
    let _ = std::fs::remove_dir_all(&outside);
}

/// "One finite budget per session" leaves it ambiguous whether zero is a
/// budget or a mistake, and the design document never says. It is a
/// budget: `QuotaConfig`'s own documentation calls zero a legal
/// read-only session, and the only fixture in the suite that passes
/// `budget_bytes: 0` does so incidentally, in a test about orphan
/// reconciliation.
///
/// The property that matters is the one the exhaustion section states for
/// any session that ran out — "the budget is an admission rule, never a
/// read rule, so an owner can always export what was written". At zero
/// that promise is at its sharpest, because zero is not a budget a session
/// *ran out of*; it is one it was opened with. A session that already has
/// acknowledged history and is then reopened at zero must still open, and
/// still answer every read, or shrinking a quota to nothing would destroy
/// the ability to export the very data the owner wants out.
///
/// The other half is that zero is genuinely read-*only*: every admission
/// is refused with the typed refusal rather than by accident, and the
/// refusal leaves nothing behind.
#[test]
fn a_zero_budget_is_a_read_only_session_not_a_broken_one() {
    let dir = root("zero");
    let set_dir = dir.join("set.segments");
    // Build real history under a normal budget.
    let (mut writer, _) = LockedSegmentWriter::create_or_recover_with_quota(
        &set_dir,
        session(),
        WriteMode::Strict,
        seg_config(),
        QuotaConfig {
            budget_bytes: 1 << 20,
        },
    )
    .unwrap();
    for seq in 1..=2u64 {
        writer.append(&raw(seq)).expect("the session takes writes");
    }
    let acknowledged = writer.high_water().map(|sequence| sequence.get());
    assert_eq!(acknowledged, Some(2), "two records are durable");
    drop(writer);

    // Reopen the same session at zero. The budget is admission-only, so
    // this must succeed: refusing here would strand the history.
    let (mut starved, _) = LockedSegmentWriter::create_or_recover_with_quota(
        &set_dir,
        session(),
        WriteMode::Strict,
        seg_config(),
        QuotaConfig { budget_bytes: 0 },
    )
    .expect("a session with history still opens at a zero budget");

    // Every read still answers.
    assert_eq!(
        starved.high_water().map(|sequence| sequence.get()),
        acknowledged,
        "the durable high-water is still reported"
    );
    assert!(
        !starved.summaries().is_empty(),
        "and the segment index is still built"
    );
    let mut replayed = Vec::new();
    starved
        .replay(|item| {
            if let ReplayItem::Record(record) = item {
                replayed.push(record.event().sequence.get());
            }
            true
        })
        .expect("replay works: a zero budget is an admission rule, never a read rule");
    assert_eq!(
        replayed,
        vec![1, 2],
        "and the whole history is still exportable at a budget of zero"
    );

    // And it really is read-only: every admission is refused, typed.
    let before: Vec<String> = std::fs::read_dir(&set_dir)
        .expect("readable")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    let err = starved
        .admit_call(
            CallId::new("c-starved").expect("call id"),
            BranchId::new("b").expect("branch id"),
            128,
            corelib::segments::AdmissionConfig {
                max_output_bytes: 64,
            },
        )
        .expect_err("a zero budget refuses every admission");
    assert!(
        matches!(
            err,
            WriterError::QuotaExceeded {
                requested: _,
                available: 0
            }
        ),
        "with the typed refusal naming zero available, not some other error: {err:?}"
    );
    let after: Vec<String> = std::fs::read_dir(&set_dir)
        .expect("readable")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert_eq!(after, before, "and the refusal leaves no file behind");

    // Reads still work *after* the refusal, so the session is starved
    // rather than poisoned.
    let mut replayed_after = Vec::new();
    starved
        .replay(|item| {
            if let ReplayItem::Record(record) = item {
                replayed_after.push(record.event().sequence.get());
            }
            true
        })
        .expect("replay still works after a refused admission");
    assert_eq!(
        replayed_after,
        vec![1, 2],
        "history is unchanged and still readable"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Offloaded tool results live directly under `<root>/tool-results/`,
/// accounted as their own category; a deeper tree under it is not the
/// sanctioned place and still refuses, and a foreign leaf elsewhere
/// refuses unchanged.
#[test]
fn offloaded_tool_results_are_accounted_and_nested_trees_refuse() {
    let dir = std::env::temp_dir().join(format!(
        "wisp-quota-tool-results-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("root");
    let quota = QuotaConfig {
        budget_bytes: 1 << 20,
    };
    let store = dir.join("tool-results");
    std::fs::create_dir_all(&store).expect("store");
    std::fs::write(store.join("tool_big-call-1.txt"), vec![9; 100]).unwrap();
    std::fs::write(store.join("other.json"), vec![9; 10]).unwrap();
    let ledger = QuotaLedger::scan(quota, &dir).expect("tool results are accounted, not foreign");
    assert_eq!(
        ledger.usage().tool_results,
        accounted_len(100) + accounted_len(10)
    );
    // A reopened session accepts the same root: scanning again is the
    // acceptance a reopen performs before any admission.
    let again = QuotaLedger::scan(quota, &dir).expect("reopens");
    assert_eq!(again.usage().tool_results, ledger.usage().tool_results);
    // A nested tree under tool-results is not the sanctioned place.
    let nested = store.join("sub");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::write(nested.join("deep.txt"), vec![9; 4]).unwrap();
    assert!(
        QuotaLedger::scan(quota, &dir).is_err(),
        "nested tool-result tree is foreign"
    );
    std::fs::remove_dir_all(&nested).unwrap();
    // A foreign leaf elsewhere still refuses.
    std::fs::write(dir.join("stray.txt"), vec![9; 4]).unwrap();
    let err = QuotaLedger::scan(quota, &dir).unwrap_err();
    assert!(
        err.to_string().contains("foreign file in session root"),
        "unexpected: {err}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
