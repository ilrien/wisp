//! Fleet + signed-catalog integration: operator B imports operator A's
//! catalog through the approval gate, then runs a fleet on the merged
//! tool list. A tampered envelope refuses and the fleet runs local-only.

use fleet::{spawn, FleetSpec, ScriptEvent};
use pluginapi::approval::{ParamSchema, ToolDescriptor};
use share::{export, merge, verify, OperatorKey, ShareEntry, ShareError, TrustSet};

fn shared_entry() -> ShareEntry {
    ShareEntry {
        descriptor: ToolDescriptor {
            name: "shared-echo".to_string(),
            description: "operator A's echo".to_string(),
            params: ParamSchema::default(),
            shaping: Default::default(),
        },
        plugin: "operator-a".to_string(),
    }
}

fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "wisp-fleet-share-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).expect("scratch");
    dir
}

fn call_script(tool: &str) -> Vec<ScriptEvent> {
    vec![
        ScriptEvent::ToolCall {
            id: "call-1".to_string(),
            name: tool.to_string(),
            args: b"{}".to_vec(),
        },
        ScriptEvent::TurnEnd,
        ScriptEvent::RunEnd,
    ]
}

#[test]
fn fleet_runs_on_imported_catalog() {
    // Operator A signs; operator B trusts A's key and verifies.
    let key_a = OperatorKey::generate().expect("keygen");
    let trust_b = TrustSet::new(vec![key_a.public()]);
    let file = export(&[shared_entry()], &key_a, 1_000, 2_000).expect("export");
    let verified = verify(&file, &trust_b, 1_500).expect("verify");
    // B merges through the normal path: identical dedupes, new adds.
    let merged = merge(&[], &verified.entries).expect("merge");
    assert_eq!(merged.len(), 1);
    let tools: Vec<String> = merged
        .iter()
        .map(|(descriptor, _)| descriptor.name.clone())
        .collect();
    // B's fleet commits the merged list; the imported tool settles.
    let dir = scratch("imported");
    let (handle, mut observer) = spawn(
        &dir,
        &FleetSpec {
            sessions: 2,
            concurrency: 2,
            turns_each: 8,
            tools,
            scripts: vec![call_script("shared-echo"), call_script("shared-echo")],
            project: None,
        },
    )
    .expect("spawn");
    handle.join();
    let reports = observer.poll();
    assert_eq!(reports.len(), 2);
    for report in &reports {
        assert!(report.opened, "no open failure: {report:?}");
        assert_eq!(report.error, None);
        assert_eq!(report.calls_settled, 1, "imported tool settled: {report:?}");
        assert_eq!(report.calls_denied, 0);
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn fleet_tampered_import_runs_local_only() {
    let key_a = OperatorKey::generate().expect("keygen");
    let trust_b = TrustSet::new(vec![key_a.public()]);
    let mut file = export(&[shared_entry()], &key_a, 1_000, 2_000).expect("export");
    file[24] ^= 0xff;
    // Tamper refuses before anything merges: B has no imported tools.
    assert_eq!(
        verify(&file, &trust_b, 1_500),
        Err(ShareError::BadSignature)
    );
    // B's fleet runs local-only; the unimported tool is gate-denied.
    let dir = scratch("tampered");
    let (handle, mut observer) = spawn(
        &dir,
        &FleetSpec {
            sessions: 2,
            concurrency: 2,
            turns_each: 8,
            tools: vec!["local-only".to_string()],
            scripts: vec![call_script("shared-echo"), call_script("shared-echo")],
            project: None,
        },
    )
    .expect("spawn");
    handle.join();
    let reports = observer.poll();
    assert_eq!(reports.len(), 2);
    for report in &reports {
        assert!(report.opened);
        assert_eq!(report.error, None);
        assert_eq!(report.calls_settled, 0);
        assert_eq!(
            report.calls_denied, 1,
            "unimported tool refused: {report:?}"
        );
    }
    std::fs::remove_dir_all(&dir).ok();
}
