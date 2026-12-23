//! Read-only project-doc discovery (direction plan, Unit 8).
//!
//! Wisp reads rival context files natively so a project works with
//! zero migration — but never writes, executes, or converts them:
//! discovery opens files read-only, skips symlinks (a link could
//! pull arbitrary bytes into context), and returns text for the
//! caller to fence into context. Foreign docs (`AGENTS.md`,
//! `CLAUDE.md`) carry `foreign: true`: they are untrusted input
//! until project trust allows them (the Unit 9 seam); only
//! Wisp-native `WISP.md` is first-party content.

use std::io::Read as _;
use std::path::{Path, PathBuf};

/// Project context files, in load order: the Codex-convention
/// `AGENTS.md` first, then the Claude Code `CLAUDE.md`, then
/// Wisp-native `WISP.md`.
pub const PROJECT_DOC_NAMES: [&str; 3] = ["AGENTS.md", "CLAUDE.md", "WISP.md"];

/// Per-file doc cap; over-long docs truncate with a marker.
pub const DOC_FILE_MAX: usize = 16 << 10;

/// Total doc context cap: three full files fit exactly.
pub const DOC_TOTAL_MAX: usize = 48 << 10;

/// Marker appended to truncated docs.
pub const DOC_TRUNCATED_MARKER: &[u8] = b"\n[... truncated to 16 KiB]";

/// One discovered project doc: bounded text plus provenance. The
/// freshness key (`len` + `mtime`) lets callers poll for reloads
/// without a watcher.
#[derive(Debug)]
pub struct DiscoveredDoc {
    pub name: &'static str,
    pub path: PathBuf,
    pub bytes: Vec<u8>,
    pub truncated: bool,
    pub foreign: bool,
    pub len: u64,
    pub mtime: std::time::SystemTime,
}

/// Reads every present project doc directly under `dir`, in
/// [`PROJECT_DOC_NAMES`] order. Missing files, directories,
/// symlinks, unreadable files, and NUL-containing (binary) files
/// are skipped silently — docs are ambient context, so a weird
/// file must never block the caller. Nothing is written,
/// executed, or created: the project dir is untouched.
pub fn discover_project_docs(dir: &Path) -> Vec<DiscoveredDoc> {
    let mut docs = Vec::new();
    for name in PROJECT_DOC_NAMES {
        let path = dir.join(name);
        // `symlink_metadata` refuses links before they resolve: a
        // linked doc could otherwise smuggle outside bytes into
        // context, and discovery must stay conservative.
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.file_type().is_file() {
            continue;
        }
        let Ok(file) = std::fs::File::open(&path) else {
            continue;
        };
        let mut bytes = Vec::new();
        if file
            .take((DOC_FILE_MAX + 1) as u64)
            .read_to_end(&mut bytes)
            .is_err()
        {
            continue;
        }
        if bytes.contains(&0) {
            continue;
        }
        let len = meta.len();
        let mtime = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
        let (bytes, truncated) = if bytes.len() > DOC_FILE_MAX {
            let mut capped = bytes[..DOC_FILE_MAX].to_vec();
            capped.extend_from_slice(DOC_TRUNCATED_MARKER);
            (capped, true)
        } else {
            (bytes, false)
        };
        docs.push(DiscoveredDoc {
            name,
            path,
            bytes,
            truncated,
            foreign: name != "WISP.md",
            len,
            mtime,
        });
    }
    docs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_docs_are_read_only_to_the_cap() {
        let root = std::env::temp_dir().join(format!(
            "wisp-discover-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock after epoch")
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).expect("scratch creates");
        std::fs::write(root.join("AGENTS.md"), vec![b'x'; DOC_FILE_MAX + 1]).expect("doc writes");
        let docs = discover_project_docs(&root);
        assert_eq!(docs.len(), 1);
        assert!(docs[0].truncated);
        assert_eq!(
            docs[0].bytes.len(),
            DOC_FILE_MAX + DOC_TRUNCATED_MARKER.len()
        );
        std::fs::remove_dir_all(root).expect("scratch removes");
    }
}
