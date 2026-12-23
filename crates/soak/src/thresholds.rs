//! Predeclared numeric thresholds (M6 defaults).
//!
//! These values are recorded in the report header before either
//! scenario runs. They mirror the design plan: RSS growth under 10%
//! past warmup, idle CPU under 1% of one core, flat FDs, and storage
//! plus reservations within the configured quota. Weakening any of
//! them after a failed run is a contract violation, not a fix.

/// Numeric gate for both soak scenarios, declared before measurement.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Thresholds {
    /// Max RSS growth (%) from post-warmup to end of load.
    pub max_rss_growth_pct: f64,
    /// Max owned-tree CPU during the quiescent window (% of one core).
    pub max_idle_cpu_pct: f64,
    /// Max FD count growth (end minus start) across the run.
    pub max_fd_growth: i64,
    /// Allocated bytes plus reservations must stay within budget.
    pub storage_within_budget: bool,
    /// Quota saturation must reject (never delete history).
    pub saturation_must_reject: bool,
    /// Acknowledged prefix must reopen byte-exact and dense.
    pub state_must_survive: bool,
}

impl Thresholds {
    /// The declared gate. Change requires a design amendment, never a
    /// red test.
    pub const DECLARED: Self = Self {
        max_rss_growth_pct: 10.0,
        max_idle_cpu_pct: 1.0,
        max_fd_growth: 0,
        storage_within_budget: true,
        saturation_must_reject: true,
        state_must_survive: true,
    };

    /// Renders the declaration block printed before any measurement.
    pub fn render_declaration(&self) -> String {
        format!(
            "declared thresholds (before either run):\n  max_rss_growth_pct={:.1}\n  max_idle_cpu_pct={:.1}\n  max_fd_growth={}\n  storage_within_budget={}\n  saturation_must_reject={}\n  state_must_survive={}\n",
            self.max_rss_growth_pct,
            self.max_idle_cpu_pct,
            self.max_fd_growth,
            self.storage_within_budget,
            self.saturation_must_reject,
            self.state_must_survive,
        )
    }
}
