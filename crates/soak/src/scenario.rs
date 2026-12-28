//! Scenario runner: sustained load, lag/resync observation,
//! snapshot failure, and quota saturation under one report.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use corelib::envelope::{encode_envelope, EventEnvelope, EventKind};
use corelib::journal::ReplayItem;
use corelib::quota::{QuotaConfig, QuotaLedger};
use corelib::segments::{LockedSegmentWriter, SegmentConfig};
use corelib::snapshots::{CoreResumeState, PublishOutcome, SnapshotConfig, SnapshotStore};
use corelib::versioning::SchemaVersion;
use corelib::writer::WriteMode;
use corelib::{BranchId, Sequence, SessionId};
use observe::process::{sample_ticks, snapshot_tree};
use observe::session::snapshot_storage;
use supervise::{SuperviseConfig, Supervisor};

use crate::report::ScenarioReport;
use crate::thresholds::Thresholds;

/// ticks per second on Linux (`USER_HZ`); documented, not probed.
const TICKS_PER_SECOND: f64 = 100.0;
/// Quiescent window for the idle-CPU measurement.
///
/// Design amendment (EVE-71 beta exit): 500ms resolved one scheduler
/// tick (10ms at USER_HZ=100) as 2.0%, so a single quantum of kernel
/// accounting noise breached the unchanged 1.0% threshold (observed
/// twice: exactly 1 tick, all other verdicts green across ~370
/// iters). At 2000ms one tick reads 0.5% and the 1.0% threshold
/// keeps its meaning; sustained activity (>=2 ticks / 2s) still
/// fails. Threshold value untouched — only the apparatus resolution.
const QUIESCE: Duration = Duration::from_millis(2000);

/// One soak scenario configuration.
#[derive(Debug, Clone, Copy)]
pub struct Scenario {
    /// Report name (`single-plugin-baseline`, `multi-plugin-slow-observer`).
    pub name: &'static str,
    /// Supervised `fixture-good` plugins under load.
    pub plugins: usize,
    /// Sustained echo calls (round-robin across plugins).
    pub ops: usize,
    /// Session quota budget in bytes (saturation phase fills it).
    pub quota_budget: u64,
    /// Slow lagging observer replays interleaved with the load.
    pub slow_observer: bool,
}

impl Scenario {
    /// Single-plugin baseline from the M6 plan.
    pub const BASELINE: Self = Self {
        name: "single-plugin-baseline",
        plugins: 1,
        ops: 200,
        quota_budget: 1 << 18,
        slow_observer: false,
    };

    /// Multi-plugin run with a slow observer from the M6 plan.
    pub const MULTI_SLOW: Self = Self {
        name: "multi-plugin-slow-observer",
        plugins: 3,
        ops: 300,
        quota_budget: 1 << 18,
        slow_observer: true,
    };
}

fn scratch(name: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock readable")
        .as_nanos();
    std::env::temp_dir().join(format!("eve50-{name}-{}-{nanos}", std::process::id()))
}

fn fixture_good() -> PathBuf {
    let exe = std::env::current_exe().expect("test executable path");
    let dir = exe.parent().expect("executable dir");
    // Test binaries live in <profile>/deps (two levels up to the
    // profile dir); src/bin runners live directly in <profile>.
    // Probe both, take the first hit.
    for base in [dir.parent(), Some(dir)].into_iter().flatten() {
        let bin = base.join("fixture-good");
        if bin.is_file() {
            return bin;
        }
    }
    panic!("fixture-good built next to the runner");
}

fn supervise_config() -> SuperviseConfig {
    SuperviseConfig {
        handshake_deadline: Duration::from_secs(5),
        shutdown_grace: Duration::from_secs(1),
        stderr_cap_bytes: 4096,
        max_restarts: 0,
        restart_base: Duration::ZERO,
        restart_max: Duration::ZERO,
    }
}

