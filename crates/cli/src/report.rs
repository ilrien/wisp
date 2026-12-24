//! Static run report for the line CLI and headless surfaces.
//!
//! The retired fullscreen TUI showed what a run was doing while it
//! moved; this module says what a run did once it settled, as static text. It reads
//! settled facts — the transcript, the tool rows with their measured
//! `took` fact, the call results, the approvals the gate decided, the
//! spend — and writes nothing to a pipe: pretty output goes to a
//! terminal or to a file, never to redirected stdout unasked
//! (`docs/design/plain-cli-v0.md`).
//!
//! Durations are facts at settle time: the renderer reads `took`, never
//! a clock. Formatting is local to this report and does not depend on
//! the archived TUI renderer.
//!
//! The report is rendered from one set of facts ([`RunFacts`]) by one
//! function ([`render_run_report`]), and the facts have two producers:
//! the live session's settled view, and a finished session's journal.
//! Two producers, one renderer — so a report read from disk and a
//! report read from the live session are the same document.

use frontend::view::{ApprovalFact, ResultFact, SessionView};
use std::time::Duration;

/// How the run ended.
///
/// The three words are the run's own verdict: a run that finished is
/// `done`, a run that failed is `failed`, and a run the operator
/// stopped is `cancelled`. A cancelled run is neither a success nor a
/// failure, and a report that called it `done` would be claiming the
/// work completed when it did not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The run finished its work.
    Done,
    /// The run failed.
    Failed,
    /// The run was cancelled before it finished.
    Cancelled,
}

impl Outcome {
    /// The outcome's word, as the report prints it.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

/// One settled call: what ran, what it acted on, how it ended, and how
/// long it took.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallFact {
    /// The tool's name.
    pub tool: String,
    /// What the call acted on: the path, the command, the subject.
    ///
    /// This is the call's arguments as the transcript row shows them.
    /// There used to be a second `arguments` field carrying the same
    /// string, never read by any renderer and set from the same source
    /// — a duplicate of `subject` with a doc comment describing a
    /// rendering that did not exist.
    pub subject: String,
    /// How the call ended: `done` or `failed`.
    pub status: String,
    /// Why it failed, when it failed.
    pub reason: String,
    /// How long the call took, measured around the work.
    pub took: Option<Duration>,
}

/// What the run spent, as the `wisp usage` ledger reads it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SpendFacts {
    /// How many provider rounds were billed.
    pub billed_turns: u64,
    /// Prompt tokens billed.
    pub tokens_in: u64,
    /// Completion tokens billed.
    pub tokens_out: u64,
    /// Estimated cost in micro-USD.
    pub cost_micro: u64,
    /// Provider latency summed over the billed rounds, in ms.
    pub latency_ms: u64,
    /// How many billed rounds had no price estimate.
    pub unpriced_turns: u64,
    /// Provider rounds whose usage was not reported.
    pub incomplete_turns: u64,
}

/// Every settled fact one report is rendered from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunFacts {
    /// How the run ended.
    pub outcome: Outcome,
    /// The session's id, when the producer knows it.
    pub session: String,
    /// The provider and model the run's turns went to.
    pub model: String,
    /// The loadout the run ran under.
    pub loadout: String,
    /// When the run settled, in milliseconds since the Unix epoch.
    ///
    /// `None` when nothing settled — a report of a run that never
    /// happened says so rather than dating itself.
    pub settled_at: Option<u64>,
    /// The transcript: a role tag and the text, in order.
    pub transcript: Vec<(String, String)>,
    /// The settled calls, in the order they ran.
    pub calls: Vec<CallFact>,
    /// The settled results, in the order the calls happened.
    pub results: Vec<ResultFact>,
    /// The approvals the gate decided, in the order it decided them.
    pub approvals: Vec<ApprovalFact>,
    /// What the run spent.
    pub spend: SpendFacts,
}

impl RunFacts {
    /// Reads the facts out of a settled view.
    ///
    /// `settled_at_ms` is when the run settled — a fact, passed in, so
    /// the caller owns the clock and a scripted run can pin it.
    pub fn from_view(view: &SessionView, outcome: Outcome, settled_at_ms: u64) -> Self {
        let status = view.status();
        let transcript = view
            .lines()
            .iter()
            .map(|line| (line.role.tag().trim_end().to_string(), line.text.clone()))
            .collect();
        let calls = view
            .calls()
            .iter()
            .map(|call| CallFact {
                tool: call.name.clone(),
                subject: call.arguments.clone(),
                status: call.status.token().to_string(),
                reason: call.reason.clone(),
                took: call.took,
            })
            .collect();
        let state = status.map(|status| &status.state);
        let spend = SpendFacts {
            billed_turns: 0,
            tokens_in: state.map(|state| state.tokens_in).unwrap_or(0),
            tokens_out: state.map(|state| state.tokens_out).unwrap_or(0),
            cost_micro: state.map(|state| state.cost_micro).unwrap_or(0),
            latency_ms: 0,
            unpriced_turns: 0,
            incomplete_turns: 0,
        };
        Self {
            outcome,
            session: state.map(|state| state.session.clone()).unwrap_or_default(),
            model: status
                .map(|status| {
                    if status.provider.is_empty() {
                        status.model.clone()
                    } else if status.model.is_empty() {
                        status.provider.clone()
                    } else {
                        format!("{}/{}", status.provider, status.model)
                    }
                })
                .unwrap_or_default(),
            loadout: status
                .map(|status| status.loadout.clone())
                .unwrap_or_default(),
            settled_at: Some(settled_at_ms),
            transcript,
            calls,
            results: view.call_results(),
            approvals: view.approvals().to_vec(),
            spend,
        }
    }
}

