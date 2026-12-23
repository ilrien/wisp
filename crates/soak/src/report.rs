//! Soak reports: thresholds first, then measurements, then verdicts.
//!
//! The declaration block is rendered from
//! [`Thresholds::DECLARED`](crate::thresholds::Thresholds) before any
//! measurement is taken. Verdicts compare measured values against
//! those declared numbers; a breach fails the run.

use crate::thresholds::Thresholds;

/// Measured outcome of one scenario with threshold verdicts.
#[derive(Debug, Clone)]
pub struct ScenarioReport {
    pub name: &'static str,
    pub accepted: u64,
    pub rejected: u64,
    pub saturation_rejections: u64,
    pub rss_growth_pct: f64,
    pub idle_cpu_pct: f64,
    pub fd_growth: i64,
    pub storage_total: u64,
    pub quota_budget: u64,
    pub within_budget: bool,
    pub state_survived: bool,
    pub high_water: u64,
    pub snapshot_failed_safely: bool,
    pub snapshot_skipped_bytes: u64,
    pub snapshot_published: bool,
    pub snapshot_bytes: u64,
    pub observer_converged: bool,
    pub clean_shutdown: bool,
    pub storage_affribution: String,
    pub first_rejection: String,
    pub missing: Vec<&'static str>,
    /// One `(check, passed)` row per declared threshold.
    pub verdicts: Vec<(&'static str, bool)>,
}

impl ScenarioReport {
    /// Builds the report and evaluates every declared threshold.
    ///
    /// A measurement whose underlying probe failed is recorded as
    /// `missing` and propagated to the verdicts the audit requires
    /// to actually gate the run. The three resource verdicts
    /// (`rss_growth`, `idle_cpu`, `fds_flat`) cross-link with
    /// `missing`: if the per-metric probe that the verdict
    /// depends on was not measured, the verdict fails regardless
    /// of the numeric value. Without that cross-link, a host
    /// where `/proc` is unreadable would set `rss_warm = 0`,
    /// `rss_end = 0`, `fds_start = 0`, `fds_end = 0`, the owned
    /// tree empty (so `idle_cpu_pct = 0.0`), and every verdict
    /// would silently compare `0.0 < threshold` and pass. The
    /// final `missing_measurements` row reports whether any
    /// probe failed at all, so the report's
    /// `verdicts:` table is the single honesty surface.
    #[allow(clippy::too_many_arguments)]
    pub fn evaluate(
        name: &'static str,
        thresholds: Thresholds,
        accepted: u64,
        rejected: u64,
        saturation_rejections: u64,
        rss_growth_pct: f64,
        idle_cpu_pct: f64,
        fd_growth: i64,
        storage_total: u64,
        quota_budget: u64,
        within_budget: bool,
        state_survived: bool,
        high_water: u64,
        snapshot_failed_safely: bool,
        snapshot_skipped_bytes: u64,
        snapshot_published: bool,
        snapshot_bytes: u64,
        observer_converged: bool,
        clean_shutdown: bool,
        storage_affribution: String,
        first_rejection: Option<String>,
        missing: Vec<&'static str>,
    ) -> Self {
        // Probe-level gates: each resource verdict is honest only
        // when the probe that produced its measurement succeeded.
        // The three strings the soak scenario uses to mark a
        // missing probe are `rss_bytes`, `cpu_ticks`, and `fds`,
        // emitted by `snapshot_tree_with_proc` when `/proc` is
        // unreadable or per-metric probes return `None`. A `tree`
        // entry in `missing` means no process was reachable at
        // all, so every resource verdict that depends on the
        // owned tree fails too.
        let rss_measured = !missing.contains(&"rss_bytes") && !missing.contains(&"tree");
        let cpu_measured = !missing.contains(&"cpu_ticks") && !missing.contains(&"tree");
        let fds_measured = !missing.contains(&"fds") && !missing.contains(&"tree");
        let verdicts = vec![
            (
                "rss_growth",
                rss_measured && rss_growth_pct < thresholds.max_rss_growth_pct,
            ),
            (
                "idle_cpu",
                cpu_measured && idle_cpu_pct < thresholds.max_idle_cpu_pct,
            ),
            (
                "fds_flat",
                fds_measured && fd_growth <= thresholds.max_fd_growth,
            ),
            (
                "storage_within_budget",
                !thresholds.storage_within_budget || within_budget,
            ),
            (
                "saturation_rejects",
                !thresholds.saturation_must_reject || saturation_rejections > 0,
            ),
            (
                "state_survives",
                !thresholds.state_must_survive || state_survived,
            ),
            ("snapshot_fails_safe", snapshot_failed_safely),
            ("snapshot_publishes", snapshot_published),
            ("observer_converges", observer_converged),
            ("clean_shutdown", clean_shutdown),
            ("missing_measurements", missing.is_empty()),
        ];
        Self {
            name,
            accepted,
            rejected,
            saturation_rejections,
            rss_growth_pct,
            idle_cpu_pct,
            fd_growth,
            storage_total,
            quota_budget,
            within_budget,
            state_survived,
            high_water,
            snapshot_failed_safely,
            snapshot_skipped_bytes,
            snapshot_published,
            snapshot_bytes,
            observer_converged,
            clean_shutdown,
            storage_affribution,
            first_rejection: first_rejection.unwrap_or_else(|| "none".to_string()),
            missing,
            verdicts,
        }
    }