fn envelope(
    session: &SessionId,
    branch: &BranchId,
    sequence: u64,
    kind: EventKind,
    plugin: Option<corelib::PluginId>,
    payload: Vec<u8>,
) -> Vec<u8> {
    encode_envelope(&EventEnvelope {
        session: session.clone(),
        branch: branch.clone(),
        sequence: Sequence::new(sequence).expect("sequence nonzero"),
        parent: sequence.checked_sub(1).and_then(|s| Sequence::new(s).ok()),
        kind,
        call: None,
        // Custom entries carry plugin provenance: the journal refuses
        // orphan custom state (`MissingPlugin`).
        plugin,
        schema: SchemaVersion::V0,
        payload,
    })
    .into_bytes()
}

fn replay_payloads(writer: &mut LockedSegmentWriter) -> Vec<(u64, Vec<u8>)> {
    let mut out = Vec::new();
    writer
        .replay(|item| {
            if let ReplayItem::Record(record) = item {
                out.push((
                    record.event().sequence.get(),
                    record.event().payload.clone(),
                ));
            }
            true
        })
        .expect("replay works");
    out
}

/// Runs one scenario end to end and returns its report.
pub fn run_scenario(scenario: Scenario) -> ScenarioReport {
    let thresholds = Thresholds::DECLARED;
    let root = scratch(scenario.name);
    let segments = root.join("segments");
    std::fs::create_dir_all(&segments).expect("segments dir");
    let session = SessionId::new(format!("soak-{}", scenario.name)).expect("session id");
    let branch = BranchId::new("b").expect("branch id");

    let mut writer = LockedSegmentWriter::create_or_recover_with_quota(
        &segments,
        session.clone(),
        WriteMode::Strict,
        SegmentConfig {
            max_segment_bytes: 1 << 16,
        },
        QuotaConfig {
            budget_bytes: scenario.quota_budget,
        },
    )
    .expect("writer opens")
    .0;

    // Supervised plugins under load.
    let program = fixture_good();
    let mut supervisor = Supervisor::new(supervise_config());
    let mut plugins = Vec::new();
    for index in 0..scenario.plugins {
        let id = corelib::PluginId::new(format!("soak-{index}")).expect("plugin id");
        supervisor
            .spawn(id.clone(), &program, &[])
            .expect("plugin spawns");
        plugins.push(id);
    }

    let call_deadline = Duration::from_secs(15);
    let mut accepted = 0u64;
    let mut rejected = 0u64;
    let mut first_rejection: Option<String> = None;
    let mut note_rejection = |reason: String| {
        rejected += 1;
        if first_rejection.is_none() {
            first_rejection = Some(reason);
        }
    };
    let mut next_seq = 1u64;
    let mut lag_observations = Vec::new();

    // Warmup, then the RSS/FD baseline past steady state.
    for index in 0..50 {
        let plugin = &plugins[index % plugins.len()];
        match supervisor.call(plugin, "tool/echo", b"{\"msg\":\"warm\"}", call_deadline) {
            Ok(Ok(_)) => accepted += 1,
            other => note_rejection(format!("warmup call failed: {other:?}")),
        }
    }
    let pid = std::process::id();
    let warm = snapshot_tree(pid);
    let rss_warm = warm.total_rss_bytes;
    // Silent-zero on a missing probe: a fully unreadable `/proc`
    // returns `total_rss_bytes = 0` and `warm.missing` non-empty,
    // and the `.unwrap_or(0)` here is correct because the gate
    // is upstream — `ScenarioReport::evaluate`
    // (`crates/soak/src/report.rs`) cross-links the resource
    // verdicts with `missing`, where `missing` is the union of
    // `warm.missing`, `end.missing`, `before.missing`, and any
    // per-pid tick-Nones from `sample_ticks` (built by
    // `union_missing` at the call site). The gate fails the
    // run when the union is non-empty. The fallback to 0 is the
    // honest "we did not measure" value the gate then refuses to
    // count as a pass.
    let fds_start = warm
        .processes
        .iter()
        .find(|p| p.pid == pid)
        .and_then(|p| p.fds)
        .unwrap_or(0);

    // Sustained load: echo calls journaled as messages, unique
    // noncompactable custom state every tenth op.
    for index in 0..scenario.ops {
        let plugin = &plugins[index % plugins.len()];
        let params = format!("{{\"msg\":\"op-{index}\"}}");
        match supervisor.call(plugin, "tool/echo", params.as_bytes(), call_deadline) {
            Ok(Ok(bytes)) => {
                let raw = envelope(&session, &branch, next_seq, EventKind::Message, None, bytes);
                match writer.append(&raw) {
                    Ok(_) => {
                        accepted += 1;
                        next_seq += 1;
                    }
                    Err(error) => note_rejection(format!("append seq {next_seq}: {error}")),
                }
            }
            other => note_rejection(format!("load call op-{index}: {other:?}")),
        }
        if index % 10 == 0 {
            let raw = envelope(
                &session,
                &branch,
                next_seq,
                EventKind::Custom,
                Some(plugin.clone()),
                format!("custom-unique-{index}").into_bytes(),
            );
            match writer.append(&raw) {
                Ok(_) => {
                    accepted += 1;
                    next_seq += 1;
                }
                Err(error) => note_rejection(format!("custom seq {next_seq}: {error}")),
            }
        }
        // Slow observer: lagging replay interleaved with the load,
        // then convergence against the final replay (resync).
        if scenario.slow_observer && index % 20 == 0 {
            let seen = replay_payloads(&mut writer);
            std::thread::sleep(Duration::from_millis(1));
            lag_observations.push(seen.len() as u64);
        }
    }

    // End-of-load resource capture (children still alive).
    let end = snapshot_tree(pid);
    let rss_end = end.total_rss_bytes;
    // Silent-zero on a missing probe: a fully unreadable `/proc`
    // sets `rss_warm = 0`, so the `if rss_warm == 0 { 0.0 }` arm
    // fires here, and the run would otherwise compare `0.0 < 10.0`
    // and pass. The gate that catches this is upstream in
    // `ScenarioReport::evaluate`
    // (`crates/soak/src/report.rs`): the `rss_growth` verdict
    // is now `rss_measured && rss_growth_pct < threshold`, where
    // `rss_measured = !end.missing.contains(&"rss_bytes")`. The
    // `0.0` value below is the honest "we did not measure"
    // placeholder the gate then refuses to count.
    let rss_growth_pct = if rss_warm == 0 {
        0.0
    } else {
        (rss_end.saturating_sub(rss_warm) as f64) * 100.0 / (rss_warm as f64)
    };
    let fds_end = end
        .processes
        .iter()
        .find(|p| p.pid == pid)
        .and_then(|p| p.fds)
        .unwrap_or(0);
    // Silent-zero on a missing probe: `count_fds` returning `None`
    // for the root pid flips `fds_start`/`fds_end` to 0 and
    // `fd_growth` to 0, so the run would otherwise compare
    // `0 <= 0` and pass. The gate that catches this is upstream
    // in `ScenarioReport::evaluate`: the `fds_flat` verdict is
    // now `fds_measured && fd_growth <= threshold`, where
    // `fds_measured = !end.missing.contains(&"fds")` and the
    // missing list is owned-tree-scoped in
    // `snapshot_tree_with_proc` (`crates/observe/src/process.rs`).
    let fd_growth = fds_end.saturating_sub(fds_start) as i64;

    // Quiescent window: owned-tree CPU while nothing is asked to work.
    // The settle sleep lets tickless kernels flush load-phase
    // accounting before the window opens, so the delta is idle truth.
    std::thread::sleep(QUIESCE);
    let before = snapshot_tree(pid);
    // Idle window uses the lightweight tick sampler: a full tree scan
    // costs ~30ms of CPU and would bill the apparatus to the subject.
    // Silent-zero on a missing probe: a fully unreadable `/proc`
    // returns `before.processes = []` and `before.missing` non-empty,
    // so `owned` is empty, the tick delta is 0, and `idle_cpu_pct`
    // would otherwise be 0.0 and compare `0.0 < 1.0` to pass. The
    // gate that catches this is upstream in
    // `ScenarioReport::evaluate`: the `idle_cpu` verdict is now
    // `cpu_measured && idle_cpu_pct < threshold`, where
    // `cpu_measured = !missing.contains(&"cpu_ticks")` and
    // `missing` is the union of `warm.missing`, `end.missing`,
    // `before.missing`, and any per-pid tick-Nones from
    // `sample_ticks` (built by `union_missing` further below).
    // The `before` snapshot's missing list is the direct signal
    // for the idle window; the tick-Nones add an extra signal
    // for pids whose `stat` was readable in `before.processes`
    // but whose tick sample was unreadable in either window.
    // The 0.0 below is the honest "we did not measure"
    // placeholder the gate then refuses to count.
    let owned: Vec<u32> = before.processes.iter().map(|p| p.pid).collect();
    let ticks_before = sample_ticks(&owned);
    std::thread::sleep(QUIESCE);
    let ticks_after = sample_ticks(&owned);
    let mut delta = 0u64;
    for ((_, was), (_, now)) in ticks_before.iter().zip(ticks_after.iter()) {
        if let (Some(was), Some(now)) = (was, now) {
            delta += now.saturating_sub(*was);
        }
    }
    // Fraction of one core accrued while idle, in percent.
    let idle_cpu_pct = (delta as f64) / TICKS_PER_SECOND / QUIESCE.as_secs_f64() * 100.0;

    let missing = union_missing(&warm, &end, &before, &ticks_before, &ticks_after);

    // Snapshot failure first: oversize skips before any I/O.
    let store = SnapshotStore::open(&root.join("core.snapshots")).expect("store opens");
    let mut ledger = QuotaLedger::scan(
        QuotaConfig {
            budget_bytes: scenario.quota_budget,
        },
        &root,
    )
    .expect("ledger scans");
    let covered = Sequence::new(next_seq - 1).expect("coverage nonzero");
    let state = CoreResumeState {
        covered,
        calls: Vec::new(),
        relaxed: false,
    };
    let skipped = store
        .publish(
            &state,
            &session,
            &branch,
            SnapshotConfig {
                max_snapshot_bytes: 1,
            },
            &mut ledger,
        )
        .expect("oversize publish returns");
    let snapshot_failed_safely = matches!(skipped, PublishOutcome::SkippedOversize { .. });
    let skipped_bytes = match skipped {
        PublishOutcome::SkippedOversize { bytes } => bytes,
        PublishOutcome::Published { .. } => 0,
    };
    // Real snapshot for size evidence.
    let published = store
        .publish(
            &state,
            &session,
            &branch,
            SnapshotConfig {
                max_snapshot_bytes: 1 << 20,
            },
            &mut ledger,
        )
        .expect("snapshot publishes");
    let snapshot_bytes = std::fs::read_dir(root.join("core.snapshots"))
        .expect("snapshot dir")
        .flatten()
        .filter_map(|e| e.metadata().ok())
        .map(|m| m.len())
        .sum::<u64>();
    let snapshot_published = matches!(published, PublishOutcome::Published { .. });
    // Quota saturation: unique custom state until the next append is
    // refused. Rejection stops work; history is never deleted.
    let mut saturation_rejections = 0u64;
    let mut fill = 0u64;
    loop {
        let raw = envelope(
            &session,
            &branch,
            next_seq,
            EventKind::Custom,
            Some(plugins[0].clone()),
            format!("saturate-{fill}").into_bytes(),
        );
        match writer.append(&raw) {
            Ok(_) => {
                accepted += 1;
                next_seq += 1;
                fill += 1;
            }
            Err(_) => {
                saturation_rejections += 1;
                rejected += 1;
                break;
            }
        }
        if fill > 1_000_000 {
            panic!("quota never saturated: budget accounting broken");
        }
    }
    let storage_total = writer.quota_total();

    // State preservation: reopen, replay dense and byte-exact.
    let acknowledged = replay_payloads(&mut writer);
    drop(writer);
    let (mut reopened, _) = LockedSegmentWriter::create_or_recover_with_quota(
        &segments,
        session.clone(),
        WriteMode::Strict,
        SegmentConfig {
            max_segment_bytes: 1 << 16,
        },
        QuotaConfig {
            budget_bytes: scenario.quota_budget,
        },
    )
    .expect("reopens");
    let after_reopen = replay_payloads(&mut reopened);
    let dense = after_reopen
        .iter()
        .enumerate()
        .all(|(index, (sequence, _))| *sequence == index as u64 + 1);
    let state_survived =
        after_reopen == acknowledged && after_reopen.len() == (next_seq - 1) as usize && dense;
    let high = reopened.high_water().map(|s| s.get()).unwrap_or(0);
    drop(reopened);

    // Observer convergence: every lagging view is a prefix of truth.
    let observer_converged = lag_observations
        .iter()
        .all(|seen| *seen <= after_reopen.len() as u64);

    // Storage evidence via the EVE-49 harness.
    //
    // This is the INDEPENDENT measurement: it walks the tree and adds
    // up what is actually on disk, where `writer.quota_total()` only
    // reports the ledger's own bookkeeping against the same budget it
    // enforces. Gating on the ledger alone is self-referential — the
    // ledger charging itself correctly proves nothing about the bytes
    // on disk, so segments could overrun Q while the row still passed.
    // The scan is gated alongside the ledger now, and a refused scan is
    // a failure rather than a display string: silence is not health.
    let scan = snapshot_storage(&root, scenario.quota_budget, 0);
    let on_disk_within_budget = match &scan {
        Ok(s) => {
            let used = s.bytes.segments
                + s.bytes.recovery
                + s.bytes.locks
                + s.bytes.snapshots
                + s.bytes.temp
                + s.bytes.caches
                + s.bytes.inbox
                + s.bytes.assets
                + s.bytes.tool_results;
            used + s.reserved_bytes <= scenario.quota_budget
        }
        Err(_) => false,
    };
    // The ledger's own answer AND the independent scan. Both must hold:
    // either one alone leaves a hole — the ledger is self-referential,
    // the scan can refuse.
    let within_budget = storage_total <= scenario.quota_budget && on_disk_within_budget;
    let storage = scan
        .map(|s| {
            format!(
                "segments={} recovery={} locks={} snapshots={} temp={} caches={} inbox={} assets={} tool_results={} reserved={}",
                s.bytes.segments,
                s.bytes.recovery,
                s.bytes.locks,
                s.bytes.snapshots,
                s.bytes.temp,
                s.bytes.caches,
                s.bytes.inbox,
                s.bytes.assets,
                s.bytes.tool_results,
                s.reserved_bytes,
            )
        })
        .unwrap_or_else(|e| format!("scan refused: {e}"));

    // Keep the root for forensics when requested (default: removed).
    if std::env::var("WISP_SOAK_KEEP").is_ok() {
        eprintln!("soak root kept: {}", root.display());
    }
    // Clean shutdown: every child exits 0 on stdin EOF.
    let shutdowns = supervisor.shutdown_all();
    let clean_shutdown = shutdowns.iter().all(|r| r.status == Some(0));
    if std::env::var("WISP_SOAK_KEEP").is_err() {
        let _ = std::fs::remove_dir_all(&root);
    }

    // The `end.missing` here is the load-bearing argument: a
    // probe-level failure (e.g. unreadable `/proc` returning
    // `missing = ["tree", "threads", "fds", "rss_bytes",
    // "cpu_ticks"]`, or a per-metric `count_fds` failure) is
    // propagated to `ScenarioReport::evaluate`, which cross-links
    // the three resource verdicts with the missing list and
    // refuses to print `overall: pass` on a run that did not
    // measure. The missing list is owned-tree-scoped in
    // `snapshot_tree_with_proc`
    // (`crates/observe/src/process.rs`) so foreign unreadable
    // fd tables on an honest host do not poison the gate.
    ScenarioReport::evaluate(
        scenario.name,
        thresholds,
        accepted,
        rejected,
        saturation_rejections,
        rss_growth_pct,
        idle_cpu_pct,
        fd_growth,
        storage_total,
        scenario.quota_budget,
        within_budget,
        state_survived,
        high,
        snapshot_failed_safely,
        skipped_bytes,
        snapshot_published,
        snapshot_bytes,
        observer_converged,
        clean_shutdown,
        storage,
        first_rejection,
        missing,
    )
}