/// The duration in the shape a duration is read: `4.2s`, then
/// `1m 30s`, then `2h 3m 4s`.
pub fn format_took(took: Duration) -> String {
    let seconds = took.as_secs_f64();
    if seconds < 60.0 {
        return format!("{seconds:.1}s");
    }
    let total = took.as_secs();
    let minutes = total / 60;
    let remainder = total % 60;
    if minutes < 60 {
        return format!("{minutes}m {remainder}s");
    }
    format!("{}h {}m {}s", minutes / 60, minutes % 60, remainder)
}

/// Renders the settled run as a static report: header, transcript,
/// calls with their durations, results, approvals, and spend. Plain
/// text, no escape sequences.
pub fn render_run_report(facts: &RunFacts) -> String {
    let mut out = String::new();
    out.push_str("run report\n");
    out.push_str(&format!("outcome: {}\n", facts.outcome.as_str()));
    if !facts.session.is_empty() {
        out.push_str(&format!("session: {}\n", facts.session));
    }
    if !facts.model.is_empty() {
        out.push_str(&format!("model: {}\n", facts.model));
    }
    if !facts.loadout.is_empty() {
        out.push_str(&format!("loadout: {}\n", facts.loadout));
    }
    match facts.settled_at {
        Some(ms) => out.push_str(&format!("settled: {}\n", format_utc_ms(ms))),
        None => out.push_str("settled: (nothing settled)\n"),
    }

    out.push_str("\ntranscript:\n");
    if facts.transcript.is_empty() {
        out.push_str("(no transcript)\n");
    }
    for (role, text) in &facts.transcript {
        out.push_str(&format!("{role} {text}\n"));
    }

    out.push_str("\ncalls:\n");
    if facts.calls.is_empty() {
        out.push_str("(no calls)\n");
    }
    for call in &facts.calls {
        let mut entry = format!("{}  {}", call.tool, call.subject);
        entry.push_str(&format!("  {}", call.status));
        if !call.reason.is_empty() {
            entry.push_str(&format!(": {}", call.reason));
        }
        if let Some(took) = call.took {
            entry.push_str(&format!("  Took {}", format_took(took)));
        }
        entry.push('\n');
        out.push_str(&entry);
    }

    out.push_str("\nresults:\n");
    if facts.results.is_empty() {
        out.push_str("(no results)\n");
    }
    for result in &facts.results {
        out.push_str(&format!(
            "{}  {} bytes, {} line(s)\n",
            result.header, result.bytes, result.lines
        ));
        // The collapse policy is the row's own: the report shows what
        // the screen showed, not a second opinion about what was
        // worth showing. The header is printed above, so only the
        // body is reprinted here: the collapse joins header and body
        // with a newline, and an empty header leaves a leading blank
        // line the report drops rather than indenting.
        let collapsed = SessionView::collapsed_result_text("", &result.text);
        for (index, line) in collapsed.lines().enumerate() {
            if index == 0 && line.is_empty() {
                continue;
            }
            out.push_str(&format!("  {line}\n"));
        }
    }

    out.push_str("\napprovals:\n");
    if facts.approvals.is_empty() {
        out.push_str("(no approvals)\n");
    }
    for approval in &facts.approvals {
        let mut entry = format!("{}  {}", approval.tool, approval.scope);
        entry.push_str(&format!("  {}", approval.decision));
        if !approval.detail.is_empty() {
            entry.push_str(&format!("  {}", approval.detail));
        }
        entry.push('\n');
        out.push_str(&entry);
    }

    out.push_str("\nspend:\n");
    out.push_str(&format!("billed turns: {}\n", facts.spend.billed_turns));
    out.push_str(&format!(
        "tokens: in {} out {}\n",
        facts.spend.tokens_in, facts.spend.tokens_out
    ));
    out.push_str(&format!(
        "cost: ${:.6}\n",
        facts.spend.cost_micro as f64 / 1_000_000.0
    ));
    if facts.spend.unpriced_turns > 0 {
        out.push_str(&format!("unpriced turns: {}\n", facts.spend.unpriced_turns));
    }
    if facts.spend.incomplete_turns > 0 {
        out.push_str(&format!(
            "incomplete usage turns: {}\n",
            facts.spend.incomplete_turns
        ));
    }
    out
}

