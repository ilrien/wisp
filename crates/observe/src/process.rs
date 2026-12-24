//! Owned process-tree measurement from `/proc` (Linux).
//!
//! [`snapshot_tree`] roots the tree at `root_pid` and attributes
//! every descendant found under `proc_dir` (default `/proc`).
//! Per-process fields are `Option`: unreadable sources yield `None`
//! and the metric name is appended to [`TreeSnapshot::missing`].
//! On platforms without `/proc`, every process field is missing and
//! `missing` names each one — callers must surface that list rather
//! than print zeros.

use std::collections::{HashMap, HashSet};
use std::path::Path;

/// One attributed process in the owned tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessSample {
    pub pid: u32,
    pub ppid: u32,
    /// Thread count (`num_threads` from stat).
    pub threads: Option<u64>,
    /// Open file descriptors (entries in `/proc/<pid>/fd`).
    pub fds: Option<u64>,
    /// Resident set size in bytes (`rss` pages × page size).
    pub rss_bytes: Option<u64>,
    /// User + system CPU time in clock ticks.
    pub cpu_ticks: Option<u64>,
    /// Basename of the executable (never a full path).
    pub name: String,
}

/// Attributed snapshot of the whole owned tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeSnapshot {
    pub root_pid: u32,
    pub processes: Vec<ProcessSample>,
    /// Metric names with no platform source (e.g. `threads`, `fds`,
    /// `rss_bytes`, `cpu_ticks`, `tree`). Sorted, deduplicated.
    pub missing: Vec<&'static str>,
    /// Sum of `rss_bytes` over processes that reported it.
    pub total_rss_bytes: u64,
}

impl TreeSnapshot {
    /// The tree's resident bytes — or `None` when the measurement is
    /// not trustworthy.
    ///
    /// `total_rss_bytes` is a raw sum over the processes that *did*
    /// report, so a tree with one unreadable `stat` yields a partial
    /// total that looks like a whole one. This is the answer a
    /// consumer should record: `None` says the tree's size is unknown,
    /// which is the difference between "small" and "not measured".
    /// The crate's standing rule — a missing platform source is
    /// reported by name, never fabricated as zero — is what makes the
    /// `None` branch the honest one.
    pub fn rss_bytes(&self) -> Option<u64> {
        if self.missing.contains(&"rss_bytes") {
            None
        } else {
            Some(self.total_rss_bytes)
        }
    }
}

/// Host page size in bytes, asked of the kernel rather than assumed:
/// `/proc/<pid>/stat` reports RSS in pages and never reports the page
/// size, so a hardcoded 4096 fabricates the metric on hosts with 16
/// KiB or 64 KiB pages while `missing` claims nothing is missing.
#[cfg(not(windows))]
fn page_size() -> u64 {
    rustix::param::page_size() as u64
}

/// Windows has no `/proc`: `snapshot_tree` reports every process metric
/// missing from its unreadable proc directory before a stat row can be
/// parsed. The fallback only keeps a synthetic proc fixture compiling.
#[cfg(windows)]
fn page_size() -> u64 {
    4096
}

/// Parses `/proc/<pid>/stat`: comm may contain spaces/parens, so split
/// around the last `)`.
fn parse_stat(body: &str) -> Option<(u32, u64, u64, u64)> {
    let end = body.rfind(')')?;
    let after = body.get(end + 1..)?;
    let fields: Vec<&str> = after.split_whitespace().collect();
    // After comm: state(0) ppid(1) ... utime(11) stime(12) ... num_threads(17) ... rss(21).
    if fields.len() < 22 {
        return None;
    }
    let ppid = fields[1].parse::<u32>().ok()?;
    let utime = fields[11].parse::<u64>().ok()?;
    let stime = fields[12].parse::<u64>().ok()?;
    let threads = fields[17].parse::<u64>().ok()?;
    // A parse failure is NOT a measurement of zero.
    //
    // `unwrap_or(0)` turned a garbled or negative rss field into
    // `Some(0)`, so the snapshot reported a real 0 bytes for a live
    // tree and recorded nothing in `missing` — exactly the
    // "small vs not measured" confusion this crate exists to prevent.
    // A field this function cannot read makes the caller record the
    // metric as missing instead.
    let rss_pages = match fields[21].parse::<i64>() {
        Ok(pages) if pages >= 0 => pages as u64,
        // The kernel reports a negative rss for a zombie; that is a
        // real observation of "no resident memory", not a parse
        // failure, so it stays a genuine 0 (the recorded contract
        // for this arm), and only an unparseable field is missing.
        Ok(_) => 0,
        Err(_) => return None,
    };
    Some((ppid, threads, utime.saturating_add(stime), rss_pages))
}

