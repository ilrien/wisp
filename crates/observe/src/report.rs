//! Redacted diagnostic reports.
//!
//! Reports carry allocations and attributions, never contents:
//! session-root prefixes render as `<session>`, processes by
//! basename, and no environment, argument, or file bytes are ever
//! collected. Missing metrics render as `missing: [...]` by name.

use crate::process::TreeSnapshot;
use crate::session::StorageSnapshot;

/// One redacted line per owned process plus the missing list.
pub fn render_tree(snapshot: &TreeSnapshot) -> String {
    let mut out = String::from("owned process tree:\n");
    for process in &snapshot.processes {
        out.push_str(&format!(
            "  pid={} ppid={} name={} threads={} fds={} rss_bytes={} cpu_ticks={}\n",
            process.pid,
            process.ppid,
            process.name,
            opt(process.threads),
            opt(process.fds),
            opt(process.rss_bytes),
            opt(process.cpu_ticks),
        ));
    }
    // `rss_bytes()` answers None when the metric is in `missing`, and
    // that distinction is the whole point: printing the raw total
    // published `total_rss_bytes=0` for a snapshot that had just
    // declared rss unmeasured, which reads as "uses no memory".
    match snapshot.rss_bytes() {
        Some(bytes) => out.push_str(&format!("  total_rss_bytes={bytes}\n")),
        None => out.push_str("  total_rss_bytes=missing\n"),
    }
    render_missing(&mut out, &snapshot.missing);
    out
}

/// Session storage with the root redacted to `<session>`.
pub fn render_storage(snapshot: &StorageSnapshot) -> String {
    let mut out = String::from("session storage (<session>):\n");
    let files = &snapshot.files;
    let bytes = &snapshot.bytes;
    out.push_str(&format!(
        "  segments files={} bytes={}\n",
        files.segments, bytes.segments
    ));
    out.push_str(&format!(
        "  recovery files={} bytes={}\n",
        files.recovery, bytes.recovery
    ));
    out.push_str(&format!(
        "  locks files={} bytes={}\n",
        files.locks, bytes.locks
    ));
    out.push_str(&format!(
        "  snapshots files={} bytes={}\n",
        files.snapshots, bytes.snapshots
    ));
    out.push_str(&format!(
        "  temp files={} bytes={}\n",
        files.temp, bytes.temp
    ));
    out.push_str(&format!(
        "  caches files={} bytes={}\n",
        files.caches, bytes.caches
    ));
    out.push_str(&format!(
        "  inbox files={} bytes={}\n",
        files.inbox, bytes.inbox
    ));
    out.push_str(&format!(
        "  scratch files={} bytes={}\n",
        snapshot.scratch_files, snapshot.scratch_bytes
    ));
    out.push_str(&format!(
        "  reserved_bytes={} budget_bytes={}\n",
        snapshot.reserved_bytes, snapshot.budget_bytes
    ));
    render_missing(&mut out, &snapshot.missing);
    out
}

fn opt(value: Option<u64>) -> String {
    value
        .map(|v| v.to_string())
        .unwrap_or_else(|| "missing".to_string())
}

fn render_missing(out: &mut String, missing: &[&'static str]) {
    if missing.is_empty() {
        out.push_str("  missing: none\n");
    } else {
        out.push_str(&format!("  missing: {}\n", missing.join(", ")));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::TreeSnapshot;

    /// A missing rss total is not printed as a measured zero.
    ///
    /// `render_tree` formatted `snapshot.total_rss_bytes` directly, so a
    /// snapshot that had just recorded rss in `missing` still published
    /// `total_rss_bytes=0` — which reads as "this tree uses no memory",
    /// the exact small-versus-not-measured confusion `rss_bytes()`
    /// exists to prevent.
    #[test]
    fn a_missing_rss_total_is_named_not_zeroed() {
        let snapshot = TreeSnapshot {
            root_pid: 1,
            processes: Vec::new(),
            missing: vec!["rss_bytes"],
            total_rss_bytes: 0,
        };
        let rendered = render_tree(&snapshot);
        assert!(
            !rendered.contains("total_rss_bytes=0"),
            "a declared-missing total is never printed as 0: {rendered}"
        );
        assert!(
            rendered.contains("total_rss_bytes=missing"),
            "it is named as missing instead: {rendered}"
        );

        // And a real measurement still prints its number.
        let measured = TreeSnapshot {
            root_pid: 1,
            processes: Vec::new(),
            missing: Vec::new(),
            total_rss_bytes: 4096,
        };
        let rendered = render_tree(&measured);
        assert!(
            rendered.contains("total_rss_bytes=4096"),
            "a measured total prints: {rendered}"
        );
    }
}
