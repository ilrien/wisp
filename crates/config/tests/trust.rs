//! Unit 9 trust-store gate: decisions persist per canonical path,
//! absence means undecided (never a default), and saves are atomic
//! with owner-only permissions. Temp dirs only.

use config::trust::{canonical_key, default_path, Trust, TrustError, TrustStore, TRUST_FILE_ENV};
use std::path::PathBuf;

fn scratch(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "wisp-trust-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    root
}

/// Decisions round-trip per path; unknown paths stay undecided and
/// forgetting restores the undecided state.
#[test]
fn trust_round_trips_and_forgets() {
    let dir = scratch("roundtrip");
    let path = dir.join("trust");
    let mut store = TrustStore::load(&path).expect("missing file loads empty");
    assert_eq!(store.decide("/repo/a"), None, "no entry, no answer");
    store.set("/repo/a".to_string(), Trust::Always);
    store.set("/repo/b".to_string(), Trust::Never);
    store.save(&path).expect("saves");
    let reloaded = TrustStore::load(&path).expect("reloads");
    assert_eq!(reloaded.decide("/repo/a"), Some(Trust::Always));
    assert_eq!(reloaded.decide("/repo/b"), Some(Trust::Never));
    assert_eq!(reloaded.decide("/repo/c"), None);
    let mut reloaded = reloaded;
    reloaded.forget("/repo/a");
    assert_eq!(reloaded.decide("/repo/a"), None, "forgotten is undecided");
    reloaded.save(&path).expect("saves again");
    assert_eq!(
        TrustStore::load(&path).expect("reloads").decide("/repo/a"),
        None
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Malformed lines fail with a line number; only `always` and
/// `never` parse as decisions.
#[test]
fn trust_rejects_malformed_lines() {
    let dir = scratch("malformed");
    let path = dir.join("trust");
    std::fs::write(&path, "/repo/a = always\n/repo/b = sometimes\n").unwrap();
    let error = TrustStore::load(&path).expect_err("bad decision fails");
    assert!(
        matches!(error, TrustError::Malformed { line: 2, .. }),
        "{error}"
    );
    assert!(error.to_string().contains('2'), "{error}");
    std::fs::write(&path, "no equals here\n").unwrap();
    assert!(TrustStore::load(&path).is_err(), "missing `=` fails");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The store file is owner-only, and saving leaves no temp file
/// behind (a killed write never half-persists).
#[test]
fn trust_store_is_owner_only_and_atomic() {
    let dir = scratch("perms");
    let path = dir.join("nested").join("trust");
    let mut store = TrustStore::default();
    store.set("/repo/a".to_string(), Trust::Always);
    store.save(&path).expect("saves");
    let leftovers: Vec<_> = std::fs::read_dir(dir.join("nested"))
        .expect("lists")
        .filter_map(|entry| entry.ok().map(|entry| entry.file_name()))
        .filter(|name| name.to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "no temp left: {leftovers:?}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600,
            "owner-only store"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Store keys canonicalize: a symlinked project and its target
/// decide once, and missing dirs fail instead of keying garbage.
#[test]
fn trust_keys_canonicalize() {
    let dir = scratch("canon");
    let target = dir.join("real");
    std::fs::create_dir_all(&target).unwrap();
    let key = canonical_key(&target).expect("real dir keys");
    assert!(key.ends_with("real"), "{key}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let link = dir.join("link");
        symlink(&target, &link).unwrap();
        assert_eq!(canonical_key(&link).expect("link keys"), key);
    }
    assert!(
        canonical_key(&dir.join("no-such-dir")).is_err(),
        "missing dir has no key"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The env override relocates the store for tests and portable
/// homes.
#[test]
fn trust_path_env_override() {
    let dir = scratch("env");
    let custom = dir.join("custom-trust");
    std::env::set_var(TRUST_FILE_ENV, &custom);
    let resolved = default_path().expect("override resolves");
    std::env::remove_var(TRUST_FILE_ENV);
    assert_eq!(resolved, custom);
    let _ = std::fs::remove_dir_all(&dir);
}