fn read_name(proc_dir: &Path, pid: u32) -> String {
    let comm =
        std::fs::read_to_string(proc_dir.join(pid.to_string()).join("comm")).unwrap_or_default();
    let name = comm.trim();
    if name.is_empty() {
        "unknown".to_string()
    } else {
        name.to_string()
    }
}

fn count_fds(proc_dir: &Path, pid: u32) -> Option<u64> {
    let entries = std::fs::read_dir(proc_dir.join(pid.to_string()).join("fd")).ok()?;
    let mut count = 0u64;
    for entry in entries {
        // An unreadable entry means this count is INCOMPLETE. Reporting
        // the partial number as exact published a plausible-but-wrong fd
        // figure with `missing` clean; `None` makes the caller record the
        // metric as missing, which is the honest answer.
        if entry.is_err() {
            return None;
        }
        count += 1;
    }
    Some(count)
}

/// Snapshots the owned tree under `proc_dir` rooted at `root_pid`.
///
/// Per-metric probe results are only counted as `missing` when the
/// process they belong to lands in the owned tree. Walking every
/// pid in `/proc` (which is what this function does to find the
/// owned tree) is unavoidable, but other users' processes and
/// kernel threads frequently have unreadable `/proc/<pid>/fd`
/// even on an honest host — those pids are not in the soak's
/// owned tree and reporting them as `missing: fds` would gate a
/// clean run false. The owned-tree filter is therefore applied
/// to the missing-probe set as well, so the `missing` list the
/// soak gate sees reflects only the probes the soak actually
/// depends on.
///
/// Three probe classes are tracked and owned-scoped:
///
/// - `fds` — `count_fds` returns `None` when `/proc/<pid>/fd`
///   is unreadable. Other users' fd tables hit this on an
///   honest host, so the gate must not be poisoned by them.
/// - `rss_bytes`, `cpu_ticks`, `threads` — the three fields
///   `parse_stat` returns from `/proc/<pid>/stat`. A pid whose
///   `stat` file is unreadable OR whose `stat` body fails to
///   parse is recorded as missing for all three, because the
///   per-pid sample is the only source for those fields and a
///   failed read or parse leaves none of them trustworthy.
/// - `tree` — the all-missing emission when the root pid is
///   not in the by-pid map. The owned set is seeded with
///   `root_pid` and grown by walking ppid links, so the seed
///   alone is non-empty even when no pid is reachable; the
///   unattributable case is therefore `by_pid` lacking
///   `root_pid`, not the owned set being empty.
pub fn snapshot_tree_with_proc(root_pid: u32, proc_dir: &Path) -> TreeSnapshot {
    let mut fds_missing_pids: HashSet<u32> = HashSet::new();
    // Pids whose `stat` is unreadable OR whose body fails
    // `parse_stat`. All three of `rss_bytes`, `cpu_ticks`, and
    // `threads` come from that one call, so a single failure
    // covers all three; the gate marks each string in
    // `missing` independently so a reader can tell which
    // probes were unmeasurable.
    let mut stat_missing_pids: HashSet<u32> = HashSet::new();
    let mut by_pid: HashMap<u32, (u32, ProcessSample)> = HashMap::new();

    let entries = std::fs::read_dir(proc_dir);
    if entries.is_err() {
        return empty(
            root_pid,
            HashSet::from(["tree", "threads", "fds", "rss_bytes", "cpu_ticks"]),
        );
    }
    let mut any_stat = false;
    let mut enumeration_failed = false;
    for entry in entries.expect("proc dir readable") {
        let entry = match entry {
            Ok(entry) => entry,
            // A readdir error (a mid-stream I/O failure, not a
            // per-pid race) must not be silently dropped: the
            // tree walk would publish an exact-looking partial
            // tree. It marks the tree missing instead.
            Err(_) => {
                enumeration_failed = true;
                continue;
            }
        };
        let pid: u32 = match entry.file_name().to_string_lossy().parse() {
            Ok(pid) => pid,
            Err(_) => continue,
        };
        let stat_path = proc_dir.join(pid.to_string()).join("stat");
        let body = match std::fs::read_to_string(&stat_path) {
            Ok(body) => body,
            Err(_) => {
                // A pid that vanished between the directory
                // listing and the stat read is a scan race, not
                // a missing measurement: only a still-present
                // pid with an unreadable stat counts.
                if std::fs::metadata(proc_dir.join(pid.to_string())).is_ok() {
                    stat_missing_pids.insert(pid);
                }
                continue;
            }
        };
        let Some((ppid, threads, ticks, rss_pages)) = parse_stat(&body) else {
            stat_missing_pids.insert(pid);
            continue;
        };
        any_stat = true;
        let fds = count_fds(proc_dir, pid);
        if fds.is_none() {
            fds_missing_pids.insert(pid);
        }
        by_pid.insert(
            pid,
            (
                ppid,
                ProcessSample {
                    pid,
                    ppid,
                    threads: Some(threads),
                    fds,
                    rss_bytes: Some(rss_pages.saturating_mul(page_size())),
                    cpu_ticks: Some(ticks),
                    name: read_name(proc_dir, pid),
                },
            ),
        );
    }
    if !any_stat {
        return empty(
            root_pid,
            HashSet::from(["tree", "threads", "fds", "rss_bytes", "cpu_ticks"]),
        );
    }

    // Attribute descendants of root_pid (inclusive) via ppid links.
    // The owned set is seeded with `root_pid` and only grows via
    // `owned.insert(*pid)`, so it is structurally non-empty; the
    // unattributable-root case is therefore detected as
    // `!by_pid.contains_key(&root_pid)` (root had no readable
    // stat, so it was never inserted into the map and the
    // ppid-chain walk never reaches any descendant).
    let mut owned: HashSet<u32> = HashSet::from([root_pid]);
    let mut grown = true;
    while grown {
        grown = false;
        for (pid, (ppid, _)) in &by_pid {
            if owned.contains(ppid) && owned.insert(*pid) {
                grown = true;
            }
        }
    }
    // Missing-probe set: only count probes that belong to owned
    // pids. `/proc` lists every visible process; non-owned
    // processes regularly have unreadable per-pid subdirs (other
    // users' fd tables, kernel threads with no /fd, etc.) and
    // those are not the soak's problem. The owned tree is built
    // from pids whose `stat` is readable, so an owned pid that
    // misses a probe is the only signal the soak depends on.
    let mut missing: HashSet<&'static str> = HashSet::new();
    if !by_pid.contains_key(&root_pid) {
        // The root pid's `stat` is unreadable or unparseable:
        // the snapshotter cannot attribute any descendant
        // (children whose stat is readable will not be reached
        // by the ppid-chain walk because the chain does not
        // start at any reachable pid). The full
        // all-missing emission is the only honest signal.
        missing.extend(["tree", "threads", "fds", "rss_bytes", "cpu_ticks"]);
    } else {
        if enumeration_failed {
            // The listing itself failed mid-stream: the walk
            // cannot vouch for the tree it published.
            missing.insert("tree");
        }
        if fds_missing_pids.iter().any(|pid| owned.contains(pid)) {
            missing.insert("fds");
        }
        if !stat_missing_pids.is_empty() {
            // A live pid whose stat is unreadable: its ppid is
            // unknown, so it can be neither attributed nor
            // cleared, and its descendants' chains are broken.
            // The old guard asked whether the pid was in the
            // owned set — structurally unreachable, since the
            // pid never entered the map the set grows from — so
            // a partial tree published with missing empty.
            // The exited-pid race is already filtered above, so
            // whatever remains is a genuinely partial tree.
            missing.insert("threads");
            missing.insert("rss_bytes");
            missing.insert("cpu_ticks");
        }
    }
    let mut processes: Vec<ProcessSample> = by_pid
        .into_values()
        .map(|(_, sample)| sample)
        .filter(|sample| owned.contains(&sample.pid))
        .collect();
    processes.sort_by_key(|sample| sample.pid);
    let total_rss_bytes = processes.iter().filter_map(|p| p.rss_bytes).sum();
    let mut missing: Vec<&'static str> = missing.into_iter().collect();
    missing.sort_unstable();
    TreeSnapshot {
        root_pid,
        processes,
        missing,
        total_rss_bytes,
    }
}