    /// True when every declared threshold and safety check passed.
    pub fn passed(&self) -> bool {
        self.verdicts.iter().all(|(_, ok)| *ok)
    }

    /// Full report text: declaration, measurements, verdicts.
    pub fn render(&self) -> String {
        let mut out = format!("soak scenario: {}\n", self.name);
        out.push_str(&Thresholds::DECLARED.render_declaration());
        out.push_str(&format!(
            "measurements:\n  accepted={} rejected={} saturation_rejections={}\n  rss_growth_pct={:.2} idle_cpu_pct={:.2} fd_growth={}\n  storage_total={} quota_budget={} within_budget={}\n  high_water={} state_survived={}\n  snapshot_skipped_bytes={} snapshot_failed_safely={}\n  snapshot_published={} snapshot_bytes={}\n  observer_converged={} clean_shutdown={}\n  storage: {}\n  first_rejection: {}\n  missing: {}\n",
            self.accepted,
            self.rejected,
            self.saturation_rejections,
            self.rss_growth_pct,
            self.idle_cpu_pct,
            self.fd_growth,
            self.storage_total,
            self.quota_budget,
            self.within_budget,
            self.high_water,
            self.state_survived,
            self.snapshot_skipped_bytes,
            self.snapshot_failed_safely,
            self.snapshot_published,
            self.snapshot_bytes,
            self.observer_converged,
            self.clean_shutdown,
            self.storage_affribution,
            self.first_rejection,
            if self.missing.is_empty() {
                "none".to_string()
            } else {
                self.missing.join(", ")
            },
        ));
        out.push_str("verdicts:\n");
        for (check, ok) in &self.verdicts {
            out.push_str(&format!(
                "  {check}: {}\n",
                if *ok { "pass" } else { "FAIL" }
            ));
        }
        out.push_str(&format!(
            "overall: {}\n",
            if self.passed() { "pass" } else { "FAIL" }
        ));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::thresholds::Thresholds;

    /// All measurements present, all values under threshold,
    /// every gate green. The baseline invariant mirrors the
    /// `all_good` fixture in `tests/beta_gate.rs` so a
    /// regression in either direction (numeric axis or
    /// missing-probe axis) shows up in the same shape.
    #[test]
    fn a_clean_run_passes_every_verdict() {
        let report = ScenarioReport::evaluate(
            "BASELINE",
            Thresholds::DECLARED,
            /* accepted */ 1_000,
            /* rejected */ 3,
            /* saturation_rejections */ 1,
            /* rss_growth_pct */ 1.0,
            /* idle_cpu_pct */ 0.5,
            /* fd_growth */ 0,
            /* storage_total */ 4_096,
            /* quota_budget */ 65_536,
            /* within_budget */ true,
            /* state_survived */ true,
            /* high_water */ 42,
            /* snapshot_failed_safely */ true,
            /* snapshot_skipped_bytes */ 0,
            /* snapshot_published */ true,
            /* snapshot_bytes */ 512,
            /* observer_converged */ true,
            /* clean_shutdown */ true,
            "segments:0".to_string(),
            None,
            Vec::new(),
        );
        assert!(report.passed(), "a clean run with no missing probes passes");
        assert!(
            report.missing.is_empty(),
            "no missing probes on a clean run"
        );
        for (name, ok) in &report.verdicts {
            assert!(*ok, "clean run verdict {name} should be pass, got FAIL");
        }
    }

    /// The exact case the audit names: a fully unreadable `/proc`
    /// means every probe failed, the per-metric measurements fall
    /// through to zero, and the three resource verdicts would
    /// silently compare `0.0 < threshold` and pass. After the
    /// fix, the `tree` entry in `missing` propagates to all
    /// three resource verdicts, the `missing_measurements`
    /// verdict row is FAIL, and the overall gate is FAIL.
    #[test]
    fn a_fully_unreadable_proc_makes_every_resource_verdict_fail() {
        let report = ScenarioReport::evaluate(
            "BASELINE",
            Thresholds::DECLARED,
            0,
            0,
            0,
            /* rss_growth_pct */ 0.0,
            /* idle_cpu_pct */ 0.0,
            /* fd_growth */ 0,
            0,
            0,
            false,
            false,
            0,
            true,
            0,
            true,
            0,
            true,
            true,
            "segments:0".to_string(),
            None,
            vec!["tree", "threads", "fds", "rss_bytes", "cpu_ticks"],
        );
        assert!(!report.passed(), "an unreadable /proc cannot pass the gate");
        let verdict_for = |name: &str| -> bool {
            report
                .verdicts
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, ok)| *ok)
                .expect("verdict row exists")
        };
        assert!(
            !verdict_for("rss_growth"),
            "rss_growth must fail when the tree probe failed"
        );
        assert!(
            !verdict_for("idle_cpu"),
            "idle_cpu must fail when the tree probe failed"
        );
        assert!(
            !verdict_for("fds_flat"),
            "fds_flat must fail when the tree probe failed"
        );
        assert!(
            !verdict_for("missing_measurements"),
            "missing_measurements is FAIL on a non-empty missing list"
        );
        let rendered = report.render();
        assert!(
            rendered.contains("overall: FAIL"),
            "the rendered report is FAIL: {rendered}"
        );
        assert!(
            rendered.contains("missing: tree, threads, fds, rss_bytes, cpu_ticks"),
            "the rendered report names every missing probe in input order: {rendered}"
        );
    }

