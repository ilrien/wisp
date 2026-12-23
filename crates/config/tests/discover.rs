//! Unit 8 discovery gate: rival context files load read-only in a
//! fixed order, and discovery never executes, writes, or converts
//! anything. Temp dirs only; no ambient files.
#![allow(clippy::unwrap_used)]

use config::discover::{discover_project_docs, DOC_FILE_MAX, DOC_TOTAL_MAX, PROJECT_DOC_NAMES};
use std::path::{Path, PathBuf};

fn scratch(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "wisp-discover-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn listing(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// Rival configs load in the fixed order with foreign provenance:
/// `AGENTS.md`, then `CLAUDE.md`, then Wisp-native `WISP.md`.
#[test]
fn rival_docs_load_in_order_with_provenance() {
    let dir = scratch("order");
    std::fs::write(dir.join("WISP.md"), "wisp native").unwrap();
    std::fs::write(dir.join("CLAUDE.md"), "claude rival").unwrap();
    std::fs::write(dir.join("AGENTS.md"), "codex rival").unwrap();
    let docs = discover_project_docs(&dir);
    assert_eq!(docs.len(), 3);
    let names: Vec<&str> = docs.iter().map(|doc| doc.name).collect();
    assert_eq!(
        names,
        vec!["AGENTS.md", "CLAUDE.md", "WISP.md"],
        "{names:?}"
    );
    assert_eq!(docs[0].bytes, b"codex rival");
    assert_eq!(docs[1].bytes, b"claude rival");
    assert_eq!(docs[2].bytes, b"wisp native");
    assert!(docs[0].foreign, "AGENTS.md is foreign input");
    assert!(docs[1].foreign, "CLAUDE.md is foreign input");
    assert!(!docs[2].foreign, "WISP.md is first-party");
    assert!(!docs.iter().any(|doc| doc.truncated));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Discovery is read-only: the dir listing, file bytes, and mtimes
/// are identical before and after, so nothing was written back or
/// converted.
#[test]
fn discovery_leaves_the_project_untouched() {
    let dir = scratch("readonly");
    std::fs::write(dir.join("AGENTS.md"), "stay put").unwrap();
    std::fs::write(dir.join("WISP.md"), "stay put too").unwrap();
    let before_listing = listing(&dir);
    let before_agents = std::fs::read(dir.join("AGENTS.md")).unwrap();
    let before_mtime = std::fs::metadata(dir.join("AGENTS.md"))
        .unwrap()
        .modified()
        .unwrap();
    let docs = discover_project_docs(&dir);
    assert_eq!(docs.len(), 2);
    assert_eq!(listing(&dir), before_listing, "no files created");
    assert_eq!(
        std::fs::read(dir.join("AGENTS.md")).unwrap(),
        before_agents,
        "no bytes rewritten"
    );
    assert_eq!(
        std::fs::metadata(dir.join("AGENTS.md"))
            .unwrap()
            .modified()
            .unwrap(),
        before_mtime,
        "no mtime touched"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Discovery never executes: an executable rival doc with a
/// shebang is read as inert text, and the marker file it would
/// create by running never appears.
#[test]
fn discovery_never_executes_docs() {
    let dir = scratch("noexec");
    let marker = dir.join("pwned-by-doc");
    let body = format!("#!/bin/sh\ntouch {}\nuse tabs always\n", marker.display());
    let path = dir.join("AGENTS.md");
    std::fs::write(&path, body.as_bytes()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let docs = discover_project_docs(&dir);
    assert_eq!(docs.len(), 1);
    assert_eq!(docs[0].bytes, body.as_bytes(), "read as text");
    assert!(!marker.exists(), "doc was never executed");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Symlinks, directories, binaries, and missing files all skip
/// silently; over-long docs truncate with a marker. The total
/// budget still fits three full files exactly.
#[test]
fn discovery_skips_weird_files_and_caps_long_ones() {
    let dir = scratch("weird");
    let mut big = vec![b'x'; DOC_FILE_MAX + 8];
    big.extend_from_slice(b"TAIL-MARKER");
    std::fs::write(dir.join("AGENTS.md"), big).unwrap();
    std::fs::write(dir.join("WISP.md"), b"he\0llo").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink(dir.join("AGENTS.md"), dir.join("CLAUDE.md")).unwrap();
    }
    let docs = discover_project_docs(&dir);
    assert_eq!(docs.len(), 1, "only the long AGENTS.md loads");
    assert_eq!(docs[0].name, "AGENTS.md");
    assert!(docs[0].truncated, "over-long doc flags truncation");
    assert!(
        docs[0].bytes.ends_with(b"[... truncated to 16 KiB]"),
        "truncation is marked"
    );
    assert!(
        !docs[0].bytes.windows(11).any(|w| w == b"TAIL-MARKER"),
        "tail bytes never reach context"
    );
    assert_eq!(DOC_TOTAL_MAX, 3 * DOC_FILE_MAX, "three full files fit");
    assert_eq!(PROJECT_DOC_NAMES.len(), 3);
    let empty = scratch("empty");
    assert!(discover_project_docs(&empty).is_empty(), "absence is empty");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&empty);
}
