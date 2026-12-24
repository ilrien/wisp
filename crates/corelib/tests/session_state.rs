//! Session-state codec: round trips, fail-closed decodes, atomic save/load.
use corelib::session_state::{
    decode, encode, load, save, SessionState, SessionStateError, MAX_STATE_PATH_BYTES,
    MAX_STATE_STRING_BYTES, SESSION_STATE_FILENAME,
};

fn full_state() -> SessionState {
    SessionState {
        approval_default: "ask".to_string(),
        per_tool: vec![("tool/shell".to_string(), "deny".to_string())],
        session_grants: vec!["tool/read".to_string()],
        provider: Some("acme".to_string()),
        model: Some("acme-large".to_string()),
        name: Some("wisp".to_string()),
        project: Some("/work/wisp".to_string()),
        branch: Some("main".to_string()),
        grant_scope: Some("/work/wisp".to_string()),
    }
}

#[test]
fn round_trip_preserves_every_field() {
    let state = full_state();
    let back = decode(&encode(&state).expect("encodes")).expect("decodes");
    assert_eq!(back, state);
}

#[test]
fn defaults_round_trip_empty() {
    let state = SessionState {
        approval_default: "allow".to_string(),
        ..SessionState::default()
    };
    let back = decode(&encode(&state).expect("encodes")).expect("decodes");
    assert_eq!(back, state);
    assert!(back.per_tool.is_empty());
    assert!(back.session_grants.is_empty());
    assert!(back.provider.is_none());
    assert!(back.model.is_none());
    assert!(back.name.is_none());
    assert!(back.project.is_none());
    assert!(back.branch.is_none());
    assert!(back.grant_scope.is_none());
}

#[test]
fn bad_magic_fails_closed() {
    let mut bytes = encode(&full_state()).expect("encodes");
    bytes[0] = b'X';
    assert!(matches!(decode(&bytes), Err(SessionStateError::Corrupt(_))));
}

#[test]
fn truncation_fails_closed() {
    let bytes = encode(&full_state()).expect("encodes");
    for end in [0, 8, 12, bytes.len() / 2, bytes.len() - 1] {
        assert!(
            decode(&bytes[..end]).is_err(),
            "truncation at {end} must fail"
        );
    }
}

#[test]
fn wrong_version_is_not_silently_accepted() {
    let mut bytes = encode(&full_state()).expect("encodes");
    bytes[8] = 99;
    assert!(matches!(
        decode(&bytes),
        Err(SessionStateError::UnsupportedVersion(99))
    ));
}

#[test]
fn trailing_bytes_fail_closed() {
    let mut bytes = encode(&full_state()).expect("encodes");
    bytes.push(0);
    assert!(matches!(decode(&bytes), Err(SessionStateError::Corrupt(_))));
}

#[test]
fn flipped_checksum_fails_closed() {
    let mut bytes = encode(&full_state()).expect("encodes");
    let last = bytes.len() - 1;
    bytes[last] ^= 0xff;
    assert!(matches!(decode(&bytes), Err(SessionStateError::Corrupt(_))));
}

/// Rebuilds an encoded state with the last `drop` payload bytes
/// removed and a fresh checksum: the shape an older writer's shorter
/// payload has.
fn encode_without_tail(state: &SessionState, drop: usize) -> Vec<u8> {
    let full = encode(state).expect("encodes");
    let payload_start = 8 + 4 + 8;
    let payload_len =
        u64::from_le_bytes(full[payload_start - 8..payload_start].try_into().unwrap());
    let payload = &full[payload_start..payload_start + payload_len as usize];
    let truncated_payload = &payload[..payload.len() - drop];
    let mut shorter = Vec::new();
    shorter.extend_from_slice(&full[..payload_start - 8]);
    shorter.extend_from_slice(&(payload_len - drop as u64).to_le_bytes());
    shorter.extend_from_slice(truncated_payload);
    let hash = {
        let mut h: u64 = 0xcbf29ce484222325;
        for b in truncated_payload {
            h ^= u64::from(*b);
            h = h.wrapping_mul(0x100000001b3);
        }
        h
    };
    shorter.extend_from_slice(&hash.to_le_bytes());
    shorter
}