fn empty(root_pid: u32, missing: HashSet<&'static str>) -> TreeSnapshot {
    let mut missing: Vec<&'static str> = missing.into_iter().collect();
    missing.sort_unstable();
    TreeSnapshot {
        root_pid,
        processes: Vec::new(),
        missing,
        total_rss_bytes: 0,
    }
}

/// Snapshots the owned tree of this process from the live `/proc`.
pub fn snapshot_tree(root_pid: u32) -> TreeSnapshot {
    snapshot_tree_with_proc(root_pid, Path::new("/proc"))
}

/// CPU activity between two snapshots of the same tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CpuSample {
    pub pid: u32,
    /// Ticks accrued between `before` and `after`.
    pub delta_ticks: u64,
    /// True when no ticks accrued: the process was idle.
    pub idle: bool,
}

/// Attributes CPU activity over an interval: pids present in both
/// snapshots with accrued ticks are busy; zero-delta pids are idle.
/// Pids seen in only one snapshot, or lacking tick readings, are
/// omitted rather than guessed at. A tick reading that went backwards
/// is omitted the same way: the pid was reused or the counter reset,
/// and calling that "idle" would tell the soak that a busy window
/// accrued nothing.
pub fn cpu_delta(before: &TreeSnapshot, after: &TreeSnapshot) -> Vec<CpuSample> {
    let ticks: HashMap<u32, u64> = before
        .processes
        .iter()
        .filter_map(|p| p.cpu_ticks.map(|ticks| (p.pid, ticks)))
        .collect();
    let mut samples: Vec<CpuSample> = after
        .processes
        .iter()
        .filter_map(|p| {
            let (pid, now) = (p.pid, p.cpu_ticks?);
            let then = ticks.get(&pid)?;
            let delta = now.checked_sub(*then)?;
            Some(CpuSample {
                pid,
                delta_ticks: delta,
                idle: delta == 0,
            })
        })
        .collect();
    samples.sort_by_key(|sample| sample.pid);
    samples
}

/// Reads user+system ticks for exactly `pids` (no tree walk).
///
/// Full [`snapshot_tree`] scans cost milliseconds of CPU; using one
/// to bound an idle window would bill the apparatus to the subject.
/// Exited or unreadable pids yield `None` and are omitted downstream.
pub fn sample_ticks(pids: &[u32]) -> Vec<(u32, Option<u64>)> {
    sample_ticks_with_proc(pids, Path::new("/proc"))
}

/// [`sample_ticks`] against an override proc root (tests).
pub fn sample_ticks_with_proc(pids: &[u32], proc_dir: &Path) -> Vec<(u32, Option<u64>)> {
    pids.iter()
        .map(|pid| {
            let ticks = std::fs::read_to_string(proc_dir.join(pid.to_string()).join("stat"))
                .ok()
                .and_then(|body| parse_stat(&body))
                .map(|(_, _, ticks, _)| ticks);
            (*pid, ticks)
        })
        .collect()
}

/// This process's pid (read from `/proc/self`).
pub fn current_pid() -> u32 {
    std::process::id()
}
