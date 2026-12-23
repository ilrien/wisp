//! M0 gate (f): startup cancellation.
//!
//! A contributor that stalls at startup (never answers the handshake)
//! is dropped when its deadline fires, and the persistence writer for
//! the same session root remains openable and writable afterwards.
//! No sleeps: the only wait is the supervisor-side handshake deadline.

use corelib::ids::PluginId;
use corelib::quota::QuotaConfig;
use corelib::segments::{LockedSegmentWriter, SegmentConfig};
use corelib::writer::WriteMode;
use corelib::SessionId;
use std::path::PathBuf;
use std::time::Duration;
use supervise::{SuperviseConfig, Supervisor};

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_fixture-plugin"))
}

fn open_writer(set_dir: &std::path::Path, session: SessionId) -> LockedSegmentWriter {
    open_writer_full(set_dir, session).0
}

fn open_writer_full(
    set_dir: &std::path::Path,
    session: SessionId,
) -> (
    LockedSegmentWriter,
    Option<corelib::journal::RecoveryNotice>,
) {
    LockedSegmentWriter::create_or_recover_with_quota(
        set_dir,
        session,
        WriteMode::Strict,
        SegmentConfig {
            max_segment_bytes: 1 << 20,
        },
        QuotaConfig {
            budget_bytes: 1 << 26,
        },
    )
    .expect("writer opens")
}

fn root(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "wisp-m0f-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    root
}

#[test]
fn stalled_startup_is_dropped_and_writer_reopens() {
    let root = root("stall");
    let plugin = PluginId::new("p-stall").unwrap();
    let mut supervised = Supervisor::new(SuperviseConfig {
        handshake_deadline: Duration::from_secs(2),
        shutdown_grace: Duration::from_secs(1),
        stderr_cap_bytes: 1024,
        max_restarts: 0,
        restart_base: Duration::ZERO,
        restart_max: Duration::ZERO,
    });
    // The contributor never answers: the deadline fires and no child
    // remains registered.
    let error = supervised
        .spawn(plugin, &fixture(), &["hang-handshake".to_string()])
        .unwrap_err();
    assert!(
        matches!(error, supervise::SuperviseError::HandshakeTimeout { .. }),
        "startup stall must fail visibly, got {error:?}"
    );
    assert!(supervised.is_empty());
    drop(supervised);

    // The same session root still opens for persistence and journals.
    let set_dir = root.join("segments");
    let session = SessionId::new("s-m0f").unwrap();
    let mut writer = open_writer(&set_dir, session.clone());
    let raw = corelib::encode_envelope(&corelib::EventEnvelope {
        session: session.clone(),
        branch: corelib::BranchId::new("b").unwrap(),
        sequence: corelib::Sequence::new(1).unwrap(),
        parent: None,
        kind: corelib::EventKind::Message,
        call: None,
        plugin: None,
        schema: corelib::SchemaVersion::V0,
        payload: b"after stalled startup".to_vec(),
    })
    .into_bytes();
    writer.append(&raw).expect("writer journals after stall");
    drop(writer);
    let (mut reopened, _) = open_writer_full(&set_dir, session);
    let mut count = 0u32;
    reopened
        .replay(|_| {
            count += 1;
            true
        })
        .expect("replay works");
    assert_eq!(count, 1);
}