/// A payload written by a build that did not know about `name`,
/// `project`, or `branch` ends after `model` with none of the tail
/// tags. The decoder must treat that body-exhausted state as absent
/// fields rather than refusing the file and forcing the operator to
/// rebuild their approval posture.
#[test]
fn a_payload_without_a_name_tag_decodes_with_name_none() {
    let v1_state = SessionState {
        name: None,
        project: None,
        branch: None,
        grant_scope: None,
        ..full_state()
    };
    // Four one-byte `None` tags follow `model`; dropping them leaves
    // the payload ending right after `model`, like an older v1 file.
    let v1_bytes = encode_without_tail(&v1_state, 4);
    let decoded = decode(&v1_bytes).expect("v1-shaped payload decodes");
    assert_eq!(decoded.name, None);
    assert_eq!(decoded.project, None);
    assert_eq!(decoded.branch, None);
    assert_eq!(decoded.grant_scope, None);
    assert_eq!(decoded.provider, v1_state.provider);
    assert_eq!(decoded.model, v1_state.model);
    assert_eq!(decoded.approval_default, v1_state.approval_default);
}

/// The writer that knew `name` but not project provenance ends after
/// the name tag: project and branch read as absent, the name survives.
#[test]
fn a_payload_with_name_only_decodes_project_and_branch_none() {
    let state = SessionState {
        name: Some("wisp".to_string()),
        project: None,
        branch: None,
        grant_scope: None,
        ..full_state()
    };
    // Project, branch, and grant scope each write a one-byte `None` tag.
    let bytes = encode_without_tail(&state, 3);
    let decoded = decode(&bytes).expect("name-only payload decodes");
    assert_eq!(decoded.name.as_deref(), Some("wisp"));
    assert_eq!(decoded.project, None);
    assert_eq!(decoded.branch, None);
    assert_eq!(decoded.grant_scope, None);
}

/// A writer that knew the branch but not the persisted-grant scope ends
/// after the branch tag: the scope reads as absent, not as a decode error.
#[test]
fn a_payload_without_a_grant_scope_tag_decodes_scope_none() {
    let state = SessionState {
        grant_scope: None,
        ..full_state()
    };
    let bytes = encode_without_tail(&state, 1);
    let decoded = decode(&bytes).expect("pre-scope payload decodes");
    assert_eq!(decoded.branch, state.branch);
    assert_eq!(decoded.grant_scope, None);
}

#[test]
fn a_grant_scope_over_the_path_cap_is_refused_before_disk() {
    let mut state = full_state();
    state.grant_scope = Some("s".repeat(MAX_STATE_PATH_BYTES + 1));
    assert!(matches!(encode(&state), Err(SessionStateError::TooLarge)));
}

/// The project folder uses the path cap, not the short id/name cap: a
/// normal checkout path longer than 256 bytes round-trips intact.
#[test]
fn saved_project_path_uses_the_path_cap_and_round_trips() {
    let long = format!("/home/operator/{}", "p".repeat(MAX_STATE_STRING_BYTES + 64));
    assert!(long.len() > MAX_STATE_STRING_BYTES);
    let state = SessionState {
        project: Some(long.clone()),
        branch: Some("feature/resume".to_string()),
        ..full_state()
    };
    let back = decode(&encode(&state).expect("encodes")).expect("decodes");
    assert_eq!(back.project.as_deref(), Some(long.as_str()));
    assert_eq!(back.branch.as_deref(), Some("feature/resume"));
}

#[test]
fn a_project_path_over_the_path_cap_is_refused_before_disk() {
    let mut state = full_state();
    state.project = Some("p".repeat(MAX_STATE_PATH_BYTES + 1));
    assert!(matches!(encode(&state), Err(SessionStateError::TooLarge)));
}

