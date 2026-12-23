//! Session lock acquisition: what a corrupt owner record does, and what
//! it must never do. The lock file is a persistent companion inode, so
//! every assertion here is about leaving evidence on disk intact.
use corelib::lock::{LockError, SessionLock};
use std::path::PathBuf;

const RECORD_LEN: usize = 36;
const MAGIC: &[u8; 8] = b"EVELOCK\x01";

fn lock_path(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("eve09-lock-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&root).expect("fixture root");
    root.join("session.wispj.lock")
}

fn valid_record() -> Vec<u8> {
    let mut bytes = vec![0u8; RECORD_LEN];
    bytes[..4].copy_from_slice(&4242u32.to_le_bytes());
    bytes[4..12].copy_from_slice(&7u64.to_le_bytes());
    bytes[12..20].copy_from_slice(&99u64.to_le_bytes());
    bytes[20..28].copy_from_slice(&1u64.to_le_bytes());
    bytes[28..].copy_from_slice(MAGIC);
    bytes
}

fn acquire(path: &PathBuf) -> Result<SessionLock, LockError> {
    SessionLock::acquire(path.clone())
}

/// A corrupt or partial owner record refuses acquisition, and the
/// refusal leaves the evidence exactly as it was.
///
/// The doc named two things that are not what the code has: it says
/// `LockCorrupt`, and elsewhere `LockHeld`, while the variants are
/// `LockError::Corrupt` and `LockError::Held` — the same paragraph
/// citing `Held(Option<LockOwner>)` correctly, so the document
/// contradicted itself.
///
/// The behaviour was the bigger gap: nothing tested a corrupt record at
/// all. `acquire` reads the owner record with `?` *before* it writes its
/// own, so a corrupt record aborts the acquisition with the previous
/// owner's bytes still on disk. That ordering is the whole point of the
/// rule that evidence is never auto-deleted — swallow the read error, or
/// move the write ahead of it, and the evidence is silently replaced by a
/// record for a process that never ran. Every case below therefore
/// re-reads the file and requires it byte-identical.
///
/// The empty case is the other edge and the one a naive
/// "anything not 36 bytes is corrupt" check gets wrong: a lock file with
/// no record is a first acquisition, not damage.
#[test]
fn a_corrupt_lock_record_refuses_acquisition_and_is_never_clobbered() {
    // A partial record: present, but too short to be one.
    for length in [1usize, RECORD_LEN - 1] {
        let path = lock_path(&format!("partial-{length}"));
        let partial = &valid_record()[..length];
        std::fs::write(&path, partial).expect("partial record written");
        let err = acquire(&path).expect_err("a partial record refuses");
        assert!(
            matches!(err, LockError::Corrupt(ref bytes) if bytes == partial),
            "a {length}-byte record is corrupt and is carried verbatim: {err:?}"
        );
        assert_eq!(
            std::fs::read(&path).unwrap(),
            partial,
            "and the evidence is not rewritten by the refusal"
        );
    }

    // Full length, wrong magic. Length alone is not enough to be valid.
    let path = lock_path("bad-magic");
    let mut wrong_magic = valid_record();
    wrong_magic[28..].copy_from_slice(b"EVELOCK\x02");
    std::fs::write(&path, &wrong_magic).unwrap();
    assert!(
        matches!(acquire(&path), Err(LockError::Corrupt(ref bytes)) if bytes == &wrong_magic),
        "a well-sized record with the wrong magic is corrupt"
    );
    assert_eq!(std::fs::read(&path).unwrap(), wrong_magic);

    // The magic is anchored at the end, so a record whose fields happen
    // to contain it is still corrupt: the check is positional, not a
    // substring search.
    let path = lock_path("shifted-magic");
    let shifted = b"EVELOCK\x01".to_vec();
    std::fs::write(&path, &shifted).unwrap();
    assert!(
        matches!(acquire(&path), Err(LockError::Corrupt(_))),
        "magic at the wrong offset is not a record"
    );
    assert_eq!(std::fs::read(&path).unwrap(), shifted);

    // Oversized: the read is bounded, so a hostile lock file is not
    // pulled into memory whole and the error carries only the prefix
    // that was actually inspected.
    let path = lock_path("oversized");
    let huge = vec![b'z'; 100_000];
    std::fs::write(&path, &huge).unwrap();
    let err = acquire(&path).expect_err("an oversized record refuses");
    match err {
        LockError::Corrupt(bytes) => assert_eq!(
            bytes.len(),
            RECORD_LEN + 1,
            "the read is bounded at one byte past a record, not the file length"
        ),
        other => panic!("expected Corrupt, got {other:?}"),
    }
    assert_eq!(
        std::fs::read(&path).unwrap().len(),
        huge.len(),
        "and the file on disk is untouched"
    );

    // The edge that must NOT be corrupt: no record at all.
    let path = lock_path("fresh");
    std::fs::write(&path, b"").unwrap();
    let held = acquire(&path).expect("an empty lock file is a first acquisition, not damage");
    drop(held);

    // And a valid record is read, not refused: the boundary is exactly
    // 36 bytes with the magic in the last 8. A previous owner is carried
    // as evidence, not as a takeover.
    let path = lock_path("valid");
    let previous = valid_record();
    std::fs::write(&path, &previous).unwrap();
    let lock = acquire(&path).expect("a well-formed record is accepted");
    assert_eq!(
        lock.replaced_owner().map(|owner| owner.pid),
        Some(4242),
        "the previous owner is recorded as evidence, never as a takeover"
    );
    drop(lock);
    // Acquiring really did take over, so this one is the success path:
    // the record now names this process.
    let after = std::fs::read(&path).unwrap();
    assert_eq!(
        after.len(),
        RECORD_LEN,
        "the record is rewritten in place, at one length"
    );
    assert_eq!(&after[28..], MAGIC);
    assert_eq!(
        u32::from_le_bytes(after[..4].try_into().expect("pid field")),
        std::process::id(),
        "and the pid is the acquirer's"
    );
}
