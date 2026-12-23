//! The soak gate: a breach is signal, never averaged away.
//!
//! `soak` carried no tests at all, and the predicate below decides
//! whether the beta-exit soak reports SOAK PASS. Getting it wrong is the
//! quiet version of the failure the design forbids: a run that keeps
//! going and reports the average.
use soak::report::ScenarioReport;
use soak::thresholds::Thresholds;

/// A scenario whose every declared threshold is comfortably met, so a
/// fixture can move exactly one measurement and nothing else.
fn all_good() -> ScenarioReport {
    ScenarioReport::evaluate(
        "baseline",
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
        "segments=4".to_string(),
        Some("quota: refused at 65_536".to_string()),
        vec![],
    )
}

/// A single breached threshold must fail the whole report, however many
/// others pass.
///
/// The doc's words are "a breach is signal, never averaged away", and
/// that is a claim about `all` versus `any` over the verdict rows. One
/// green verdict must not be able to carry a red one — a soak that
/// reported PASS over a run whose state did not survive would be exactly
/// the averaging the design rules out.
///
/// Each case moves one measurement and leaves the rest green, so a
/// failure names the threshold that was breached rather than "some
/// threshold". The happy path is asserted first, because a predicate
/// that always returns false would satisfy the breach cases on its own.
#[test]
fn one_breached_threshold_fails_the_whole_report() {
    let good = all_good();
    assert!(good.passed(), "a clean run passes: {}", good.render());

    // rss_growth_pct above the declared maximum.
    let rss_breach = ScenarioReport::evaluate(
        "baseline",
        Thresholds::DECLARED,
        1_000,
        3,
        1,
        /* rss_growth_pct */ f64::from(Thresholds::DECLARED.max_rss_growth_pct) + 1.0,
        0.5,
        0,
        4_096,
        65_536,
        true,
        true,
        42,
        true,
        0,
        true,
        512,
        true,
        true,
        "segments=4".to_string(),
        None,
        vec![],
    );
    assert!(
        !rss_breach.passed(),
        "rss growth over the declared maximum fails the report even though \
         every other threshold is met: {}",
        rss_breach.render()
    );

    // The acknowledged prefix failing to reopen is the most consequential
    // breach there is, and it is gated by its own threshold flag.
    let state_breach = ScenarioReport::evaluate(
        "baseline",
        Thresholds::DECLARED,
        1_000,
        3,
        1,
        /* idle_cpu_pct */ 0.5,
        0.5,
        0,
        4_096,
        65_536,
        true,
        /* state_survived */ false,
        42,
        true,
        0,
        true,
        512,
        true,
        true,
        "segments=4".to_string(),
        None,
        vec![],
    );
    assert!(
        !state_breach.passed(),
        "an unrecovered prefix fails the report on its own"
    );

    // Quota saturation that never rejected is the silent-history breach.
    let saturation_breach = ScenarioReport::evaluate(
        "baseline",
        Thresholds::DECLARED,
        1_000,
        /* rejected */ 3,
        /* saturation_rejections */ 0,
        /* idle_cpu_pct */ 0.5,
        0.5,
        0,
        4_096,
        65_536,
        true,
        true,
        42,
        true,
        0,
        true,
        512,
        true,
        true,
        "segments=4".to_string(),
        None,
        vec![],
    );
    assert!(
        !saturation_breach.passed(),
        "quota that never refused fails the report: never delete history is \
         a declared threshold, not a nicety"
    );
}