    /// A per-metric probe returning `None` for FDs is reachable
    /// on a normal host. The audit's evidence names it
    /// specifically: `count_fds` returning `None` for the root
    /// pid flips `fds_start`/`fds_end` to 0 and `fds_flat`
    /// passes while `missing` says `fds`. The fix makes
    /// `fds_flat` fail on a single `fds` entry in `missing`,
    /// even when the other probes succeeded and the
    /// numeric `fd_growth` is 0.
    #[test]
    fn a_single_fds_entry_in_missing_fails_fds_flat() {
        let report = ScenarioReport::evaluate(
            "BASELINE",
            Thresholds::DECLARED,
            50,
            0,
            0,
            /* rss_growth_pct */ 1.0,
            /* idle_cpu_pct */ 0.1,
            /* fd_growth */ 0,
            1024,
            4096,
            true,
            true,
            2048,
            true,
            0,
            true,
            1024,
            true,
            true,
            "segments:0".to_string(),
            None,
            vec!["fds"],
        );
        assert!(!report.passed(), "a single missing probe fails the gate");
        let verdict_for = |name: &str| -> bool {
            report
                .verdicts
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, ok)| *ok)
                .expect("verdict row exists")
        };
        assert!(
            !verdict_for("fds_flat"),
            "fds_flat fails on a per-metric probe failure even with fd_growth=0"
        );
        assert!(
            verdict_for("rss_growth"),
            "rss_growth is unaffected by an fds probe failure"
        );
        assert!(
            verdict_for("idle_cpu"),
            "idle_cpu is unaffected by an fds probe failure"
        );
        assert!(
            !verdict_for("missing_measurements"),
            "missing_measurements is FAIL on a single missing probe"
        );
    }

    /// Same as above for `rss_bytes`: a per-metric probe failure
    /// flips `rss_growth` to FAIL even when the numeric value
    /// would have passed the threshold.
    #[test]
    fn a_single_rss_bytes_entry_in_missing_fails_rss_growth() {
        let report = ScenarioReport::evaluate(
            "BASELINE",
            Thresholds::DECLARED,
            50,
            0,
            0,
            /* rss_growth_pct */ 1.0,
            /* idle_cpu_pct */ 0.1,
            /* fd_growth */ 0,
            1024,
            4096,
            true,
            true,
            2048,
            true,
            0,
            true,
            1024,
            true,
            true,
            "segments:0".to_string(),
            None,
            vec!["rss_bytes"],
        );
        assert!(!report.passed(), "a single missing probe fails the gate");
        let verdict_for = |name: &str| -> bool {
            report
                .verdicts
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, ok)| *ok)
                .expect("verdict row exists")
        };
        assert!(
            !verdict_for("rss_growth"),
            "rss_growth fails on a per-metric probe failure even with rss_growth_pct=1.0"
        );
        assert!(verdict_for("idle_cpu"), "idle_cpu is unaffected");
        assert!(verdict_for("fds_flat"), "fds_flat is unaffected");
    }

    /// Same as above for `cpu_ticks`: the idle CPU verdict fails
    /// on a single `cpu_ticks` entry in `missing`.
    #[test]
    fn a_single_cpu_ticks_entry_in_missing_fails_idle_cpu() {
        let report = ScenarioReport::evaluate(
            "BASELINE",
            Thresholds::DECLARED,
            50,
            0,
            0,
            /* rss_growth_pct */ 1.0,
            /* idle_cpu_pct */ 0.1,
            /* fd_growth */ 0,
            1024,
            4096,
            true,
            true,
            2048,
            true,
            0,
            true,
            1024,
            true,
            true,
            "segments:0".to_string(),
            None,
            vec!["cpu_ticks"],
        );
        assert!(!report.passed(), "a single missing probe fails the gate");
        let verdict_for = |name: &str| -> bool {
            report
                .verdicts
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, ok)| *ok)
                .expect("verdict row exists")
        };
        assert!(
            !verdict_for("idle_cpu"),
            "idle_cpu fails on cpu_ticks missing"
        );
        assert!(verdict_for("rss_growth"), "rss_growth is unaffected");
        assert!(verdict_for("fds_flat"), "fds_flat is unaffected");
    }

    /// Pre-existing path: the numeric threshold breach still
    /// fails the report even when no probe is missing. The
    /// fix only adds the missing-axis; the threshold-axis
    /// verdict is preserved verbatim.
    #[test]
    fn a_threshold_breach_with_no_missing_probes_still_fails() {
        let report = ScenarioReport::evaluate(
            "BASELINE",
            Thresholds::DECLARED,
            50,
            0,
            0,
            /* rss_growth_pct */ 15.0, // > 10.0 threshold
            /* idle_cpu_pct */ 0.1,
            /* fd_growth */ 0,
            1024,
            4096,
            true,
            true,
            2048,
            true,
            0,
            true,
            1024,
            true,
            true,
            "segments:0".to_string(),
            None,
            Vec::new(),
        );
        assert!(
            !report.passed(),
            "an rss_growth_pct of 15.0 breaches the 10% threshold"
        );
        let verdict_for = |name: &str| -> bool {
            report
                .verdicts
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, ok)| *ok)
                .expect("verdict row exists")
        };
        assert!(!verdict_for("rss_growth"), "the threshold breach is FAIL");
        assert!(
            verdict_for("missing_measurements"),
            "missing_measurements is pass on an empty missing list"
        );
    }
}
