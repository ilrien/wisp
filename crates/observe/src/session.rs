//! Session storage measurement from the quota ledger.
//!
//! [`snapshot_storage`] scans a session root with
//! [`QuotaLedger`](corelib::quota::QuotaLedger), classifying every
//! allocated file into the documented categories (segments,
//! recovery, locks, snapshots, temp/scratch, caches) with the
//! deterministic [`accounted_len`](corelib::quota::accounted_len)
//! cost rule. Scratch files are the `temp` category (`*.tmp` plus
//! orphan sidecars). Outstanding in-memory reservations are reported
//! alongside disk truth. Foreign files refuse the snapshot with the
//! ledger's error — strangers must never silently break the budget.

use std::path::Path;

use corelib::quota::{CategoryUsage, QuotaConfig, QuotaLedger};

/// Attributed storage snapshot of one session root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageSnapshot {
    /// Files counted, by category.
    pub files: CategoryUsage,
    /// Accounted bytes, by category.
    pub bytes: CategoryUsage,
    /// Scratch (`*.tmp`/orphan sidecar) file count. Always equals the
    /// temp-category file count; surfaced separately for attribution.
    pub scratch_files: u64,
    /// Scratch accounted bytes.
    pub scratch_bytes: u64,
    /// Outstanding in-memory reservations (evaporate on crash).
    pub reserved_bytes: u64,
    /// Quota budget the ledger was opened with.
    pub budget_bytes: u64,
    /// Metrics with no source; empty when the scan succeeded.
    pub missing: Vec<&'static str>,
}

/// Scans `root` with `budget_bytes` and reports attributed usage.
///
/// `reserve_bytes` models the caller-side outstanding reservations:
/// real ledgers carry them in memory, and a fresh scan cannot see
/// them, so the harness passes them explicitly to keep the report
/// attributable.
pub fn snapshot_storage(
    root: &Path,
    budget_bytes: u64,
    reserve_bytes: u64,
) -> Result<StorageSnapshot, String> {
    let mut ledger =
        QuotaLedger::scan(QuotaConfig { budget_bytes }, root).map_err(|error| error.to_string())?;
    // Model caller-side outstanding reservations through the real
    // ledger API so the report reflects live reservation state.
    ledger
        .reserve(reserve_bytes)
        .map_err(|error| error.to_string())?;
    let usage = ledger.usage();
    let on_disk = usage
        .segments
        .saturating_add(usage.recovery)
        .saturating_add(usage.locks)
        .saturating_add(usage.snapshots)
        .saturating_add(usage.temp)
        .saturating_add(usage.caches)
        .saturating_add(usage.inbox)
        .saturating_add(usage.assets)
        .saturating_add(usage.tool_results);
    let reserved_bytes = ledger.total().saturating_sub(on_disk);
    let (files, bytes) = count_by_category(root).map_err(|error| error.to_string())?;
    // The two walks must agree, and this is the check that says so — a
    // release build must not publish a `bytes` total that disagrees with
    // the ledger's own disk truth. This used to be a `debug_assert_eq!`,
    // which compiled out of exactly the build the soak runs, so a
    // disagreement would have published silently. It is an `Err` now:
    // a storage metric the harness cannot vouch for is a failed
    // measurement, never a plausible-looking number.
    if bytes != usage {
        return Err(format!(
            "storage walk disagrees with the ledger: walk={bytes:?} ledger={usage:?}"
        ));
    }
    Ok(StorageSnapshot {
        files,
        bytes,
        scratch_files: files.temp,
        scratch_bytes: bytes.temp,
        reserved_bytes,
        budget_bytes,
        missing: Vec::new(),
    })
}

fn count_by_category(
    root: &Path,
) -> Result<(CategoryUsage, CategoryUsage), Box<dyn std::error::Error>> {
    use corelib::quota::{accounted_len, classify_name, is_project_resource_dir};
    let mut files = CategoryUsage::default();
    let mut bytes = CategoryUsage::default();
    // Mirrors the ledger walk by *sharing* its classifier: the name →
    // category decision is [`classify_name`], the one the ledger's own
    // walk calls, so the two can never disagree about which names are
    // foreign. Directories are traversed (never classified), symlinks
    // and non-UTF-8 names refuse the scan — the same rules, in the same
    // order, as [`corelib::quota::QuotaLedger::refresh`].
    //
    // This walk previously carried its own copy of the name match that
    // tested only `.ends_with(".tmp")`, so a crashed
    // `corelib::session_state::save`'s scratch file
    // `.session.cache.tmp.<pid>.<seq>` was `temp` for the ledger and
    // `foreign file in session root` for this one. `snapshot_storage`
    // ran the ledger first and this walk second over the same root, so
    // the storage metric failed precisely when the root held the crash
    // leftover it exists to count — and the caller mapped that to the
    // string `"scan refused: foreign file in session root"` with no test
    // to notice.
    let project_root = root
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name == ".wisp-chat");
    let mut stack = vec![(root.to_path_buf(), 0usize, false, false)];
    while let Some((dir, depth, in_assets, in_tool_results)) = stack.pop() {
        if depth > 16 {
            return Err("session root too deep".into());
        }
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_symlink() {
                return Err("foreign file in session root".into());
            }
            if kind.is_dir() {
                let dir_name = entry.file_name();
                let dir_name = dir_name.to_str();
                if depth == 0 && project_root && dir_name.is_some_and(is_project_resource_dir) {
                    continue;
                }
                // Mirrors the ledger walk: only the root's own `assets`
                // directory carries the assets flag, to its direct
                // children only.
                let child_assets = depth == 0 && dir_name == Some("assets");
                // Same place rule for offloaded tool results, mirroring
                // the ledger walk: only the root's own `tool-results`
                // directory carries the flag, to its direct children only.
                let child_tool_results = depth == 0 && dir_name == Some("tool-results");
                stack.push((entry.path(), depth + 1, child_assets, child_tool_results));
                continue;
            }
            let name = entry
                .file_name()
                .to_str()
                .ok_or("foreign file in session root")?
                .to_string();
            let category = classify_name(&name, in_assets, in_tool_results)
                .map_err(|error| Box::new(error) as Box<dyn std::error::Error>)?;
            let cost = accounted_len(entry.metadata()?.len());
            // One charge per category for the file count, one for the
            // bytes: `charge` adds `files + bytes` into the slot, so the
            // two walks stay consistent by construction.
            files.charge(category, 1, 0);
            bytes.charge(category, 0, cost);
        }
    }
    Ok((files, bytes))
}