/// The UTC instant, as `2026-10-27T00:08:50Z`.
///
/// The report dates itself, so it needs one clock reading of its own;
/// every *duration* in the report is a settle-time fact, but the
/// instant the run settled is not a duration and has to be told. This
/// is the civil-from-days conversion, so the report reads the same in
/// every timezone the operator happens to be in.
pub fn format_utc_ms(ms: u64) -> String {
    let seconds = ms / 1000;
    let days = (seconds / 86_400) as i64;
    let rest = seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3600,
        (rest % 3600) / 60,
        rest % 60
    )
}

/// The calendar date of a day count since the Unix epoch.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { y + 1 } else { y }, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    use frontend::view::SettleRecord;

    fn view_with_a_settled_call() -> SessionView {
        let mut view = SessionView::new();
        view.push_user("run the tests");
        // The production path: the call owns a transcript row, the
        // settle joins that row, and the result joins it too. A
        // helper that only painted the strip would leave the report's
        // own rows empty, which is exactly the gap this covers.
        let row = view.push_call("bash/run", "sleep 8");
        view.settle_call_record(&SettleRecord {
            row: Some(row),
            name: "bash/run".to_string(),
            ok: true,
            reason: String::new(),
            took: Duration::from_millis(4200),
        });
        view
    }

    #[test]
    fn the_report_names_the_call_and_how_long_it_took() {
        let facts = RunFacts::from_view(&view_with_a_settled_call(), Outcome::Done, 0);
        let report = render_run_report(&facts);
        assert!(
            report.contains("bash/run  sleep 8  done  Took 4.2s"),
            "the settled row says how long the call took: {report}"
        );
    }

    #[test]
    fn the_report_carries_the_transcript_with_roles() {
        let facts = RunFacts::from_view(&view_with_a_settled_call(), Outcome::Done, 0);
        let report = render_run_report(&facts);
        assert!(
            report.contains("you: run the tests"),
            "the transcript is in the report: {report}"
        );
    }

    #[test]
    fn a_short_call_still_reads_in_seconds() {
        assert_eq!(format_took(Duration::from_secs(59)), "59.0s");
        assert_eq!(format_took(Duration::from_secs(90)), "1m 30s");
    }

    #[test]
    fn a_cancelled_run_is_not_reported_as_done() {
        let facts = RunFacts::from_view(&view_with_a_settled_call(), Outcome::Cancelled, 0);
        let report = render_run_report(&facts);
        assert!(
            report.contains("outcome: cancelled"),
            "the report says the run was cancelled: {report}"
        );
        assert!(
            !report.contains("outcome: done"),
            "a cancelled run is never reported as done: {report}"
        );
    }

    #[test]
    fn the_fixture_report_carries_the_approval_and_the_spend() {
        let mut view = view_with_a_settled_call();
        view.attach_result(1, "ok\n");
        view.push_approval("bash/run", "sleep 8", "AllowedByAsk", "approver allowed");
        let mut facts = RunFacts::from_view(&view, Outcome::Done, 1_793_059_730_000);
        facts.spend.billed_turns = 1;
        facts.spend.tokens_in = 412;
        facts.spend.tokens_out = 88;
        facts.spend.cost_micro = 12_000;
        facts.spend.latency_ms = 4200;
        let report = render_run_report(&facts);
        assert!(
            report.contains("bash/run  sleep 8  done  Took 4.2s"),
            "the call row says how long it took: {report}"
        );
        assert!(
            report.contains("bash/run  sleep 8  AllowedByAsk"),
            "the approval row names the tool, the scope and the verdict: {report}"
        );
        assert!(
            report.contains("billed turns: 1"),
            "the spend names the billed turn: {report}"
        );
        assert!(
            report.contains("tokens: in 412 out 88"),
            "the spend names the tokens: {report}"
        );
        assert!(
            report.contains("3 bytes"),
            "the result names its byte count: {report}"
        );
    }

    /// The checked-in sample is this string: `docs/reviews/live-run-report.txt`
    /// is the report the scripted fixture renders, and a renderer change
    /// fails here before it can silently drift from the sample.
    #[test]
    fn the_sample_report_reads_exactly() {
        let mut view = view_with_a_settled_call();
        view.attach_result(1, "ok\n");
        view.push_approval("bash/run", "sleep 8", "AllowedByAsk", "approver allowed");
        let mut facts = RunFacts::from_view(&view, Outcome::Done, 1_793_059_730_000);
        facts.session = "chat".to_string();
        facts.model = "mock-model".to_string();
        facts.spend = SpendFacts {
            billed_turns: 1,
            tokens_in: 412,
            tokens_out: 88,
            cost_micro: 12_000,
            latency_ms: 4200,
            unpriced_turns: 0,
            incomplete_turns: 0,
        };
        assert_eq!(
            render_run_report(&facts),
            include_str!("../../../docs/reviews/live-run-report.txt")
        );
    }

    #[test]
    fn the_instant_reads_in_utc() {
        assert_eq!(format_utc_ms(0), "1970-01-01T00:00:00Z");
        // 2026-10-27T00:08:50Z, the instant the sample was taken.
        assert_eq!(format_utc_ms(1_793_059_730_000), "2026-10-27T00:08:50Z");
    }
}