/// Human-readable scenario names for the report index.
pub fn scenario_names() -> [&'static str; 2] {
    [Scenario::BASELINE.name, Scenario::MULTI_SLOW.name]
}

/// Locates the sibling `fixture-good` binary (workspace builds every
/// bin before running any test).
pub fn fixture_good_path() -> PathBuf {
    fixture_good()
}

/// Exposes the segments dir helper for report tests.
pub fn _segments_dir(root: &Path) -> PathBuf {
    root.join("segments")
}

/// Unions every probe-failure signal the soak scenario can
/// produce into the single `Vec<&'static str>` the gate
/// consumes. The scenario takes three snapshots — `warm`
/// (post-warmup baseline), `end` (close of load), and
/// `before` (open of the idle window) — and the
/// `sample_ticks` calls in the idle window. Each can fail
/// independently: a transient `/proc` hiccup, a child that
/// exits between snapshots, a `parse_stat` regression, a
/// per-pid tick-read failure. Only the union covers the
/// audit's failure sequence, because any one of them can
/// set a measurement to the silent-zero placeholder
/// (`rss_warm = 0`, `fds_start = 0`, `fds_end = 0`, `delta
/// = 0`, `idle_cpu_pct = 0.0`) that the gate must then
/// refuse to count as a pass.
///
/// The tick path's per-pid `None`s are added too: a pid
/// whose tick sample is unreadable in either the before or
/// after window contributes 0 to the idle delta and would
/// otherwise silently pass with `idle_cpu_pct = 0.0`. The
/// output is sorted so the rendered `missing: ...` line is
/// stable for tests and reviewer eyes, and the duplicates
/// that come from three snapshots agreeing on the same
/// probe name are collapsed.
pub fn union_missing(
    warm: &observe::process::TreeSnapshot,
    end: &observe::process::TreeSnapshot,
    before: &observe::process::TreeSnapshot,
    ticks_before: &[(u32, Option<u64>)],
    ticks_after: &[(u32, Option<u64>)],
) -> Vec<&'static str> {
    let mut missing: BTreeSet<&'static str> = BTreeSet::new();
    missing.extend(warm.missing.iter().copied());
    missing.extend(end.missing.iter().copied());
    missing.extend(before.missing.iter().copied());
    for ((_, was), (_, now)) in ticks_before.iter().zip(ticks_after.iter()) {
        if was.is_none() || now.is_none() {
            // A pid whose tick sample was unreadable in
            // either window: the per-pid cpu_ticks probe is
            // not trustworthy for that pid, and the soak's
            // idle delta is a partial sum over the owned
            // tree. The gate must see the missing signal.
            missing.insert("cpu_ticks");
        }
    }
    missing.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::union_missing;
    use observe::process::TreeSnapshot;

    fn empty_snapshot() -> TreeSnapshot {
        TreeSnapshot {
            root_pid: 1,
            processes: Vec::new(),
            missing: Vec::new(),
            total_rss_bytes: 0,
        }
    }

    /// The audit's named failure sequence on a single snapshot
    /// is preserved by the union: a `warm` failure alone is
    /// enough to fail the gate even if `end` and `before`
    /// come back clean.
    #[test]
    fn a_warm_snapshot_failure_alone_makes_the_gate_fail() {
        let warm = TreeSnapshot {
            missing: vec!["rss_bytes", "fds", "cpu_ticks", "threads", "tree"],
            ..empty_snapshot()
        };
        let end = empty_snapshot();
        let before = empty_snapshot();
        let missing = union_missing(&warm, &end, &before, &[], &[]);
        assert!(
            missing.contains(&"rss_bytes"),
            "warm's rss_bytes failure surfaces in the union: {missing:?}"
        );
        assert!(
            missing.contains(&"fds"),
            "warm's fds failure surfaces in the union: {missing:?}"
        );
        assert!(
            !missing.is_empty(),
            "the union of one failing snapshot is non-empty: {missing:?}"
        );
    }

    /// The idle path's per-pid tick-None is a probe failure
    /// even when no `TreeSnapshot` was missing. The audit
    /// specifically names the path: `sample_ticks` returning
    /// `None` for a pid leaves `delta` unchanged, and the
    /// gate must see the missing signal.
    #[test]
    fn a_tick_none_in_either_window_marks_cpu_ticks_missing() {
        let warm = empty_snapshot();
        let end = empty_snapshot();
        let before = empty_snapshot();
        // The before window reads the root pid successfully;
        // the after window cannot (e.g. the pid exited
        // between snapshots, or `/proc/<pid>/stat` became
        // unreadable).
        let ticks_before: Vec<(u32, Option<u64>)> = vec![(42, Some(10))];
        let ticks_after: Vec<(u32, Option<u64>)> = vec![(42, None)];
        let missing = union_missing(&warm, &end, &before, &ticks_before, &ticks_after);
        assert!(
            missing.contains(&"cpu_ticks"),
            "tick None in the after window surfaces as missing: {missing:?}"
        );
    }

    /// Symmetric to the after-None case: a tick None in the
    /// before window alone is enough to surface the missing
    /// signal. The two `Option`s are independently
    /// trustworthy, so the union is conservative on either
    /// side.
    #[test]
    fn a_tick_none_in_the_before_window_alone_marks_cpu_ticks_missing() {
        let warm = empty_snapshot();
        let end = empty_snapshot();
        let before = empty_snapshot();
        let ticks_before: Vec<(u32, Option<u64>)> = vec![(42, None)];
        let ticks_after: Vec<(u32, Option<u64>)> = vec![(42, Some(15))];
        let missing = union_missing(&warm, &end, &before, &ticks_before, &ticks_after);
        assert!(
            missing.contains(&"cpu_ticks"),
            "tick None in the before window surfaces as missing: {missing:?}"
        );
    }

    /// Three snapshots with disjoint missing lists: the union
    /// carries the full set. This is the cross-snapshot
    /// contract the audit names — a transient `warm`
    /// failure alone, a `before` failure alone, and a tick
    /// failure in the idle window all add up to a single
    /// load-bearing `missing` argument to the gate.
    #[test]
    fn the_union_collects_every_signal_across_all_three_snapshots_and_ticks() {
        let warm = TreeSnapshot {
            missing: vec!["rss_bytes"],
            ..empty_snapshot()
        };
        let end = TreeSnapshot {
            missing: vec!["fds"],
            ..empty_snapshot()
        };
        let before = TreeSnapshot {
            missing: vec!["threads"],
            ..empty_snapshot()
        };
        let ticks_before: Vec<(u32, Option<u64>)> = vec![(7, Some(1))];
        let ticks_after: Vec<(u32, Option<u64>)> = vec![(7, None)];
        let missing = union_missing(&warm, &end, &before, &ticks_before, &ticks_after);
        assert!(missing.contains(&"rss_bytes"), "warm signal: {missing:?}");
        assert!(missing.contains(&"fds"), "end signal: {missing:?}");
        assert!(missing.contains(&"threads"), "before signal: {missing:?}");
        assert!(missing.contains(&"cpu_ticks"), "tick signal: {missing:?}");
        assert_eq!(missing.len(), 4, "no spurious duplicates: {missing:?}");
    }

    /// A clean run on an honest host produces an empty
    /// union: every snapshot is clean, every tick sample
    /// reads back `Some(_)`, the gate sees an empty
    /// `missing` and passes on the missing-axis as well as
    /// the threshold axis.
    #[test]
    fn a_clean_run_unions_to_an_empty_missing_list() {
        let warm = empty_snapshot();
        let end = empty_snapshot();
        let before = empty_snapshot();
        let ticks_before: Vec<(u32, Option<u64>)> = vec![(1, Some(10)), (2, Some(20))];
        let ticks_after: Vec<(u32, Option<u64>)> = vec![(1, Some(11)), (2, Some(22))];
        let missing = union_missing(&warm, &end, &before, &ticks_before, &ticks_after);
        assert!(missing.is_empty(), "clean run -> empty union: {missing:?}");
    }
}