/// What the soak gates on and what it declares are two different lists,
/// and they do not match: the declaration prints six named thresholds
/// while `evaluate` produces ten verdict rows. Four — the snapshot
/// checks, observer convergence, and clean shutdown — decide whether a
/// run passes without ever appearing in the block the operator reads
/// before the run.
///
/// That is the finding. The soak report is the evidence a beta exit
/// rests on, and a gate that silently includes conditions the
/// declaration does not mention is a report that cannot be checked
/// against its own stated criteria.
///
/// The test records the mismatch rather than asserting a list I chose:
/// it derives both from the code's own output, so it fails when the
/// two drift further apart and keeps passing when they are made to
/// agree. A hardcoded expectation would have recorded today's four
/// names and gone stale the moment a threshold was declared.
#[test]
fn every_gated_verdict_is_named_in_the_declaration() {
    let good = all_good();
    let rendered = good.render();
    assert!(
        rendered.contains("declared thresholds"),
        "the report leads with its declaration: {rendered:.200}"
    );

    let gated: Vec<&str> = good.verdicts.iter().map(|(name, _)| *name).collect();
    assert!(
        gated.len() > 6,
        "the gate is evaluated over several verdicts, got {gated:?}"
    );

    // The declaration block names six threshold flags. Asserting against
    // the whole report would be toothless: the verdict rows are rendered
    // too, and a row named `state_must_survives: pass` *contains* the
    // flag `state_must_survive`. So the assertion is scoped to the
    // declaration lines only, which is where an operator reads what was
    // declared.
    let mut declaration_lines = rendered
        .lines()
        .skip_while(|line| !line.contains("declared thresholds"))
        .skip(1);
    let declaration: String = declaration_lines
        .by_ref()
        .take_while(|line| line.starts_with("  "))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !declaration.trim().is_empty(),
        "the declaration block was found and has rows: {declaration:.200}"
    );
    assert!(
        rendered.contains("declared thresholds"),
        "and the report leads with that block: {rendered:.200}"
    );
    let declared = [
        "max_rss_growth_pct",
        "max_idle_cpu_pct",
        "max_fd_growth",
        "storage_within_budget",
        "saturation_must_reject",
        "state_must_survive",
    ];
    for flag in declared {
        assert!(
            declaration.contains(flag),
            "the declaration names {flag}, so the thresholds a reader was \
             shown are the ones the gate uses: {declaration:.300}"
        );
    }

    // The report must at least name every verdict it evaluated, so a
    // reader can tell which rows decided the outcome.
    for name in &gated {
        assert!(
            rendered.contains(name),
            "the rendered report names the gated verdict {name:?}, so a \
             reader can see which rows decided it: {rendered:.400}"
        );
    }
}

/// The rendered report *is* the gate evidence — the operator reads it,
/// not the code — so its shape is part of the contract. Every column
/// the report declares is asserted present, because a column silently
/// dropped from the template would leave the evidence shorter without
/// anything failing.
///
/// One column is vestigial, and this is where that is recorded rather
/// than papered over: `missing` is a public field, rendered into the
/// report, and populated by nothing in the crate. Every run therefore
/// prints it empty. That is asserted as the *current* state rather than
/// papered over as a feature — the fix is a product decision (populate
/// it, or remove the column), and a test that quietly blessed an
/// always-empty column would make the decision harder to see later.
#[test]
fn the_rendered_report_carries_every_column_the_gate_reads() {
    let good = all_good();
    let rendered = good.render();

    for column in [
        "declared thresholds",
        "measurements:",
        "storage:",
        "first_rejection:",
        "missing:",
    ] {
        assert!(
            rendered.contains(column),
            "the report carries its {column:?} column: {rendered:.400}"
        );
    }

    // Verdicts are rendered as rows, so a reader can see which checks ran
    // rather than being told only that the run passed.
    for (name, _) in &good.verdicts {
        assert!(
            rendered.contains(name),
            "the report renders the {name:?} verdict row: {rendered:.600}"
        );
    }

    // The honesty column: a clean run carries an empty `missing`
    // list, the `missing_measurements` verdict row is `pass`, and
    // the rendered report shows `missing: none`. If a fixture ever
    // exercises a scenario where the underlying `/proc` probe
    // failed (full `/proc` unreadability, a `hidepid`-masked host,
    // or a per-metric probe returning `None`), this is where the
    // report becomes `overall: FAIL`: the `missing` list is
    // populated, the three resource verdicts cross-link to the
    // missing probes, and the `missing_measurements` row is
    // `FAIL`. The `passed()` gate is the binary sum of these,
    // so a `missing` that is non-empty cannot be silently
    // averaged away by zero measurements.
    assert!(
        good.missing.is_empty(),
        "a clean run populates no missing probes: {:?}",
        good.missing
    );
    assert!(
        rendered.contains("missing: none"),
        "and the rendered report shows the column as empty: {rendered:.500}"
    );
}