#[test]
fn oversize_strings_and_lists_are_rejected_before_disk() {
    let mut state = full_state();
    state.model = Some("m".repeat(MAX_STATE_STRING_BYTES + 1));
    assert!(matches!(encode(&state), Err(SessionStateError::TooLarge)));
    let mut state = full_state();
    state.session_grants = vec!["tool/read".to_string(); 257];
    assert!(matches!(encode(&state), Err(SessionStateError::TooLarge)));
    let mut state = full_state();
    state.per_tool = vec![("".to_string(), "allow".to_string())];
    assert!(encode(&state).is_err(), "empty tool names rejected");
}

fn temp_root(name: &str) -> std::path::PathBuf {
    let root = std::env::temp_dir().join(format!("wisp-sess-state-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    root
}

#[test]
fn save_load_round_trip_leaves_no_tmp_behind() {
    let root = temp_root("roundtrip");
    let state = full_state();
    save(&root, &state).expect("saves");
    let back = load(&root).expect("loads").expect("present");
    assert_eq!(back, state);
    assert!(
        root.join(SESSION_STATE_FILENAME).exists(),
        "state file present"
    );
    let leftovers: Vec<_> = std::fs::read_dir(&root)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name())
        .collect();
    assert_eq!(
        leftovers,
        vec![std::ffi::OsString::from(SESSION_STATE_FILENAME)],
        "no .tmp leftover after save"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn save_refuses_planted_scratch_symlink_without_touching_target() {
    let root = temp_root("symlink");
    let outside = root.join("outside");
    std::fs::write(&outside, b"keep").unwrap();
    let scratch = root.join(".session.cache.tmp.planted");
    std::os::unix::fs::symlink(&outside, &scratch).unwrap();
    let result = save(&root, &full_state());
    assert!(result.is_ok(), "save failed: {result:?}");
    assert_eq!(std::fs::read(&outside).unwrap(), b"keep");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn save_uses_exclusive_scratch_under_concurrent_writers() {
    let root = temp_root("concurrent");
    let state = full_state();
    let mut handles = Vec::new();
    for _ in 0..4 {
        let root = root.clone();
        let state = state.clone();
        handles.push(std::thread::spawn(move || save(&root, &state)));
    }
    for handle in handles {
        assert!(handle.join().unwrap().is_ok());
    }
    assert_eq!(load(&root).unwrap().unwrap(), state);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn save_syncs_parent_directory() {
    let root = temp_root("dirsync");
    save(&root, &full_state()).expect("saves");
    let dir = std::fs::File::open(&root).unwrap();
    dir.sync_all().unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn load_missing_is_none_not_error() {
    let root = temp_root("missing");
    assert_eq!(load(&root).expect("missing is fine"), None);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn load_corrupt_file_errors_so_callers_fall_back() {
    let root = temp_root("corrupt");
    std::fs::write(root.join(SESSION_STATE_FILENAME), b"not a state file").unwrap();
    assert!(load(&root).is_err(), "corrupt file must error");
    let _ = std::fs::remove_dir_all(&root);
}

/// Only a post-rename directory-sync failure leaves the new state
/// live: every other save failure means "not saved". Callers use
/// this to avoid reporting — or retrying — a false failure.
#[test]
fn state_is_live_marks_only_the_post_rename_failure() {
    assert!(SessionStateError::DirSyncUnconfirmed("boom".to_string()).state_is_live());
    assert!(!SessionStateError::TooLarge.state_is_live());
    assert!(!SessionStateError::Corrupt("boom").state_is_live());
    assert!(!SessionStateError::UnsupportedVersion(9).state_is_live());
    assert!(!SessionStateError::Io("boom".to_string()).state_is_live());
    assert_eq!(
        SessionStateError::DirSyncUnconfirmed("boom".to_string()).to_string(),
        "session state replaced but directory sync failed: boom"
    );
}
